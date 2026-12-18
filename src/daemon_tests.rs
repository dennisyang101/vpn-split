use super::*;
use crate::routes::exact;
use crate::sys::fake::FakeSys;
use std::fs;
use std::net::UdpSocket;
use std::sync::mpsc;
use std::time::{Duration, Instant};

const UTUN7: &str = "utun7: flags=8051<UP,POINTOPOINT,RUNNING>\n    inet 10.8.0.2 --> 10.8.0.1 netmask 0xffffffff\n";
const TABLE: &str =
    "default 192.0.2.1 UGScg en0\n0/1 10.8.0.1 UGSc utun7\n128.0/1 10.8.0.1 UGSc utun7\n";
const MARKED: &str = "# managed by vpn-split\nnameserver 127.0.0.1\nport 53535\n";

fn uid() -> u32 {
    unsafe { libc::getuid() }
}

fn suffixes(v: &[&str]) -> Vec<String> {
    v.iter().map(|s| s.to_string()).collect()
}

#[test]
fn resolver_files_track_suffixes_and_skip_unmarked() {
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path();
    fs::write(d.join("foreign.example"), "nameserver 1.1.1.1\n").unwrap();
    fs::write(d.join("stale.example"), MARKED).unwrap();
    assert!(sync_resolvers(
        d,
        &suffixes(&["corp.example", "foreign.example"]),
        53535
    ));
    assert_eq!(fs::read_to_string(d.join("corp.example")).unwrap(), MARKED);
    assert_eq!(
        fs::read_to_string(d.join("foreign.example")).unwrap(),
        "nameserver 1.1.1.1\n"
    );
    assert!(!d.join("stale.example").exists());
    assert!(
        !sync_resolvers(d, &suffixes(&["corp.example", "foreign.example"]), 53535),
        "no change second time"
    );
    sync_resolvers(d, &[], 53535);
    assert!(!d.join("corp.example").exists());
    assert!(d.join("foreign.example").exists());
}

#[test]
fn resolvers_written_only_after_listener_bound() {
    let dir = tempfile::tempdir().unwrap();
    let busy = UdpSocket::bind("127.0.0.1:0").unwrap();
    let port = busy.local_addr().unwrap().port();
    let (tx, _rx) = mpsc::channel();
    let mut dns = DnsService::new(
        port,
        dir.path().join("resolver"),
        dir.path().join("learned"),
        tx,
    );
    fs::create_dir(dir.path().join("resolver")).unwrap();
    assert!(dns
        .sync(&FakeSys::new(), &suffixes(&["corp.example"]))
        .is_err());
    assert!(!dir.path().join("resolver/corp.example").exists());
    drop(busy);
    dns.sync(&FakeSys::new(), &suffixes(&["corp.example"]))
        .unwrap();
    assert!(dir.path().join("resolver/corp.example").exists());
}

#[test]
fn lock_refuses_live_owner_and_takes_over_dead_one() {
    let dir = tempfile::tempdir().unwrap();
    acquire_lock(dir.path()).unwrap();
    assert_eq!(
        acquire_lock(dir.path()).unwrap_err(),
        "daemon 已在執行或鎖定狀態不明"
    );
    fs::write(dir.path().join("lock/pid"), "999999\n").unwrap();
    acquire_lock(dir.path()).unwrap();
    assert_eq!(
        fs::read_to_string(dir.path().join("lock/pid")).unwrap(),
        format!("{}\n", std::process::id())
    );
    release_lock(dir.path());
    assert!(!dir.path().join("lock").exists());
}

struct Fx {
    _dir: tempfile::TempDir,
    sys: FakeSys,
    daemon: Daemon,
    learn_tx: mpsc::Sender<Learn>,
}

fn fx(hosts: &str) -> Fx {
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().canonicalize().unwrap();
    let p = Paths::new(base.join("conf"), base.join("run"), false, Some(uid()));
    fs::create_dir_all(&p.conf_dir).unwrap();
    fs::create_dir_all(base.join("resolver")).unwrap();
    fs::create_dir_all(&p.run_dir).unwrap();
    fs::write(&p.hosts, hosts).unwrap();
    let sys = FakeSys::new();
    sys.set_table(TABLE);
    sys.set_ifconfig(UTUN7);
    let (learn_tx, rx) = mpsc::channel();
    let dns = DnsService::new(
        0,
        base.join("resolver"),
        p.learned.clone(),
        learn_tx.clone(),
    );
    let daemon = Daemon::new(p, uid(), dns, rx);
    Fx {
        _dir: dir,
        sys,
        daemon,
        learn_tx,
    }
}

