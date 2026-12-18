use super::*;
use crate::sys::fake::FakeSys;

const HEADER: &str = "Routing tables\nInternet:\nDestination Gateway Flags Netif Expire\n";
const UTUN7: &str = "utun7: flags=8051<UP,POINTOPOINT,RUNNING>\n    inet 10.8.0.2 --> 10.8.0.1 netmask 0xffffffff\n";

fn hop(gw: &str, iface: &str) -> Hop {
    Hop {
        gw: gw.into(),
        iface: iface.into(),
    }
}

#[test]
fn parse_expands_compressed_destinations() {
    let table = parse_table(&format!(
        "{HEADER}default 192.0.2.1 UGScg en0\n0/1 10.8.0.1 UGSc utun7\n128.0/1 10.8.0.1 UGSc utun7\n10.8/16 10.8.0.1 UGSc utun7\n10.9.1 10.8.0.1 UGSc utun7\n192.0.2.9 10.8.0.1 UGHS utun7\n"
    ));
    let dests: Vec<_> = table.iter().map(|r| r.dest.as_str()).collect();
    assert_eq!(
        dests,
        [
            "0.0.0.0/0",
            "0.0.0.0/1",
            "128.0.0.0/1",
            "10.8.0.0/16",
            "10.9.1.0/24",
            "192.0.2.9/32"
        ]
    );
    assert_eq!(table[0].hop, hop("192.0.2.1", "en0"));
}

#[test]
fn interface_scoped_defaults_do_not_count_as_default_route() {
    let table = parse_table(&format!(
        "{HEADER}default 192.0.2.1 UGScg en0\ndefault link#21 UCSIg bridge100 !\n0/1 10.8.0.1 UGSc utun7\n"
    ));
    assert_eq!(exact(&table, "0.0.0.0/0"), vec![hop("192.0.2.1", "en0")]);
}

#[test]
fn parse_skips_ipv6_link_and_malformed_rows() {
    let table = parse_table(&format!(
        "{HEADER}fe80::1 link#1 UHLI lo0\n1.2.3.4.5 x U en0\n127 127.0.0.1 UCS lo0\n"
    ));
    assert_eq!(table.len(), 1);
    assert_eq!(table[0].dest, "127.0.0.0/8");
}

fn vpn_sys(second_half: &str) -> FakeSys {
    let sys = FakeSys::new();
    sys.set_table(&format!("{HEADER}0/1 10.8.0.1 UGSc utun7\n{second_half}"));
    sys.set_ifconfig(UTUN7);
    sys
}

#[test]
fn tunnel_requires_matching_halves() {
    let ok = vpn_sys("128.0/1 10.8.0.1 UGSc utun7\n");
    assert_eq!(tunnel(&ok, None), Ok(hop("10.8.0.1", "utun7")));
    let bad = vpn_sys("128.0/1 10.9.0.1 UGSc utun8\n");
    assert_eq!(tunnel(&bad, None), Err(TunnelError::Ambiguous));
    let half = vpn_sys("");
    assert_eq!(tunnel(&half, None), Err(TunnelError::Ambiguous));
}

#[test]
fn tunnel_falls_back_to_journal_when_halves_were_removed() {
    let sys = FakeSys::new();
    sys.set_table(&format!("{HEADER}default 192.0.2.1 UGScg en0\n"));
    sys.set_ifconfig(UTUN7);
    assert_eq!(tunnel(&sys, None), Err(TunnelError::Absent));
    assert_eq!(
        tunnel(&sys, Some(hop("10.8.0.1", "utun7"))),
        Ok(hop("10.8.0.1", "utun7"))
    );
}

#[test]
fn tunnel_rejects_down_or_mismatched_peer() {
    let sys = vpn_sys("128.0/1 10.8.0.1 UGSc utun7\n");
    sys.set_ifconfig("utun7: flags=8050<POINTOPOINT,RUNNING>\n    inet 10.8.0.2 --> 10.8.0.1 netmask 0xffffffff\n");
    assert_eq!(tunnel(&sys, None), Err(TunnelError::Absent));
    sys.set_ifconfig("utun9: flags=8051<UP,POINTOPOINT,RUNNING>\n    inet 10.8.0.2 --> 10.8.0.1 netmask 0xffffffff\n");
    assert_eq!(tunnel(&sys, None), Err(TunnelError::Absent));
}

#[test]
fn netstat_failure_is_reported_not_treated_as_empty() {
    let sys = FakeSys::new();
    sys.fail_netstat(true);
    assert!(route_table(&sys).is_err());
    assert_eq!(exact_route(&sys, "10.0.0.0/8"), Err(RouteQueryError));
}

#[test]
fn route_iface_reads_interface_line() {
    let sys = vpn_sys("128.0/1 10.8.0.1 UGSc utun7\n");
    assert_eq!(route_iface(&sys, "1.1.1.1").as_deref(), Some("utun7"));
}
