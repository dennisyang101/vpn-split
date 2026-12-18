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
