use super::*;
#[test]
fn probe_parsing() {
    assert_eq!(
        parse_probe("ip=203.0.113.1\nVS_REMOTE 1.1.1.1 0.025\n"),
        Some(("203.0.113.1", "1.1.1.1", 0.025))
    );
    for text in [
        "",
        "ip=bad\nVS_REMOTE 1.1.1.1 0.1",
        "ip=1.1.1.1\nVS_REMOTE 1.1.1.1 NaN",
    ] {
        assert!(parse_probe(text).is_none());
    }
}
#[test]
fn exact_scutil_state() {
    assert_eq!(scutil_state("Connected\nfoo"), Connection::Connected);
    assert_eq!(scutil_state("Disconnected\n"), Connection::Disconnected);
    assert_eq!(scutil_state("Not Connected\n"), Connection::Unknown);
}
#[test]
fn status_states() {
    let mut info = status_info();
    assert!(render_status(&info).starts_with("分流：已套用（VPN utun4，背景服務運作中）\n"));
    info.applied_mode = "none".into();
    assert!(render_status(&info).contains("目前已套用 無"));
    info.applied_mode = "split".into();
    info.routing_kind = RoutingKind::External;
    assert!(render_status(&info).contains("路由由 VPN App 管理"));
    info.current = Probe::default();
    assert!(render_status(&info).contains("目前路徑：取得失敗"));
    info.domains = vec![
        Domain {
            name: "*.stg.example".into(),
            route: DomainRoute::Wildcard(2),
        },
        Domain {
            name: "a.io".into(),
            route: DomainRoute::Vpn("1.1.1.1".into()),
        },
    ];
    let out = render_status(&info);
    assert!(out.contains("  * 萬用  *.stg.example  已學到 2 個 IP\n"));
    assert!(out.contains("  ✓ VPN   a.io           1.1.1.1\n"));
}

fn status_info() -> Info {
    Info {
        routing_kind: RoutingKind::Managed,
        provider: Provider::Manual,
        connected: Connection::Connected,
        iface: "utun4".into(),
        mode: Mode::Split,
        applied_mode: "split".into(),
        daemon_running: true,
        lan_if: "en0".into(),
        lan_ip: "192.0.2.44".into(),
        current: Probe {
            public: "203.0.113.7".into(),
            via: "en0".into(),
            ms: "13".into(),
        },
        vpn_ip: "198.51.100.99".into(),
        domains: vec![
            Domain {
                name: "dash.example.com".into(),
                route: DomainRoute::Vpn("192.0.2.80".into()),
            },
            Domain {
                name: "b.example.org".into(),
                route: DomainRoute::Direct("203.0.113.20".into()),
            },
        ],
    }
}

#[test]
fn test_status_separates_exit_ips_from_site_server_ips() {
    assert_eq!(render_status(&status_info()), "分流：已套用（VPN utun4，背景服務運作中）\n\n出口 IP（對方看到的你）\n  直連：203.0.113.7（en0，延遲 13 ms）\n  VPN：198.51.100.99（utun4）\n\n清單網站（網站 → 伺服器 IP）\n  ✓ VPN   dash.example.com  192.0.2.80\n  ✗ 直連  b.example.org     203.0.113.20\n\n區網 IP：192.0.2.44（en0）\n");
}

#[test]
fn info_preserves_field_order_and_each_domain_route() {
    let mut info = status_info();
    info.domains.extend([
        Domain {
            name: "*.stg.example".into(),
            route: DomainRoute::Wildcard(0),
        },
        Domain {
            name: "unresolved.example".into(),
            route: DomainRoute::Unknown(String::new()),
        },
        Domain {
            name: "other.example".into(),
            route: DomainRoute::Unknown("192.0.2.55".into()),
        },
    ]);
    assert_eq!(
        render_info(&info),
        concat!(
            "routing_supported=yes\nrouting_kind=managed\nprovider=manual\nconnected=yes\n",
            "iface=utun4\nmode=split\napplied_mode=split\ndaemon=running\n",
            "lan_if=en0\nlan_ip=192.0.2.44\ncurrent_ip=203.0.113.7\n",
            "current_iface=en0\ncurrent_ms=13\nvpn_ip=198.51.100.99\n",
            "domain=dash.example.com vpn 192.0.2.80\ndomain=b.example.org direct 203.0.113.20\n",
            "domain=*.stg.example wildcard 0\ndomain=unresolved.example unknown -\n",
            "domain=other.example unknown 192.0.2.55\n",
        )
    );
    let status = render_status(&info);
    assert!(status.contains("已學到 0 個 IP"));
    assert!(status.contains("? 不明  unresolved.example"));
    assert!(status.contains("? 不明  other.example"));
}

