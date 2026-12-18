//! Loopback DNS forwarder. Answers for listed wildcard domains are held until the routing
//! thread acks that the learned IPs are routed (split mode), so the first connection uses the VPN.

use super::upstream::Upstreams;
use super::wire;
use std::collections::HashSet;
use std::fs::OpenOptions;
use std::io::{self, Read, Write};
use std::net::{IpAddr, Ipv4Addr, TcpListener, TcpStream, UdpSocket};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex, RwLock};
use std::thread;
use std::time::Duration;

pub type Exchange = Box<dyn Fn(IpAddr, &[u8]) -> io::Result<Vec<u8>> + Send + Sync>;

/// New wildcard IPs for the routing thread; it sends on `ack` once it has tried to route them.
pub struct Learn {
    pub ips: Vec<Ipv4Addr>,
    pub ack: Sender<()>,
}

pub struct Forwarder {
    learned_path: PathBuf,
    learned: Mutex<HashSet<(String, Ipv4Addr)>>,
    /// IPs the router has acked since this process started; only these skip the wait in split mode.
    confirmed: Mutex<HashSet<Ipv4Addr>>,
    suffixes: RwLock<Vec<String>>,
    split_applied: AtomicBool,
    upstreams: Upstreams,
    exchange: Exchange,
    to_router: Mutex<Sender<Learn>>,
    pub route_wait: Duration,
    pub port: u16,
}

impl Forwarder {
    pub fn new(
        learned_path: PathBuf,
        upstreams: Upstreams,
        exchange: Exchange,
        to_router: Sender<Learn>,
    ) -> Self {
        let learned = std::fs::read_to_string(&learned_path)
            .unwrap_or_default()
            .lines()
            .filter_map(|l| {
                let (name, ip) = l.split_once(' ')?;
                Some((name.to_string(), ip.parse().ok()?))
            })
            .collect();
        Forwarder {
            learned_path,
            learned: Mutex::new(learned),
            confirmed: Mutex::new(HashSet::new()),
            suffixes: RwLock::new(Vec::new()),
            split_applied: AtomicBool::new(false),
            upstreams,
            exchange,
            to_router: Mutex::new(to_router),
            route_wait: Duration::from_secs(3),
            port: 0,
        }
    }

    pub fn set_suffixes(&self, suffixes: Vec<String>) {
        *self.suffixes.write().unwrap_or_else(|e| e.into_inner()) = suffixes;
    }

    pub fn set_split_applied(&self, on: bool) {
        self.split_applied.store(on, Ordering::SeqCst);
    }

    /// Reply bytes, or None for a malformed query (dropped like the Python forwarder did).
    pub fn resolve(&self, query: &[u8]) -> Option<Vec<u8>> {
        let (name, _) = wire::question(query).ok()?;
        let Some(reply) = self.forward(&name, query) else {
            return wire::servfail(query);
        };
        let listed = wire::matches(
            &name,
            &self.suffixes.read().unwrap_or_else(|e| e.into_inner()),
        );
        if listed {
            let ips: Vec<Ipv4Addr> = wire::a_records(&reply)
                .into_iter()
                .filter(|ip| wire::routable(*ip))
                .collect();
            let fresh = self.learn(&name, &ips);
            if self.split_applied.load(Ordering::SeqCst) {
                // Duplicates and pairs persisted before a restart wait too, until the router has seen them.
                let unconfirmed = self.unconfirmed(&ips);
                if !unconfirmed.is_empty() {
                    self.wait_for_routes(unconfirmed);
                }
            } else if !fresh.is_empty() {
                self.notify(fresh);
            }
        }
        Some(reply)
    }

    fn forward(&self, name: &str, query: &[u8]) -> Option<Vec<u8>> {
        let servers = match self.upstreams.servers(name, self.port) {
            Ok(s) => s,
            Err(e) => {
                eprintln!("vpn-split-dns: {e}");
                return None;
            }
        };
        for server in servers {
            match (self.exchange)(server, query) {
                Ok(reply) => {
                    self.upstreams.mark_ok(server);
                    return Some(reply);
                }
                Err(_) => self.upstreams.mark_failed(server),
            }
        }
        None
    }

