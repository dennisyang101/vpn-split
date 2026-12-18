//! DNS message parsing.
use std::net::Ipv4Addr;

#[derive(Debug)]
pub struct WireError(pub &'static str);

fn bytes(msg: &[u8], off: usize, len: usize) -> Result<&[u8], WireError> {
    msg.get(off..off.checked_add(len).ok_or(WireError("offset overflow"))?)
        .ok_or(WireError("truncated message"))
}

fn word(msg: &[u8], off: usize) -> Result<u16, WireError> {
    let b = bytes(msg, off, 2)?;
    Ok(u16::from_be_bytes([b[0], b[1]]))
}

pub fn read_name(msg: &[u8], mut off: usize) -> Result<(String, usize), WireError> {
    let mut labels = Vec::new();
    let mut end = None;
    let mut hops = 0;
    loop {
        let length = *msg.get(off).ok_or(WireError("missing label"))?;
        if length & 0xc0 == 0xc0 {
            hops += 1;
            if hops > 16 {
                return Err(WireError("compression loop"));
            }
            let pointer = word(msg, off)?;
            end.get_or_insert(off + 2);
            off = usize::from(pointer & 0x3fff);
        } else if length == 0 {
            return Ok((labels.join(".").to_lowercase(), end.unwrap_or(off + 1)));
        } else {
            if length & 0xc0 != 0 {
                return Err(WireError("invalid label length"));
            }
            let label = bytes(msg, off + 1, usize::from(length))?;
            labels.push(
                label
                    .iter()
                    .map(|&b| {
                        if b.is_ascii() {
                            char::from(b)
                        } else {
                            '\u{fffd}'
                        }
                    })
                    .collect::<String>(),
            );
            off += 1 + usize::from(length);
        }
    }
}

pub fn question(msg: &[u8]) -> Result<(String, usize), WireError> {
    bytes(msg, 0, 12)?;
    if word(msg, 4)? != 1 {
        return Err(WireError("expected one question"));
    }
    let (name, off) = read_name(msg, 12)?;
    bytes(msg, off, 4)?;
    Ok((name, off + 4))
}

fn parse_records(msg: &[u8]) -> Result<Vec<Ipv4Addr>, WireError> {
    bytes(msg, 0, 12)?;
    if msg[3] & 15 != 0 {
        return Ok(Vec::new());
    }
    let mut off = 12;
    for _ in 0..word(msg, 4)? {
        off = read_name(msg, off)?.1;
        bytes(msg, off, 4)?;
        off += 4;
    }
    let mut ips = Vec::new();
    for _ in 0..word(msg, 6)? {
        off = read_name(msg, off)?.1;
        let header = bytes(msg, off, 10)?;
        let len = usize::from(word(header, 8)?);
        let data = bytes(msg, off + 10, len)?;
        if word(header, 0)? == 1 && word(header, 2)? == 1 && len == 4 {
            ips.push(Ipv4Addr::new(data[0], data[1], data[2], data[3]));
        }
        off += 10 + len;
    }
    Ok(ips)
}

pub fn a_records(msg: &[u8]) -> Vec<Ipv4Addr> {
    parse_records(msg).unwrap_or_default()
}

pub fn servfail(query: &[u8]) -> Option<Vec<u8>> {
    let (_, end) = question(query).ok()?;
    let flags = 0x8082 | (word(query, 2).ok()? & 0x0100);
    let mut reply = query[..2].to_vec();
    for value in [flags, 1, 0, 0, 0] {
        reply.extend_from_slice(&value.to_be_bytes());
    }
    reply.extend_from_slice(&query[12..end]);
    Some(reply)
}

pub fn matches(name: &str, suffixes: &[String]) -> bool {
    name.split('.').all(|label| {
        !label.is_empty()
            && label.len() <= 63
            && label
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
    }) && suffixes.iter().any(|suffix| {
        name.strip_suffix(suffix)
            .is_some_and(|prefix| prefix.ends_with('.'))
    })
}

pub fn routable(ip: Ipv4Addr) -> bool {
    !(ip.is_loopback()
        || ip.is_link_local()
        || ip.is_multicast()
        || ip.is_unspecified()
        || ip.octets()[0] >= 240)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn encode(name: &str) -> Vec<u8> {
        let mut out = Vec::new();
        for label in name.split('.') {
            out.push(label.len() as u8);
            out.extend_from_slice(label.as_bytes());
        }
        out.push(0);
        out
    }

    fn query() -> Vec<u8> {
        let mut q = vec![0x12, 0x34, 1, 0, 0, 1, 0, 0, 0, 0, 0, 0];
        q.extend(encode("Admin.SWS.stg.example"));
        q.extend([0, 1, 0, 1]);
        q
    }

    fn answer() -> Vec<u8> {
        let mut q = query();
        q[2] = 0x81;
        q[3] = 0x80;
        q[7] = 3;
        let target = encode("edge.cdn.example");
        let pointer = (q.len() + 12) as u16 | 0xc000;
        q.extend([0xc0, 12, 0, 5, 0, 1, 0, 0, 0, 60]);
        q.extend((target.len() as u16).to_be_bytes());
        q.extend(target);
        for last in [1, 2] {
            q.extend(pointer.to_be_bytes());
            q.extend([0, 1, 0, 1, 0, 0, 0, 60, 0, 4, 198, 51, 100, last]);
        }
        q
    }

    #[test]
    fn parses_question_and_compressed_answers() {
        let mut reply = answer();
        assert_eq!(question(&reply).unwrap().0, "admin.sws.stg.example");
        assert_eq!(
            a_records(&reply),
            vec![
                Ipv4Addr::new(198, 51, 100, 1),
                Ipv4Addr::new(198, 51, 100, 2)
            ]
        );
        reply[3] |= 3;
        assert!(a_records(&reply).is_empty());
    }

    #[test]
    fn matches_subdomains_only() {
        let suffixes = vec!["stg.example".into()];
        assert!(matches("a.b.stg.example", &suffixes));
        for name in [
            "a\nhost.stg.example 6.6.6.6\nb.stg.example",
            "a b.stg.example",
            "a\n.stg.example",
            "stg.example",
            "evilstg.example",
            "A.stg.example",
            ".stg.example",
        ] {
            assert!(!matches(name, &suffixes));
        }
    }

    #[test]
    fn servfail_keeps_id_and_question() {
        let mut q = query();
        for rd in [0, 1] {
            q[2] = rd;
            let reply = servfail(&q).unwrap();
            assert_eq!(&reply[..2], &q[..2]);
            assert_eq!(&reply[2..12], &[0x80 | rd, 0x82, 0, 1, 0, 0, 0, 0, 0, 0]);
            assert_eq!(&reply[12..], &q[12..]);
        }
        assert!(servfail(&[]).is_none());
    }

    #[test]
    fn compression_loop_is_rejected() {
        assert!(read_name(&[0xc0, 0], 0).is_err());
    }

    #[test]
    fn truncated_message_errors_instead_of_panicking() {
        let reply = answer();
        for end in 0..reply.len() {
            let cut = &reply[..end];
            assert!(a_records(cut).is_empty());
            let _ = question(cut);
            let _ = servfail(cut);
            for off in 0..=cut.len() {
                let _ = read_name(cut, off);
            }
        }
        assert!(read_name(&reply, usize::MAX).is_err());
    }

    #[test]
    fn routable_filters_special_addresses() {
        for ip in [
            "127.0.0.1",
            "169.254.1.1",
            "224.0.0.1",
            "0.0.0.0",
            "240.0.0.1",
            "255.255.255.255",
        ] {
            assert!(!routable(ip.parse().unwrap()));
        }
        for ip in ["198.51.100.1", "10.0.0.1", "100.64.0.1", "0.0.0.1"] {
            assert!(routable(ip.parse().unwrap()));
        }
    }
}