#[test]
fn unknown_applied_mode_remains_visible_but_is_not_reported_as_applied() {
    let mut info = status_info();
    info.applied_mode = "pending".into();
    assert!(render_info(&info).contains("applied_mode=pending\n"));
    let status = render_status(&info);
    assert!(!status.contains("：已套用（"));
    assert!(status.contains("模式：想要 分流，目前已套用 無\n"));
}

#[test]
fn test_status_spells_out_unapplied_state_and_failed_probe() {
    let mut info = status_info();
    info.connected = Connection::Disconnected;
    info.iface.clear();
    info.applied_mode = "none".into();
    info.daemon_running = false;
    info.current = Probe::default();
    info.vpn_ip.clear();
    let out = render_status(&info);
    for line in [
        "VPN：未連線",
        "模式：想要 分流，目前已套用 無",
        "背景服務：未執行",
        "  目前路徑：取得失敗",
        "  VPN：未連線",
    ] {
        assert!(out.contains(&format!("{line}\n")));
    }
}

#[test]
fn test_status_labels_probe_through_tunnel_as_vpn() {
    let mut info = status_info();
    info.mode = Mode::Full;
    info.applied_mode = "full".into();
    info.current.via = "utun4".into();
    info.vpn_ip = "203.0.113.7".into();
    let out = render_status(&info);
    for text in [
        "全隧道：已套用",
        "  直連：未測得（測試流量走 VPN）\n",
        "  VPN：203.0.113.7（utun4，延遲 13 ms）\n",
    ] {
        assert!(out.contains(text));
    }
    info.vpn_ip.clear();
    assert!(render_status(&info).contains("  VPN：未測得（清單加入 api.ipify.org 即可顯示）\n"));
}

#[test]
fn test_status_does_not_call_another_tunnel_direct() {
    for iface in ["utun99", "ipsec0", "unknown", ""] {
        let mut info = status_info();
        info.current.via = iface.into();
        let out = render_status(&info);
        assert!(!out.contains("  直連：203.0.113.7"));
        assert!(out.contains("  目前路徑：203.0.113.7"));
    }
}

struct DiagSys {
    routes: crate::sys::fake::FakeSys,
    curl: Option<&'static str>,
    process: Option<&'static str>,
}
impl Sys for DiagSys {
    fn run(&self, prog: &str, args: &[&str]) -> std::io::Result<crate::sys::Out> {
        let reply = match prog {
            "curl" => Some(self.curl),
            "ps" => Some(self.process),
            _ => None,
        };
        if let Some(reply) = reply {
            return Ok(crate::sys::Out {
                ok: reply.is_some(),
                stdout: reply.unwrap_or_default().into(),
            });
        }
        self.routes.run(prog, args)
    }
}
fn diag_fixture() -> (tempfile::TempDir, Paths, DiagSys) {
    let dir = tempfile::tempdir().unwrap();
    let p = Paths::new(dir.path().join("conf"), dir.path().join("run"), false, None);
    std::fs::create_dir_all(&p.conf_dir).unwrap();
    std::fs::write(&p.hosts, "").unwrap();
    let sys = DiagSys {
        routes: crate::sys::fake::FakeSys::new(),
        curl: None,
        process: None,
    };
    (dir, p, sys)
}

