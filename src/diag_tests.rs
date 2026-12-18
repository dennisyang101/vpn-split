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
    assert_eq!(scutil_state("Connected\nfoo"), "yes");
    assert_eq!(scutil_state("Disconnected\n"), "no");
    assert_eq!(scutil_state("Not Connected\n"), "unknown");
}
#[test]
fn status_states() {
    let base="routing_kind=managed\nconnected=yes\niface=utun4\nmode=split\napplied_mode=split\ndaemon=running\n";
    assert!(render_status(base).starts_with("分流：已套用（VPN utun4，背景服務運作中）\n"));
    assert!(
        render_status(&base.replace("applied_mode=split", "applied_mode=none"))
            .contains("目前已套用 無")
    );
    assert!(render_status(&base.replace("managed", "external")).contains("路由由 VPN App 管理"));
    assert!(render_status(base).contains("目前路徑：取得失敗"));
    let out = render_status(&format!(
        "{base}domain=*.stg.example wildcard 2\ndomain=a.io vpn 1.1.1.1\n"
    ));
    assert!(out.contains("  * 萬用  *.stg.example  已學到 2 個 IP\n"));
    assert!(out.contains("  ✓ VPN   a.io           1.1.1.1\n"));
}

fn status_info(fields: &[(&str, &str)]) -> String {
    let mut values = vec![
        ("connected", "yes"),
        ("iface", "utun4"),
        ("routing_kind", "managed"),
        ("mode", "split"),
        ("applied_mode", "split"),
        ("daemon", "running"),
        ("lan_if", "en0"),
        ("lan_ip", "192.0.2.44"),
        ("current_ip", "203.0.113.7"),
        ("current_iface", "en0"),
        ("current_ms", "13"),
        ("vpn_ip", "198.51.100.99"),
    ];
    for &(key, value) in fields {
        values.iter_mut().find(|(k, _)| *k == key).unwrap().1 = value;
    }
    let mut text: String = values.iter().map(|(k, v)| format!("{k}={v}\n")).collect();
    text.push_str(
        "domain=dash.example.com vpn 192.0.2.80\ndomain=b.example.org direct 203.0.113.20\n",
    );
    text
}

#[test]
fn test_status_separates_exit_ips_from_site_server_ips() {
    assert_eq!(render_status(&status_info(&[])), "分流：已套用（VPN utun4，背景服務運作中）\n\n出口 IP（對方看到的你）\n  直連：203.0.113.7（en0，延遲 13 ms）\n  VPN：198.51.100.99（utun4）\n\n清單網站（網站 → 伺服器 IP）\n  ✓ VPN   dash.example.com  192.0.2.80\n  ✗ 直連  b.example.org     203.0.113.20\n\n區網 IP：192.0.2.44（en0）\n");
}

#[test]
fn test_status_spells_out_unapplied_state_and_failed_probe() {
    let out = render_status(&status_info(&[
        ("connected", "no"),
        ("iface", ""),
        ("applied_mode", "none"),
        ("daemon", "stopped"),
        ("current_ip", ""),
        ("current_iface", ""),
        ("current_ms", ""),
        ("vpn_ip", ""),
    ]));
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
    let out = render_status(&status_info(&[
        ("mode", "full"),
        ("applied_mode", "full"),
        ("current_iface", "utun4"),
        ("vpn_ip", "203.0.113.7"),
    ]));
    for text in [
        "全隧道：已套用",
        "  直連：未測得（測試流量走 VPN）\n",
        "  VPN：203.0.113.7（utun4，延遲 13 ms）\n",
    ] {
        assert!(out.contains(text));
    }
    assert!(render_status(&status_info(&[("vpn_ip", "")]))
        .contains("  VPN：未測得（清單加入 api.ipify.org 即可顯示）\n"));
}

#[test]
fn test_status_does_not_call_another_tunnel_direct() {
    for iface in ["utun99", "ipsec0", "unknown", ""] {
        let out = render_status(&status_info(&[("current_iface", iface)]));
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
    assert!(info(&sys, &p)
        .unwrap_or_else(|e| panic!("{}", e.0))
        .contains("vpn_ip=198.51.100.99\n"));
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
    assert!(info(&sys, &p)
        .unwrap_or_else(|e| panic!("{}", e.0))
        .contains("domain=*.stg.example wildcard 2\n"));
}
