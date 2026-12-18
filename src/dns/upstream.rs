//! Upstream resolver discovery and exchange.
use std::collections::HashMap;
use std::io::{self, Read, Write};
use std::net::{IpAddr, SocketAddr, TcpStream, UdpSocket};
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant};

pub fn parse(scutil_dns: &str, name: &str, own_port: u16) -> Vec<IpAddr> {
    let text = scutil_dns
        .split("DNS configuration (for scoped queries)")
        .next()
        .unwrap_or_default();
    let mut default = None;
    let mut best = None;
    for block in text.split("resolver #").skip(1) {
        let fields: Vec<_> = block
            .lines()
            .filter_map(|line| line.split_once(':'))
            .map(|(k, v)| (k.trim(), v.trim()))
            .collect();
        let servers: Vec<_> = fields
            .iter()
            .filter(|(k, _)| k.starts_with("nameserver["))
            .filter_map(|(_, v)| v.parse::<IpAddr>().ok())
            .collect();
        if servers.is_empty()
            || fields
                .iter()
                .any(|(k, v)| *k == "port" && v.parse::<u16>() == Ok(own_port))
        {
            continue;
        }
        let domain = fields
            .iter()
            .find(|(k, _)| *k == "domain")
            .map(|(_, v)| v.to_lowercase());
        if let Some(domain) = domain {
            if (name == domain || name.strip_suffix(&domain).is_some_and(|s| s.ends_with('.')))
                && best.as_ref().is_none_or(|(len, _)| domain.len() > *len)
            {
                best = Some((domain.len(), servers));
            }
        } else if default.is_none() {
            default = Some(servers);
        }
    }
    best.map(|(_, servers)| servers)
        .or(default)
        .unwrap_or_default()
}

#[derive(Default)]
struct State {
    cached: Option<(Instant, String)>,
    failed: HashMap<IpAddr, Instant>,
}

pub struct Upstreams {
    fetch: Box<dyn Fn() -> io::Result<String> + Send + Sync>,
    now: Box<dyn Fn() -> Instant + Send + Sync>,
    state: Mutex<State>,
}

impl Upstreams {
    pub fn new(
        fetch: Box<dyn Fn() -> io::Result<String> + Send + Sync>,
        now: Box<dyn Fn() -> Instant + Send + Sync>,
    ) -> Self {
        Self {
            fetch,
            now,
            state: Mutex::new(State::default()),
        }
    }

    pub fn system() -> Self {
        Self::new(Box::new(fetch_system), Box::new(Instant::now))
    }

    pub fn servers(&self, name: &str, own_port: u16) -> io::Result<Vec<IpAddr>> {
        let mut state = self
            .state
            .lock()
            .map_err(|_| io::Error::other("upstream lock poisoned"))?;
        let now = (self.now)();
        if state.cached.as_ref().is_none_or(|(stamp, _)| {
            now.saturating_duration_since(*stamp) > Duration::from_secs(10)
        }) {
            match (self.fetch)() {
                Ok(text) => state.cached = Some(((self.now)(), text)),
                Err(error) => {
                    if let Some((stamp, _)) = state.cached.as_mut() {
                        eprintln!("vpn-split-dns: {error}; reusing previous resolvers");
                        *stamp = (self.now)();
                    } else {
                        return Err(error);
                    }
                }
            }
        }
        let mut servers = parse(
            &state.cached.as_ref().expect("cache populated").1,
            name,
            own_port,
        );
        servers.sort_by_key(|server| {
            state.failed.get(server).is_some_and(|stamp| {
                now.saturating_duration_since(*stamp) < Duration::from_secs(60)
            })
        });
        Ok(servers)
    }

    pub fn mark_failed(&self, server: IpAddr) {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .failed
            .insert(server, (self.now)());
    }

    pub fn mark_ok(&self, server: IpAddr) {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .failed
            .remove(&server);
    }
}