#[test]
fn one_snapshot_preserves_info_and_status_after_configuration_changes() {
    let (_dir, p, sys) = diag_fixture();
    let snapshot = collect(&sys, &p).unwrap_or_else(|e| panic!("{}", e.0));
    std::fs::write(&p.mode_file, "full\n").unwrap();
    std::fs::write(&p.hosts, "192.0.2.9\n").unwrap();

    assert_eq!(
        render_info(&snapshot),
        concat!(
            "routing_supported=no\nrouting_kind=unverified\nprovider=manual\n",
            "connected=no\niface=\nmode=split\napplied_mode=none\ndaemon=stopped\n",
            "lan_if=\nlan_ip=\ncurrent_ip=\ncurrent_iface=\ncurrent_ms=\nvpn_ip=\n"
        )
    );
    assert_eq!(
        render_status(&snapshot),
        concat!(
            "VPN：未連線\n模式：想要 分流，目前已套用 無\n背景服務：未執行\n",
            "\n出口 IP（對方看到的你）\n  目前路徑：取得失敗\n  VPN：未連線\n",
            "\n清單網站（網站 → 伺服器 IP）\n\n區網 IP：（）\n"
        )
    );
}

#[test]
fn test_vpn_probe_handles_large_list_without_sigpipe() {
    let (_dir, p, mut sys) = diag_fixture();
    std::fs::write(
        &p.hosts,
        format!("api.ipify.org\n{}", "example.org\n".repeat(12000)),
    )
    .unwrap();
    sys.routes
        .set_table("0/1 10.8.0.1 UGSc utun7\n128.0/1 10.8.0.1 UGSc utun7\n");
    sys.routes.set_ifconfig("utun7: flags=8051<UP,POINTOPOINT,RUNNING>\n inet 10.8.0.2 --> 10.8.0.1 netmask 0xffffffff\n");
    sys.curl = Some("198.51.100.99\nVS_REMOTE 192.0.2.80\n");
    let info = collect(&sys, &p).unwrap_or_else(|e| panic!("{}", e.0));
    assert!(render_info(&info).contains("vpn_ip=198.51.100.99\n"));
}

#[test]
fn test_root_daemon_identity_is_readable_without_signaling() {
    let (_dir, p, mut sys) = diag_fixture();
    std::fs::create_dir_all(p.run_dir.join("lock")).unwrap();
    std::fs::write(p.run_dir.join("lock/pid"), "12345\n").unwrap();
    sys.process = Some("0 /bin/bash /Library/PrivilegedHelperTools/local.vpn-split daemon\n");
    assert_eq!(daemon(&sys, &p), "running");
    for process in [
        "501 /bin/bash /Library/PrivilegedHelperTools/local.vpn-split daemon\n",
        "0 /sbin/launchd\n",
    ] {
        sys.process = Some(process);
        assert_eq!(daemon(&sys, &p), "stopped");
    }
}

#[test]
fn probe_reports_actual_public_remote_ip_interface_and_milliseconds() {
    let (_dir, _p, mut sys) = diag_fixture();
    sys.curl = Some("ip=203.0.113.7\nVS_REMOTE 198.51.100.8 0.025\n");
    sys.routes.set_table("198.51.100.8 10.8.0.1 UGSc utun7\n");
    assert_eq!(
        parse_probe(sys.curl.unwrap()),
        Some(("203.0.113.7", "198.51.100.8", 0.025))
    );
    let result = probe(&sys);
    assert_eq!(
        (
            result.public.as_str(),
            result.via.as_str(),
            result.ms.as_str()
        ),
        ("203.0.113.7", "utun7", "25")
    );
}

#[test]
fn health_check_reports_reachable_http_error_response() {
    let (_dir, _p, mut sys) = diag_fixture();
    sys.curl = Some("198.51.100.9 503 0.125");
    assert!(check(&sys, "example.org").is_ok());
    sys.curl = None;
    assert!(check(&sys, "example.org").is_err());
    assert!(check(&sys, "*.stg.example").is_err());
}

#[test]
fn learned_ip_count_per_wildcard() {
    let (_dir, p, sys) = diag_fixture();
    std::fs::create_dir_all(&p.run_dir).unwrap();
    std::fs::write(&p.hosts, "*.stg.example\n").unwrap();
    std::fs::write(&p.learned, "a.stg.example 198.51.100.1\nb.x.stg.example 198.51.100.2\nstg.example 198.51.100.3\nother.example 198.51.100.4\nevilstg.example 198.51.100.5\nc.stg.example bogus\n").unwrap();
    let info = collect(&sys, &p).unwrap_or_else(|e| panic!("{}", e.0));
    assert!(render_info(&info).contains("domain=*.stg.example wildcard 2\n"));
}
