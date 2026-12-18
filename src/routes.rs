//! Kernel routing table queries.

use crate::entry::valid_ip;
use crate::sys::Sys;

pub const HALVES: [&str; 2] = ["0.0.0.0/1", "128.0.0.0/1"];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hop {
    pub gw: String,
    pub iface: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Route {
    pub dest: String,
    pub hop: Hop,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RouteQueryError;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TunnelError {
    /// No managed tunnel (shell exit 1).
    Absent,
    /// /1 routes exist but don't form one usable tunnel (shell exit 2).
    Ambiguous,
}

pub fn is_utun(iface: &str) -> bool {
    iface
        .strip_prefix("utun")
        .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
}

/// Parses `netstat -rn -f inet`, expanding macOS's compressed destinations to CIDR.
/// Interface-scoped rows (flag I, e.g. VM bridges) never serve unscoped traffic, so they're skipped.
pub fn parse_table(netstat: &str) -> Vec<Route> {
    netstat.lines().filter_map(parse_row).collect()
}

fn parse_row(line: &str) -> Option<Route> {
    let f: Vec<&str> = line.split_whitespace().collect();
    let (dest, gw, flags, iface) = (*f.first()?, *f.get(1)?, *f.get(2)?, *f.get(3)?);
    let iface_ok = iface.starts_with(|c: char| c.is_ascii_lowercase())
        && iface
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit());
    if !iface_ok || flags.contains('I') {
        return None;
    }
    let dest = if dest == "default" { "0.0.0.0/0" } else { dest };
    if !dest.starts_with(|c: char| c.is_ascii_digit()) {
        return None;
    }
    let (ip, prefix) = dest
        .split_once('/')
        .map_or((dest, None), |(i, p)| (i, Some(p)));
    let mut octets: Vec<&str> = ip.split('.').collect();
    let n = octets.len();
    if n > 4 {
        return None;
    }
    octets.resize(4, "0");
    let prefix = prefix.map_or_else(
        || {
            if n == 4 {
                "32".into()
            } else {
                (n * 8).to_string()
            }
        },
        str::to_string,
    );
    Some(Route {
        dest: format!("{}/{prefix}", octets.join(".")),
        hop: Hop {
            gw: gw.into(),
            iface: iface.into(),
        },
    })
}

pub fn route_table(sys: &dyn Sys) -> Result<Vec<Route>, RouteQueryError> {
    sys.output("netstat", &["-rn", "-f", "inet"])
        .map(|s| parse_table(&s))
        .ok_or(RouteQueryError)
}

pub fn exact(table: &[Route], dest: &str) -> Vec<Hop> {
    table
        .iter()
        .filter(|r| r.dest == dest)
        .map(|r| r.hop.clone())
        .collect()
}

pub fn exact_route(sys: &dyn Sys, dest: &str) -> Result<Vec<Hop>, RouteQueryError> {
    Ok(exact(&route_table(sys)?, dest))
}

fn field(text: &str, key: &str) -> Option<String> {
    text.lines()
        .find_map(|l| l.trim().strip_prefix(key).map(|v| v.trim().to_string()))
}

pub fn route_iface(sys: &dyn Sys, ip: &str) -> Option<String> {
    field(&sys.output("route", &["-n", "get", ip])?, "interface:")
}

pub fn scoped_route_iface(sys: &dyn Sys, iface: &str, ip: &str) -> Option<String> {
    field(
        &sys.output("route", &["-n", "get", "-ifscope", iface, ip])?,
        "interface:",
    )
}

/// utun interfaces whose point-to-point peer is `gw`.
pub fn ifaces_for_gw(sys: &dyn Sys, gw: &str) -> Vec<String> {
    let text = sys.output("ifconfig", &[]).unwrap_or_default();
    let needle = format!("--> {gw} ");
    let mut current = String::new();
    let mut found = Vec::new();
    for line in text.lines() {
        if line.starts_with(|c: char| c.is_ascii_lowercase()) {
            current = line.split(':').next().unwrap_or("").to_string();
        }
        if line.contains(&needle) && is_utun(&current) {
            found.push(current.clone());
        }
    }
    found
}

pub fn iface_up(sys: &dyn Sys, iface: &str) -> bool {
    sys.output("ifconfig", &[iface])
        .is_some_and(|t| t.contains("<UP,"))
}

pub fn tunnel_live(sys: &dyn Sys, hop: &Hop) -> bool {
    ifaces_for_gw(sys, &hop.gw) == [hop.iface.clone()] && iface_up(sys, &hop.iface)
}

/// The managed VPN: both /1 halves via the same utun, or (once split removed them) the journaled hop.
pub fn tunnel(sys: &dyn Sys, journaled: Option<Hop>) -> Result<Hop, TunnelError> {
    let table = route_table(sys).map_err(|_| TunnelError::Absent)?;
    let first = exact(&table, HALVES[0]);
    let second = exact(&table, HALVES[1]);
    let hop = if first.is_empty() && second.is_empty() {
        journaled.ok_or(TunnelError::Absent)?
    } else {
        match (first.as_slice(), second.as_slice()) {
            ([a], [b]) if a == b && valid_ip(&a.gw) && is_utun(&a.iface) => a.clone(),
            _ => return Err(TunnelError::Ambiguous),
        }
    };
    if tunnel_live(sys, &hop) {
        Ok(hop)
    } else {
        Err(TunnelError::Absent)
    }
}

#[cfg(test)]
#[path = "routes_tests.rs"]
mod tests;
