use crate::{
    config::{self, Mode, Paths, Provider},
    entry,
    error::{CmdResult, Failure},
    journal, routes,
    sys::Sys,
    txn,
};
mod render;
mod speedtest;
pub use render::{render_info, render_status};
pub use speedtest::speedtest;
const SPEED: &str = "speed.cloudflare.com";
const ECHO: &str = "api.ipify.org";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RoutingKind {
    Managed,
    External,
    Unverified,
}

impl RoutingKind {
    fn as_str(self) -> &'static str {
        match self {
            Self::Managed => "managed",
            Self::External => "external",
            Self::Unverified => "unverified",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Connection {
    Connected,
    Disconnected,
    Unknown,
}

impl Connection {
    fn as_str(self) -> &'static str {
        match self {
            Self::Connected => "yes",
            Self::Disconnected => "no",
            Self::Unknown => "unknown",
        }
    }
}

#[derive(Debug)]
enum DomainRoute {
    Vpn(String),
    Direct(String),
    Unknown(String),
    Wildcard(usize),
}

#[derive(Debug)]
struct Domain {
    name: String,
    route: DomainRoute,
}

#[derive(Debug)]
pub struct Info {
    routing_kind: RoutingKind,
    provider: Provider,
    connected: Connection,
    iface: String,
    mode: Mode,
    applied_mode: String,
    daemon_running: bool,
    lan_if: String,
    lan_ip: String,
    current: Probe,
    vpn_ip: String,
    domains: Vec<Domain>,
}

fn iface(sys: &dyn Sys, ip: &str) -> String {
    routes::route_iface(sys, ip).unwrap_or_default()
}
fn decimal(s: &str) -> Option<f64> {
    let mut parts = s.split('.');
    let a = parts.next()?;
    if a.is_empty() || !a.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    if let Some(b) = parts.next() {
        if b.is_empty() || !b.bytes().all(|c| c.is_ascii_digit()) {
            return None;
        }
    }
    if parts.next().is_some() {
        return None;
    }
    s.parse().ok()
}
fn ms(s: f64) -> String {
    format!("{:.0}", s * 1000.0)
}
#[derive(Default, Debug)]
struct Probe {
    public: String,
    via: String,
    ms: String,
}
fn parse_probe(out: &str) -> Option<(&str, &str, f64)> {
    let public = out.lines().find_map(|l| l.strip_prefix("ip="))?;
    let mut remote = out
        .lines()
        .find_map(|l| l.strip_prefix("VS_REMOTE "))?
        .split_whitespace();
    let ip = remote.next()?;
    let seconds = decimal(remote.next()?)?;
    (entry::valid_ip(public) && entry::valid_ip(ip)).then_some((public, ip, seconds))
}
fn probe(sys: &dyn Sys) -> Probe {
    let out = sys
        .output(
            "curl",
            &[
                "-4",
                "-fsS",
                "--max-time",
                "5",
                "-w",
                "\nVS_REMOTE %{remote_ip} %{time_connect}\n",
                &format!("https://{SPEED}/cdn-cgi/trace"),
            ],
        )
        .unwrap_or_default();
    match parse_probe(&out) {
        Some((public, remote, seconds)) => Probe {
            public: public.into(),
            via: routes::route_iface(sys, remote).unwrap_or("unknown".into()),
            ms: ms(seconds),
        },
        None => Probe::default(),
    }
}
fn diagnostic_tunnel(sys: &dyn Sys, p: &Paths) -> Option<(RoutingKind, String)> {
    match routes::tunnel(sys, journal::journaled_hop(p)) {
        Ok(h) => return Some((RoutingKind::Managed, h.iface)),
        Err(routes::TunnelError::Ambiguous) => return None,
        _ => {}
    }
    let table = routes::route_table(sys).ok()?;
    if table
        .iter()
        .any(|r| routes::HALVES.contains(&r.dest.as_str()))
        || !state(p, "gw").is_empty()
    {
        return None;
    }
    let ips = txn::resolve(sys, SPEED);
    if ips.is_empty() {
        return None;
    }
    let selected = iface(sys, &ips[0]);
    if !routes::is_utun(&selected)
        || ips
            .iter()
            .skip(1)
            .any(|ip| !entry::valid_ip(ip) || iface(sys, ip) != selected)
    {
        return None;
    }
    let details = sys.output("ifconfig", &[&selected])?;
    if !details.starts_with(&format!("{selected}:"))
        || !details.contains("<UP,")
        || !details.lines().any(|l| {
            let f: Vec<_> = l.split_whitespace().collect();
            f.first() == Some(&"inet") && f.get(1).is_some_and(|s| entry::valid_ip(s))
        })
    {
        return None;
    }
    Some((RoutingKind::External, selected))
}
fn scutil_state(out: &str) -> Connection {
    match out.lines().next() {
        Some("Connected") => Connection::Connected,
        Some("Disconnected") => Connection::Disconnected,
        _ => Connection::Unknown,
    }
}
fn connected(sys: &dyn Sys, provider: &Provider, iface: &str) -> Connection {
    if !iface.is_empty() {
        return Connection::Connected;
    }
    if let Provider::Scutil(service) = provider {
        return sys
            .output("scutil", &["--nc", "status", service])
            .map(|s| scutil_state(&s))
            .unwrap_or(Connection::Unknown);
    }
    Connection::Disconnected
}
fn state(p: &Paths, key: &str) -> String {
    journal::read(&p.state)
        .ok()
        .flatten()
        .and_then(|s| s.get(key).map(str::to_owned))
        .unwrap_or_default()
}
fn daemon(sys: &dyn Sys, p: &Paths) -> &'static str {
    let pid = std::fs::read_to_string(p.run_dir.join("lock/pid")).unwrap_or_default();
    let pid = pid.trim_end_matches('\n');
    if !pid.is_empty()
        && pid.bytes().all(|b| b.is_ascii_digit())
        && sys
            .output("ps", &["-p", pid, "-o", "uid=", "-o", "command="])
            .is_some_and(|s| {
                s.split_whitespace().next() == Some("0")
                    && s.trim_end_matches('\n')
                        .ends_with(" /Library/PrivilegedHelperTools/local.vpn-split daemon")
            })
    {
        "running"
    } else {
        "stopped"
    }
}
pub fn list_is_read_only(sys: &dyn Sys, p: &Paths) -> bool {
    matches!(diagnostic_tunnel(sys, p), Some((RoutingKind::External, _)))
}