#[test]
fn tick_applies_split_and_disconnect_restores() {
    let mut f = fx("192.0.2.0/24\n");
    f.daemon.tick(&f.sys).unwrap();
    assert!(exact(&f.sys.table.lock().unwrap(), "0.0.0.0/1").is_empty());
    f.sys.set_ifconfig("");
    f.daemon.tick(&f.sys).unwrap();
    assert!(exact(&f.sys.table.lock().unwrap(), "192.0.2.0/24").is_empty());
    assert!(!f.daemon.p.state.exists());
}

#[test]
fn full_mode_restores_vpn_defaults() {
    let mut f = fx("192.0.2.0/24\n");
    f.daemon.tick(&f.sys).unwrap();
    fs::write(&f.daemon.p.mode_file, "full\n").unwrap();
    f.daemon.tick(&f.sys).unwrap();
    assert_eq!(exact(&f.sys.table.lock().unwrap(), "0.0.0.0/1").len(), 1);
}

#[test]
fn learned_ip_is_routed_before_ack() {
    let mut f = fx("*.corp.example\n");
    f.daemon.tick(&f.sys).unwrap();
    fs::write(&f.daemon.p.learned, "a.corp.example 198.51.100.9\n").unwrap();
    let (ack, done) = mpsc::channel();
    f.learn_tx
        .send(Learn {
            ips: vec!["198.51.100.9".parse().unwrap()],
            ack,
        })
        .unwrap();
    let acks = f.daemon.wait(Duration::from_secs(5));
    assert_eq!(acks.len(), 1);
    f.daemon.tick(&f.sys).unwrap();
    Daemon::ack(acks);
    done.recv_timeout(Duration::from_millis(10)).unwrap();
    assert_eq!(
        exact(&f.sys.table.lock().unwrap(), "198.51.100.9/32").len(),
        1
    );
}

#[test]
fn conflicting_learned_ip_acks_immediately() {
    let mut f = fx("*.corp.example\n");
    f.sys
        .set_table(&format!("{TABLE}198.51.100.9 192.0.2.1 UGHS en0\n"));
    f.daemon.tick(&f.sys).unwrap();
    fs::write(&f.daemon.p.learned, "a.corp.example 198.51.100.9\n").unwrap();
    let (ack, done) = mpsc::channel();
    f.learn_tx
        .send(Learn {
            ips: vec!["198.51.100.9".parse().unwrap()],
            ack,
        })
        .unwrap();
    let start = Instant::now();
    let acks = f.daemon.wait(Duration::from_secs(5));
    f.daemon.tick(&f.sys).unwrap();
    Daemon::ack(acks);
    done.recv_timeout(Duration::from_millis(10)).unwrap();
    assert!(start.elapsed() < Duration::from_secs(1));
}

#[test]
fn wait_returns_on_stop_flag() {
    let f = fx("");
    STOP.store(true, std::sync::atomic::Ordering::SeqCst);
    let start = Instant::now();
    assert!(f.daemon.wait(Duration::from_secs(5)).is_empty());
    STOP.store(false, std::sync::atomic::Ordering::SeqCst);
    assert!(start.elapsed() < Duration::from_secs(1));
}

#[test]
fn learn_arriving_mid_tick_is_not_acked_until_routed() {
    let mut f = fx("*.corp.example\n");
    f.daemon.cycle(&f.sys, Vec::new()).unwrap();
    let (ack, done) = mpsc::channel();
    let learned = f.daemon.p.learned.clone();
    let tx = f.learn_tx.clone();
    // Skip tunnel detection's netstat so the Learn lands after the tick read the learned file.
    *f.sys.on_netstat.lock().unwrap() = Some((
        1,
        Box::new(move || {
            fs::write(&learned, "a.corp.example 198.51.100.9\n").unwrap();
            tx.send(Learn {
                ips: vec!["198.51.100.9".parse().unwrap()],
                ack,
            })
            .unwrap();
        }),
    ));
    f.daemon.cycle(&f.sys, Vec::new()).unwrap();
    assert!(done.try_recv().is_err(), "acked before the IP was routed");
    let acks = f.daemon.wait(Duration::from_secs(1));
    f.daemon.cycle(&f.sys, acks).unwrap();
    done.recv_timeout(Duration::from_millis(10)).unwrap();
    assert_eq!(
        exact(&f.sys.table.lock().unwrap(), "198.51.100.9/32").len(),
        1
    );
}