fn fetch_system() -> io::Result<String> {
    let mut child = Command::new("/usr/sbin/scutil")
        .arg("--dns")
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let mut stdout = child
        .stdout
        .take()
        .ok_or_else(|| io::Error::other("missing stdout"))?;
    let reader = std::thread::spawn(move || {
        let mut text = String::new();
        stdout.read_to_string(&mut text).map(|_| text)
    });
    let start = Instant::now();
    let result = loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                break if status.success() {
                    Ok(())
                } else {
                    Err(io::Error::other("scutil failed"))
                }
            }
            Ok(None) if start.elapsed() < Duration::from_secs(5) => {
                std::thread::sleep(Duration::from_millis(10))
            }
            Ok(None) => {
                let _ = child.kill();
                let _ = child.wait();
                break Err(io::Error::new(io::ErrorKind::TimedOut, "scutil timed out"));
            }
            Err(error) => {
                let _ = child.kill();
                let _ = child.wait();
                break Err(error);
            }
        }
    };
    let text = reader
        .join()
        .map_err(|_| io::Error::other("stdout reader panicked"))?;
    result?;
    text
}

pub fn exchange(server: IpAddr, query: &[u8]) -> io::Result<Vec<u8>> {
    exchange_port(server, 53, query)
}

pub fn exchange_port(server: IpAddr, port: u16, query: &[u8]) -> io::Result<Vec<u8>> {
    if query.len() < 2 || query.len() > usize::from(u16::MAX) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid query length",
        ));
    }
    let address = SocketAddr::new(server, port);
    let socket = UdpSocket::bind(if server.is_ipv4() {
        "0.0.0.0:0"
    } else {
        "[::]:0"
    })?;
    socket.connect(address)?;
    socket.send(query)?;
    let deadline = Instant::now() + Duration::from_secs(2);
    let mut buffer = vec![0; 65535];
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "DNS reply timed out",
            ));
        }
        socket.set_read_timeout(Some(remaining))?;
        let size = socket.recv(&mut buffer)?;
        if size < 3 || buffer[..2] != query[..2] {
            continue;
        }
        buffer.truncate(size);
        if buffer[2] & 2 != 0 {
            return Ok(exchange_tcp(address, query).unwrap_or(buffer));
        }
        return Ok(buffer);
    }
}