pub fn collect(sys: &dyn Sys, p: &Paths) -> Result<Info, Failure> {
    let provider = config::provider(p)?;
    let entries = config::entries(p)?;
    let (kind, tun) = diagnostic_tunnel(sys, p).unwrap_or((RoutingKind::Unverified, String::new()));
    let probe = probe(sys);
    let mut vpn = String::new();
    if !tun.is_empty() && probe.via == tun {
        vpn = probe.public.clone();
    } else if !tun.is_empty() && entries.iter().any(|s| s == ECHO) {
        if let Some(out) = sys.output(
            "curl",
            &[
                "-4",
                "-fsS",
                "--max-time",
                "5",
                "-w",
                "\nVS_REMOTE %{remote_ip}\n",
                &format!("https://{ECHO}"),
            ],
        ) {
            let public = out.lines().next().unwrap_or("");
            let remote = out
                .lines()
                .find_map(|s| s.strip_prefix("VS_REMOTE "))
                .unwrap_or("");
            if entry::valid_ip(public) && entry::valid_ip(remote) && iface(sys, remote) == tun {
                vpn = public.into();
            }
        }
    }
    let lan = iface(sys, "default");
    let applied = state(p, "applied");
    let connected = connected(sys, &provider, &tun);
    let mode = config::mode(p)?;
    let daemon_running = daemon(sys, p) == "running";
    let lan_ip = sys
        .output("ipconfig", &["getifaddr", &lan])
        .unwrap_or_default()
        .trim_end_matches('\n')
        .to_owned();
    let mut domains = Vec::with_capacity(entries.len());
    for host in &entries {
        if entry::valid_wildcard(host) {
            let ips: std::collections::HashSet<_> = journal::learned_pairs(p, &entries)
                .into_iter()
                .filter(|(n, _)| n.ends_with(&host[1..]))
                .map(|(_, ip)| ip)
                .collect();
            domains.push(Domain {
                name: host.clone(),
                route: DomainRoute::Wildcard(ips.len()),
            });
            continue;
        }
        let ip = if entry::is_route_target(host) {
            host.split('/').next().unwrap().to_string()
        } else {
            txn::resolve(sys, host).first().cloned().unwrap_or_default()
        };
        let via = if ip.is_empty() {
            String::new()
        } else {
            iface(sys, &ip)
        };
        let route = if !tun.is_empty() && via == tun {
            DomainRoute::Vpn(ip)
        } else if !via.is_empty() && !via.starts_with("utun") {
            DomainRoute::Direct(ip)
        } else {
            DomainRoute::Unknown(ip)
        };
        domains.push(Domain {
            name: host.clone(),
            route,
        });
    }
    Ok(Info {
        routing_kind: kind,
        provider,
        connected,
        iface: tun,
        mode,
        applied_mode: applied,
        daemon_running,
        lan_if: lan,
        lan_ip,
        current: probe,
        vpn_ip: vpn,
        domains,
    })
}
pub fn routing_plan(sys: &dyn Sys, p: &Paths) -> CmdResult {
    let hop = routes::tunnel(sys, journal::journaled_hop(p))
        .map_err(|_| "未偵測到支援的互補 /1 point-to-point utun VPN")?;
    println!(
        "tunnel={} {}\nmode={}",
        hop.gw,
        hop.iface,
        config::mode(p)?.as_str()
    );
    let entries = config::entries(p)?;
    for target in txn::build_targets(sys, &entries)? {
        println!("{target}");
    }
    for target in journal::learned_targets(p, &entries) {
        println!("{target}");
    }
    Ok(())
}
pub fn doctor(sys: &dyn Sys, p: &Paths) -> CmdResult {
    let provider = config::provider(p)?;
    config::entries(p)?;
    let tun = diagnostic_tunnel(sys, p)
        .map(|(_, i)| i)
        .unwrap_or_default();
    println!(
        "provider={}\nconnected={}\ndaemon={}\napplied_mode={}",
        provider.kind(),
        connected(sys, &provider, &tun).as_str(),
        daemon(sys, p),
        state(p, "applied")
    );
    routing_plan(sys, p)
}
pub fn check(sys: &dyn Sys, host: &str) -> CmdResult {
    let host = entry::normalize(host)?;
    if entry::valid_wildcard(&host) {
        return Err(format!("萬用網域無法直接測試，請改測其中一台主機：{host}").into());
    }
    if entry::is_route_target(&host) {
        println!(
            "{host} interface={}",
            iface(sys, host.split('/').next().unwrap())
        );
        return Ok(());
    }
    let Some(out) = sys.output(
        "curl",
        &[
            "-4",
            "-sS",
            "--max-time",
            "6",
            "-o",
            "/dev/null",
            "-w",
            "%{remote_ip} %{http_code} %{time_total}",
            &format!("https://{host}/"),
        ],
    ) else {
        println!("{host} HTTPS=failed");
        return Err(Failure(String::new(), 1));
    };
    let f: Vec<_> = out.split_whitespace().collect();
    if f.len() < 3
        || !entry::valid_ip(f[0])
        || f[1].len() != 3
        || !f[1].bytes().all(|b| b.is_ascii_digit())
        || !(b'1'..=b'5').contains(&f[1].as_bytes()[0])
        || decimal(f[2]).is_none()
    {
        return Err(Failure(String::new(), 1));
    }
    println!(
        "{host} HTTPS={} remote={} interface={} total_ms={}",
        f[1],
        f[0],
        routes::route_iface(sys, f[0]).unwrap_or("unknown".into()),
        ms(decimal(f[2]).unwrap())
    );
    Ok(())
}
pub fn health(sys: &dyn Sys, p: &Paths) -> CmdResult {
    let mut failed = false;
    for host in config::entries(p)? {
        if !entry::valid_wildcard(&host) {
            if let Err(Failure(msg, _)) = check(sys, &host) {
                if !msg.is_empty() {
                    eprintln!("vpn-split: {msg}");
                }
                failed = true;
            }
        }
    }
    if failed {
        Err(Failure(String::new(), 1))
    } else {
        Ok(())
    }
}
#[cfg(test)]
#[path = "diag_tests.rs"]
mod tests;
