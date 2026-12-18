//! Host list entry validation.

use std::net::Ipv4Addr;

/// Dotted-quad IPv4 without leading zeros, matching the shell `valid_ip`.
pub fn valid_ip(s: &str) -> bool {
    let parts: Vec<&str> = s.split('.').collect();
    parts.len() == 4 && parts.iter().all(|p| valid_octet(p))
}

fn valid_octet(p: &str) -> bool {
    (1..=3).contains(&p.len())
        && p.bytes().all(|b| b.is_ascii_digit())
        && (p == "0" || !p.starts_with('0'))
        && p.parse::<u16>().is_ok_and(|n| n <= 255)
}

pub fn valid_cidr(s: &str) -> bool {
    let Some((ip, prefix)) = s.split_once('/') else {
        return false;
    };
    (1..=2).contains(&prefix.len())
        && prefix.bytes().all(|b| b.is_ascii_digit())
        && valid_ip(ip)
        && prefix.parse::<u8>().is_ok_and(|n| n <= 32)
}

pub fn valid_domain(s: &str) -> bool {
    s.len() <= 253
        && s.contains('.')
        && !s.bytes().all(|b| b.is_ascii_digit() || b == b'.')
        && s.split('.').all(valid_label)
}

fn valid_label(l: &str) -> bool {
    let b = l.as_bytes();
    let alnum = |c: &u8| c.is_ascii_lowercase() || c.is_ascii_digit();
    !b.is_empty()
        && b.len() <= 63
        && alnum(&b[0])
        && alnum(&b[b.len() - 1])
        && b.iter().all(|c| alnum(c) || *c == b'-')
}

pub fn valid_wildcard(s: &str) -> bool {
    s.strip_prefix("*.").is_some_and(valid_domain)
}

pub fn is_route_target(s: &str) -> bool {
    valid_ip(s) || valid_cidr(s)
}

/// Lowercases, strips URL scheme/path/port, and validates. Errors carry the user-facing message.
pub fn normalize(raw: &str) -> Result<String, String> {
    let mut v = raw.to_ascii_lowercase();
    if let Some(rest) = v
        .strip_prefix("http://")
        .or_else(|| v.strip_prefix("https://"))
    {
        let host = rest.split(['/', '?', '#']).next().unwrap_or("");
        v = host.split(':').next().unwrap_or("").to_string();
    }
    if valid_ip(&v) || valid_cidr(&v) || valid_domain(&v) || valid_wildcard(&v) {
        Ok(v)
    } else {
        Err(format!("無效的網域、*.萬用網域、IPv4 或 CIDR：{raw}"))
    }
}

/// `a.b.c.d` → `a.b.c.d/32`; CIDR → network address with host bits cleared.
pub fn canonical(s: &str) -> Option<String> {
    if valid_ip(s) {
        return Some(format!("{s}/32"));
    }
    if !valid_cidr(s) {
        return None;
    }
    let (ip, prefix) = s.split_once('/')?;
    let prefix: u32 = prefix.parse().ok()?;
    let n = u32::from(ip.parse::<Ipv4Addr>().ok()?);
    let mask = if prefix == 0 {
        0
    } else {
        u32::MAX << (32 - prefix)
    };
    Some(format!("{}/{prefix}", Ipv4Addr::from(n & mask)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ok(raw: &str) -> String {
        normalize(raw).unwrap()
    }

    #[test]
    fn url_port_and_path_are_stripped() {
        assert_eq!(ok("HTTPS://Example.COM:8443/path?q=1"), "example.com");
        assert_eq!(ok("http://a.example.org#frag"), "a.example.org");
    }

    #[test]
    fn cidr_is_kept_verbatim_by_normalize() {
        assert_eq!(ok("192.0.2.7/24"), "192.0.2.7/24");
    }

    #[test]
    fn canonical_masks_network_and_adds_host_prefix() {
        assert_eq!(canonical("192.0.2.99/24").as_deref(), Some("192.0.2.0/24"));
        assert_eq!(canonical("192.0.2.9").as_deref(), Some("192.0.2.9/32"));
        assert_eq!(canonical("10.1.2.3/0").as_deref(), Some("0.0.0.0/0"));
        assert_eq!(canonical("example.com"), None);
    }

    #[test]
    fn rejects_invalid_ipv4() {
        for bad in [
            "256.2.3.4",
            "01.2.3.4",
            "1.2.3",
            "1.2.3.4.5",
            "1.2.3.-4",
            "1.2.3.1234",
        ] {
            assert!(normalize(bad).is_err(), "{bad}");
        }
        assert!(valid_ip("0.0.0.0"));
        assert!(valid_ip("255.255.255.255"));
    }

    #[test]
    fn rejects_oversized_or_malformed_prefix() {
        for bad in [
            "192.0.2.1/33",
            "192.0.2.1/",
            "192.0.2.1/abc",
            "192.0.2.1/123",
        ] {
            assert!(normalize(bad).is_err(), "{bad}");
        }
        assert!(valid_cidr("192.0.2.1/08"));
    }

    #[test]
    fn rejects_malformed_domains() {
        let long_label = format!("{}.com", "a".repeat(64));
        let long_name = format!("{}.com", ["abcdefghi"; 26].join("."));
        for bad in [
            "bad..example",
            "localhost",
            "-a.com",
            "a-.com",
            "a_b.com",
            "1.2.3",
            &long_label,
            &long_name,
        ] {
            assert!(normalize(bad).is_err(), "{bad}");
        }
        assert!(valid_domain(&format!("{}.com", "a".repeat(63))));
    }

    #[test]
    fn wildcards_normalize_and_reject_tld_or_inner_star() {
        assert_eq!(ok("*.Example.COM"), "*.example.com");
        assert!(normalize("*.com").is_err());
        assert!(normalize("a.*.example.com").is_err());
        assert!(normalize("*example.com").is_err());
    }

    #[test]
    fn error_names_the_input() {
        assert_eq!(
            normalize("bad..example").unwrap_err(),
            "無效的網域、*.萬用網域、IPv4 或 CIDR：bad..example"
        );
    }
}
