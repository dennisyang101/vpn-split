use super::*;
use std::net::{IpAddr, Ipv4Addr};
use std::sync::mpsc::{self, Receiver};
use std::sync::Mutex;
use std::time::{Duration, Instant};

fn encode(name: &str) -> Vec<u8> {
    let mut out = Vec::new();
    for label in name.split('.') {
        out.push(label.len() as u8);
        out.extend_from_slice(label.as_bytes());
    }
    out.push(0);
    out
}

fn query(name: &str) -> Vec<u8> {
    let mut q = vec![0x12, 0x34, 0x01, 0x00, 0, 1, 0, 0, 0, 0, 0, 0];
    q.extend(encode(name));
    q.extend([0, 1, 0, 1]);
    q
}

fn answer(q: &[u8], ips: &[[u8; 4]]) -> Vec<u8> {
    let mut r = q.to_vec();
    r[2] = 0x81;
    r[3] = 0x80;
    r[7] = ips.len() as u8;
    for ip in ips {
        r.extend([0xc0, 0x0c, 0, 1, 0, 1, 0, 0, 0, 60, 0, 4]);
        r.extend(ip);
    }
    r
}

struct Fx {
    _dir: tempfile::TempDir,
    fwd: Forwarder,
    rx: Receiver<Learn>,
}

fn fx(ips: &'static [[u8; 4]], split: bool) -> Fx {
    let dir = tempfile::tempdir().unwrap();
    let (tx, rx) = mpsc::channel();
    let upstreams = Upstreams::new(
        Box::new(|| Ok("resolver #1\n  nameserver[0] : 192.0.2.53\n".to_string())),
        Box::new(Instant::now),
    );
    let fwd = Forwarder::new(
        dir.path().join("learned"),
        upstreams,
        Box::new(move |_, q| Ok(answer(q, ips))),
        tx,
    );
    fwd.set_suffixes(vec!["corp.example".into()]);
    fwd.set_split_applied(split);
    Fx { _dir: dir, fwd, rx }
}

#[test]
fn learns_matching_routable_ips_once_and_records_them() {
    let f = fx(&[[198, 51, 100, 1], [127, 0, 0, 1]], false);
    let reply = f.fwd.resolve(&query("a.corp.example")).unwrap();
    assert_eq!(wire::a_records(&reply).len(), 2);
    let learn = f.rx.try_recv().unwrap();
    assert_eq!(learn.ips, [Ipv4Addr::new(198, 51, 100, 1)]);
    f.fwd.resolve(&query("a.corp.example")).unwrap();
    assert!(f.rx.try_recv().is_err(), "second lookup learns nothing new");
    let text = std::fs::read_to_string(f._dir.path().join("learned")).unwrap();
    assert_eq!(text, "a.corp.example 198.51.100.1\n");
}

#[test]
fn unlisted_names_are_forwarded_without_learning() {
    let f = fx(&[[198, 51, 100, 1]], true);
    assert!(f.fwd.resolve(&query("a.other.example")).is_some());
    assert!(f.rx.try_recv().is_err());
}

#[test]
fn answer_sent_after_route_added() {
    let f = fx(&[[198, 51, 100, 1]], true);
    let log = std::sync::Arc::new(Mutex::new(Vec::new()));
    let router_log = log.clone();
    let rx = f.rx;
    let router = std::thread::spawn(move || {
        let learn = rx.recv().unwrap();
        std::thread::sleep(Duration::from_millis(150));
        router_log.lock().unwrap().push("route added");
        learn.ack.send(()).unwrap();
    });
    f.fwd.resolve(&query("a.corp.example")).unwrap();
    log.lock().unwrap().push("answered");
    router.join().unwrap();
    assert_eq!(*log.lock().unwrap(), ["route added", "answered"]);
}

#[test]
fn full_mode_answers_without_waiting() {
    let f = fx(&[[198, 51, 100, 1]], false);
    let start = Instant::now();
    f.fwd.resolve(&query("a.corp.example")).unwrap();
    assert!(start.elapsed() < Duration::from_millis(500));
    assert!(
        f.rx.try_recv().is_ok(),
        "still reported so the daemon can route it later"
    );
}