fn exchange_tcp(address: SocketAddr, query: &[u8]) -> io::Result<Vec<u8>> {
    let timeout = Duration::from_secs(3);
    let mut socket = TcpStream::connect_timeout(&address, timeout)?;
    socket.set_read_timeout(Some(timeout))?;
    socket.set_write_timeout(Some(timeout))?;
    socket.write_all(&(query.len() as u16).to_be_bytes())?;
    socket.write_all(query)?;
    let mut size = [0; 2];
    socket.read_exact(&mut size)?;
    let mut reply = vec![0; usize::from(u16::from_be_bytes(size))];
    socket.read_exact(&mut reply)?;
    Ok(reply)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;
    use std::sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    };

    const TEXT: &str = "DNS configuration\nresolver #1\nnameserver[0] : 10.1.0.2\nnameserver[1] : 8.8.8.8\nresolver #2\ndomain : stg.example\nnameserver[0] : 127.0.0.1\nport : 53535\nresolver #3\ndomain : example\nnameserver[0] : 10.9.0.1\nresolver #4\ndomain : internal.stg.example\nnameserver[0] : 10.9.0.2\nDNS configuration (for scoped queries)\nresolver #1\nnameserver[0] : 9.9.9.9\n";

    #[test]
    fn upstream_prefers_matching_split_dns_resolver() {
        for (name, expected) in [
            ("a.internal.stg.example", vec!["10.9.0.2"]),
            ("a.stg.example", vec!["10.9.0.1"]),
            ("a.other.test", vec!["10.1.0.2", "8.8.8.8"]),
        ] {
            assert_eq!(
                parse(TEXT, name, 53535),
                expected
                    .iter()
                    .map(|s| s.parse::<IpAddr>().unwrap())
                    .collect::<Vec<_>>()
            );
        }
        assert_eq!(
            parse(TEXT, "internal.stg.example", 53535),
            vec!["10.9.0.2".parse::<IpAddr>().unwrap()]
        );
        assert!(parse("resolver #1\nnameserver[0] : invalid", "x", 53).is_empty());
    }

    #[test]
    fn upstreams_loads_on_first_query_even_at_low_monotonic_clock() {
        let count = Arc::new(AtomicUsize::new(0));
        let calls = count.clone();
        let start = Instant::now();
        let upstreams = Upstreams::new(
            Box::new(move || {
                calls.fetch_add(1, Ordering::SeqCst);
                Ok(TEXT.into())
            }),
            Box::new(move || start),
        );
        for _ in 0..2 {
            assert_eq!(upstreams.servers("other", 53535).unwrap().len(), 2);
        }
        assert_eq!(count.load(Ordering::SeqCst), 1);
        fn assert_shared<T: Send + Sync>() {}
        assert_shared::<Upstreams>();
    }

    #[test]
    fn upstreams_keep_last_config_when_refresh_times_out() {
        let elapsed = Arc::new(AtomicUsize::new(0));
        let clock = elapsed.clone();
        let calls = AtomicUsize::new(0);
        let start = Instant::now();
        let upstreams = Upstreams::new(
            Box::new(move || {
                if calls.fetch_add(1, Ordering::SeqCst) == 0 {
                    Ok(TEXT.into())
                } else {
                    Err(io::Error::new(io::ErrorKind::TimedOut, "timeout"))
                }
            }),
            Box::new(move || start + Duration::from_secs(clock.load(Ordering::SeqCst) as u64)),
        );
        let first = upstreams.servers("other", 53535).unwrap();
        elapsed.store(11, Ordering::SeqCst);
        assert_eq!(upstreams.servers("other", 53535).unwrap(), first);
        let empty = Upstreams::new(
            Box::new(|| Err(io::Error::other("failed"))),
            Box::new(Instant::now),
        );
        assert!(empty.servers("other", 53535).is_err());
    }

    #[test]
    fn unreachable_upstream_is_tried_last_after_a_failure() {
        let elapsed = Arc::new(AtomicUsize::new(0));
        let clock = elapsed.clone();
        let start = Instant::now();
        let upstreams = Upstreams::new(
            Box::new(|| Ok(TEXT.into())),
            Box::new(move || start + Duration::from_secs(clock.load(Ordering::SeqCst) as u64)),
        );
        let original = upstreams.servers("other", 53535).unwrap();
        upstreams.mark_failed(original[0]);
        assert_eq!(
            upstreams.servers("other", 53535).unwrap(),
            vec![original[1], original[0]]
        );
        upstreams.mark_ok(original[0]);
        assert_eq!(upstreams.servers("other", 53535).unwrap(), original);
        upstreams.mark_failed(original[0]);
        elapsed.store(60, Ordering::SeqCst);
        assert_eq!(upstreams.servers("other", 53535).unwrap(), original);
    }

    #[test]
    fn exchange_retries_truncated_reply_over_tcp() {
        let tcp = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = tcp.local_addr().unwrap().port();
        let udp = UdpSocket::bind((std::net::Ipv4Addr::LOCALHOST, port)).unwrap();
        udp.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        tcp.set_nonblocking(true).unwrap();
        let worker = std::thread::spawn(move || {
            let mut buf = [0; 512];
            let (_, peer) = udp.recv_from(&mut buf).unwrap();
            udp.send_to(&[0, 0, 0], peer).unwrap();
            udp.send_to(&[0x12, 0x34, 2], peer).unwrap();
            let start = Instant::now();
            let mut stream = loop {
                match tcp.accept() {
                    Ok((s, _)) => break s,
                    Err(e)
                        if e.kind() == io::ErrorKind::WouldBlock
                            && start.elapsed() < Duration::from_secs(5) =>
                    {
                        std::thread::sleep(Duration::from_millis(5))
                    }
                    Err(e) => panic!("{e}"),
                }
            };
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let mut request = [0; 5];
            stream.read_exact(&mut request).unwrap();
            assert_eq!(request, [0, 3, 0x12, 0x34, 0]);
            for byte in [0, 4, 0x12, 0x34, 0x80, 0] {
                stream.write_all(&[byte]).unwrap();
            }
        });
        assert_eq!(
            exchange_port("127.0.0.1".parse().unwrap(), port, &[0x12, 0x34, 0]).unwrap(),
            [0x12, 0x34, 0x80, 0]
        );
        worker.join().unwrap();
    }
}