    /// Records new name/IP pairs (the file feeds `status` and survives restarts); returns the new IPs.
    fn learn(&self, name: &str, ips: &[Ipv4Addr]) -> Vec<Ipv4Addr> {
        let mut known = self.learned.lock().unwrap_or_else(|e| e.into_inner());
        let fresh: Vec<Ipv4Addr> = ips
            .iter()
            .copied()
            .filter(|ip| !known.contains(&(name.to_string(), *ip)))
            .collect();
        if fresh.is_empty() {
            return fresh;
        }
        let lines: String = fresh.iter().map(|ip| format!("{name} {ip}\n")).collect();
        let written = OpenOptions::new()
            .append(true)
            .create(true)
            .open(&self.learned_path)
            .and_then(|mut f| f.write_all(lines.as_bytes()));
        if let Err(e) = written {
            eprintln!("vpn-split-dns: {name}: {e}");
            return Vec::new();
        }
        known.extend(fresh.iter().map(|ip| (name.to_string(), *ip)));
        fresh
    }

    /// Only fresh IPs wait: one the router can't route must not stall every later lookup.
    fn unconfirmed(&self, ips: &[Ipv4Addr]) -> Vec<Ipv4Addr> {
        let confirmed = self.confirmed.lock().unwrap_or_else(|e| e.into_inner());
        ips.iter()
            .copied()
            .filter(|ip| !confirmed.contains(ip))
            .collect()
    }

    fn notify(&self, ips: Vec<Ipv4Addr>) -> Option<mpsc::Receiver<()>> {
        let (ack, done) = mpsc::channel();
        let router = self.to_router.lock().unwrap_or_else(|e| e.into_inner());
        router.send(Learn { ips, ack }).ok().map(|_| done)
    }

    /// An ack means the router tried (a conflicting IP is skipped, not retried), so it confirms the IPs.
    fn wait_for_routes(&self, ips: Vec<Ipv4Addr>) {
        let acked = self
            .notify(ips.clone())
            .is_some_and(|done| done.recv_timeout(self.route_wait).is_ok());
        if acked {
            let mut confirmed = self.confirmed.lock().unwrap_or_else(|e| e.into_inner());
            confirmed.extend(ips);
        }
    }
}

pub fn bind(port: u16) -> io::Result<(UdpSocket, TcpListener)> {
    let udp = UdpSocket::bind(("127.0.0.1", port))?;
    let port = udp.local_addr()?.port();
    let tcp = TcpListener::bind(("127.0.0.1", port))?;
    Ok((udp, tcp))
}

pub fn spawn(fwd: Arc<Forwarder>, udp: UdpSocket, tcp: TcpListener) {
    let udp_fwd = fwd.clone();
    thread::spawn(move || serve_udp(udp_fwd, udp));
    thread::spawn(move || serve_tcp(fwd, tcp));
}

fn serve_udp(fwd: Arc<Forwarder>, sock: UdpSocket) {
    let mut buf = vec![0u8; 65535];
    loop {
        let Ok((n, peer)) = sock.recv_from(&mut buf) else {
            continue;
        };
        let (Ok(reply_sock), query) = (sock.try_clone(), buf[..n].to_vec()) else {
            continue;
        };
        let fwd = fwd.clone();
        thread::spawn(move || {
            if let Some(reply) = fwd.resolve(&query) {
                let _ = reply_sock.send_to(&reply, peer);
            }
        });
    }
}

fn serve_tcp(fwd: Arc<Forwarder>, listener: TcpListener) {
    for stream in listener.incoming().flatten() {
        let fwd = fwd.clone();
        thread::spawn(move || {
            let _ = handle_tcp(&fwd, stream);
        });
    }
}

fn handle_tcp(fwd: &Forwarder, mut stream: TcpStream) -> io::Result<()> {
    stream.set_read_timeout(Some(Duration::from_secs(10)))?;
    let mut len = [0u8; 2];
    stream.read_exact(&mut len)?;
    let mut query = vec![0u8; usize::from(u16::from_be_bytes(len))];
    stream.read_exact(&mut query)?;
    if let Some(reply) = fwd.resolve(&query) {
        let size = u16::try_from(reply.len()).map_err(|_| io::Error::other("reply too large"))?;
        stream.write_all(&size.to_be_bytes())?;
        stream.write_all(&reply)?;
    }
    Ok(())
}

#[cfg(test)]
#[path = "server_tests.rs"]
mod tests;
