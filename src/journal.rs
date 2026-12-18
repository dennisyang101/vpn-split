//! Run-dir state: the route journal (`state`) and wildcard IPs learned by the DNS forwarder (`learned`).

use crate::config::Paths;
use crate::entry::{canonical, valid_ip};
use crate::routes::{is_utun, Hop};
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::net::Ipv4Addr;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

/// Parsed `key=value` lines, in file order; keys repeat (desired=, owned=, removed=).
#[derive(Debug, Clone, Default)]
pub struct State {
    lines: Vec<(String, String)>,
}

impl State {
    pub fn parse(text: &str) -> Self {
        let lines = text
            .lines()
            .filter_map(|l| {
                l.split_once('=')
                    .map(|(k, v)| (k.to_string(), v.to_string()))
            })
            .collect();
        State { lines }
    }

    pub fn get(&self, key: &str) -> Option<&str> {
        self.lines
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.as_str())
    }

    pub fn values(&self, key: &str) -> Vec<&str> {
        self.lines
            .iter()
            .filter(|(k, _)| k == key)
            .map(|(_, v)| v.as_str())
            .collect()
    }

    pub fn has(&self, key: &str, value: &str) -> bool {
        self.lines.iter().any(|(k, v)| k == key && v == value)
    }

    /// The journaled tunnel, only if it is well-formed.
    pub fn hop(&self) -> Option<Hop> {
        let (gw, iface) = (self.get("gw")?, self.get("iface")?);
        (valid_ip(gw) && is_utun(iface)).then(|| Hop {
            gw: gw.into(),
            iface: iface.into(),
        })
    }
}

pub fn read(path: &Path) -> Result<Option<State>, String> {
    match fs::read_to_string(path) {
        Ok(text) => Ok(Some(State::parse(&text))),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("無法讀取路由狀態：{e}")),
    }
}

/// Journaled tunnel hop, or None when there is no (valid) state.
pub fn journaled_hop(p: &Paths) -> Option<Hop> {
    read(&p.state).ok().flatten().and_then(|s| s.hop())
}

#[cfg(test)]
thread_local! {
    static APPENDS_LEFT: std::cell::Cell<usize> = const { std::cell::Cell::new(usize::MAX) };
}

/// Test seam: let `n` more appends succeed on this thread, then fail.
#[cfg(test)]
pub fn fail_append_after(n: usize) {
    APPENDS_LEFT.with(|c| c.set(n));
}

pub fn append(path: &Path, key: &str, value: &str) -> io::Result<()> {
    #[cfg(test)]
    {
        let left = APPENDS_LEFT.with(|c| c.get());
        if left == 0 {
            return Err(io::Error::other("injected journal failure"));
        }
        APPENDS_LEFT.with(|c| c.set(left.saturating_sub(1)));
    }
    let mut f = OpenOptions::new().append(true).create(true).open(path)?;
    f.write_all(format!("{key}={value}\n").as_bytes())
}

/// Replaces `path` via `path.<suffix>` + rename, mode 644 so users can read status.
pub fn replace(path: &Path, suffix: &str, content: &str) -> io::Result<()> {
    let tmp = path.with_extension(suffix);
    let result = fs::write(&tmp, content)
        .and_then(|_| fs::set_permissions(&tmp, fs::Permissions::from_mode(0o644)))
        .and_then(|_| fs::rename(&tmp, path));
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
}

fn wildcard_suffixes(entries: &[String]) -> Vec<&str> {
    entries
        .iter()
        .filter_map(|e| e.strip_prefix("*."))
        .collect()
}

fn valid_learned_name(name: &str) -> bool {
    name.contains('.')
        && name.split('.').all(|l| {
            !l.is_empty()
                && l.bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
        })
}

/// Learned `name ip` pairs whose name sits under a currently listed wildcard suffix.
pub fn learned_pairs(p: &Paths, entries: &[String]) -> Vec<(String, Ipv4Addr)> {
    let suffixes = wildcard_suffixes(entries);
    if suffixes.is_empty() {
        return Vec::new();
    }
    let text = fs::read_to_string(&p.learned).unwrap_or_default();
    text.lines()
        .filter_map(|line| {
            let mut f = line.split_whitespace();
            let (name, ip, rest) = (f.next()?, f.next()?, f.next());
            if rest.is_some() || !valid_learned_name(name) || !valid_ip(ip) {
                return None;
            }
            let covered = suffixes
                .iter()
                .any(|s| name.strip_suffix(s).is_some_and(|pre| pre.ends_with('.')));
            if !covered {
                return None;
            }
            Some((name.to_string(), ip.parse().ok()?))
        })
        .collect()
}

pub fn learned_targets(p: &Paths, entries: &[String]) -> Vec<String> {
    learned_pairs(p, entries)
        .iter()
        .filter_map(|(_, ip)| canonical(&ip.to_string()))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn learned_pairs_keep_only_names_under_listed_wildcards() {
        let dir = tempfile::tempdir().unwrap();
        let p = Paths::new(dir.path().join("c"), dir.path().to_path_buf(), false, None);
        std::fs::write(
            &p.learned,
            "a.corp.example 198.51.100.1\ncorp.example 198.51.100.2\nx.other.example 198.51.100.3\nb.corp.example 999.1.1.1\nB.corp.example 198.51.100.4\nc.corp.example 198.51.100.5 extra\n",
        )
        .unwrap();
        let entries = vec!["*.corp.example".to_string(), "other.example".to_string()];
        let pairs = learned_pairs(&p, &entries);
        assert_eq!(
            pairs,
            [("a.corp.example".to_string(), Ipv4Addr::new(198, 51, 100, 1))]
        );
        assert_eq!(learned_targets(&p, &entries), ["198.51.100.1/32"]);
        assert!(learned_pairs(&p, &entries[1..]).is_empty());
    }

    #[test]
    fn state_hop_requires_valid_gateway_and_utun() {
        assert!(State::parse("gw=10.8.0.1\niface=utun7\n").hop().is_some());
        assert!(State::parse("gw=10.8.0.1\niface=en0\n").hop().is_none());
        assert!(State::parse("gw=bad\niface=utun7\n").hop().is_none());
    }
}