#[test]
fn ack_timeout_bounds_the_wait() {
    let mut f = fx(&[[198, 51, 100, 1]], true);
    f.fwd.route_wait = Duration::from_millis(100);
    let start = Instant::now();
    assert!(f.fwd.resolve(&query("a.corp.example")).is_some());
    assert!(start.elapsed() < Duration::from_secs(1));
}

#[test]
fn all_upstreams_failing_returns_servfail() {
    let dir = tempfile::tempdir().unwrap();
    let (tx, _rx) = mpsc::channel();
    let upstreams = Upstreams::new(
        Box::new(|| Ok("resolver #1\n  nameserver[0] : 192.0.2.53\n".to_string())),
        Box::new(Instant::now),
    );
    let fwd = Forwarder::new(
        dir.path().join("learned"),
        upstreams,
        Box::new(|_: IpAddr, _: &[u8]| Err(std::io::Error::other("down"))),
        tx,
    );
    let reply = fwd.resolve(&query("a.corp.example")).unwrap();
    assert_eq!(reply[3] & 0x0f, 2);
}

#[test]
fn malformed_query_is_dropped() {
    let f = fx(&[], false);
    assert!(f.fwd.resolve(&[0, 1, 2]).is_none());
}

#[test]
fn serves_udp_on_loopback() {
    let f = fx(&[[198, 51, 100, 7]], false);
    let (udp, tcp) = bind(0).unwrap();
    let port = udp.local_addr().unwrap().port();
    let fwd = std::sync::Arc::new(f.fwd);
    spawn(fwd, udp, tcp);
    let client = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
    client
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    client
        .send_to(&query("x.corp.example"), ("127.0.0.1", port))
        .unwrap();
    let mut buf = [0u8; 512];
    let n = client.recv(&mut buf).unwrap();
    assert_eq!(wire::a_records(&buf[..n]), [Ipv4Addr::new(198, 51, 100, 7)]);
}

#[test]
fn duplicate_query_waits_for_the_same_pending_route() {
    let f = fx(&[[198, 51, 100, 1]], true);
    let rx = f.rx;
    let router = std::thread::spawn(move || {
        let mut held = Vec::new();
        while let Ok(learn) = rx.recv_timeout(Duration::from_millis(300)) {
            held.push(learn.ack);
        }
        for ack in held {
            ack.send(()).unwrap();
        }
    });
    let fwd = std::sync::Arc::new(f.fwd);
    let first = {
        let fwd = fwd.clone();
        std::thread::spawn(move || fwd.resolve(&query("a.corp.example")))
    };
    std::thread::sleep(Duration::from_millis(50));
    let start = Instant::now();
    fwd.resolve(&query("a.corp.example")).unwrap();
    assert!(
        start.elapsed() >= Duration::from_millis(150),
        "duplicate answered before the route was confirmed"
    );
    first.join().unwrap();
    router.join().unwrap();
    let start = Instant::now();
    fwd.resolve(&query("a.corp.example")).unwrap();
    assert!(
        start.elapsed() < Duration::from_millis(100),
        "confirmed IPs must not wait again"
    );
}

#[test]
fn persisted_pairs_wait_once_after_restart() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("learned"), "a.corp.example 198.51.100.1\n").unwrap();
    let (tx, rx) = mpsc::channel();
    let upstreams = Upstreams::new(
        Box::new(|| Ok("resolver #1\n  nameserver[0] : 192.0.2.53\n".to_string())),
        Box::new(Instant::now),
    );
    let fwd = Forwarder::new(
        dir.path().join("learned"),
        upstreams,
        Box::new(|_, q| Ok(answer(q, &[[198, 51, 100, 1]]))),
        tx,
    );
    fwd.set_suffixes(vec!["corp.example".into()]);
    fwd.set_split_applied(true);
    let router = std::thread::spawn(move || {
        let learn = rx.recv_timeout(Duration::from_secs(1));
        learn.map(|l| l.ack.send(()).unwrap()).is_ok()
    });
    fwd.resolve(&query("a.corp.example")).unwrap();
    assert!(
        router.join().unwrap(),
        "persisted but unconfirmed IP must be re-confirmed with the router"
    );
}
