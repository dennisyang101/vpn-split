use std::fmt::Write;
fn mode(s: &str) -> &str {
    match s {
        "split" => "分流",
        "full" => "全隧道",
        _ => "無",
    }
}
pub fn render_status(info: &str) -> String {
    let get = |key: &str| {
        info.lines()
            .find_map(|l| l.split_once('=').filter(|(k, _)| *k == key).map(|(_, v)| v))
            .unwrap_or("")
    };
    let (iface, current, via, ms, vpn) = (
        get("iface"),
        get("current_ip"),
        get("current_iface"),
        get("current_ms"),
        get("vpn_ip"),
    );
    let mut out = String::new();
    if get("routing_kind") == "managed"
        && get("connected") == "yes"
        && get("mode") == get("applied_mode")
        && get("daemon") == "running"
    {
        writeln!(
            out,
            "{}：已套用（VPN {iface}，背景服務運作中）",
            mode(get("mode"))
        )
        .unwrap();
    } else {
        match get("connected") {
            "yes" => writeln!(out, "VPN：已連線（{iface}）"),
            "no" => writeln!(out, "VPN：未連線"),
            _ => writeln!(out, "VPN：狀態不明"),
        }
        .unwrap();
        writeln!(
            out,
            "模式：想要 {}，目前已套用 {}\n背景服務：{}",
            mode(get("mode")),
            mode(get("applied_mode")),
            if get("daemon") == "running" {
                "運作中"
            } else {
                "未執行"
            }
        )
        .unwrap();
    }
    if get("routing_kind") == "external" {
        writeln!(out, "路由由 VPN App 管理；vpn-split 僅提供狀態與診斷").unwrap();
    }
    out.push_str("\n出口 IP（對方看到的你）\n");
    if current.is_empty() {
        out.push_str("  目前路徑：取得失敗\n");
    } else if !iface.is_empty() && via == iface {
        out.push_str("  直連：未測得（測試流量走 VPN）\n");
    } else if super::speedtest::direct_iface(via) {
        writeln!(out, "  直連：{current}（{via}，延遲 {ms} ms）").unwrap();
    } else {
        writeln!(
            out,
            "  目前路徑：{current}（{}，延遲 {ms} ms，未確認直連）",
            if via.is_empty() { "未知" } else { via }
        )
        .unwrap();
    }
    if iface.is_empty() {
        out.push_str("  VPN：未連線\n");
    } else if vpn.is_empty() {
        out.push_str("  VPN：未測得（清單加入 api.ipify.org 即可顯示）\n");
    } else if via == iface {
        writeln!(out, "  VPN：{vpn}（{iface}，延遲 {ms} ms）").unwrap();
    } else {
        writeln!(out, "  VPN：{vpn}（{iface}）").unwrap();
    }
    out.push_str("\n清單網站（網站 → 伺服器 IP）\n");
    let rows: Vec<Vec<_>> = info
        .lines()
        .filter_map(|l| l.strip_prefix("domain="))
        .map(|s| s.split_whitespace().collect())
        .collect();
    let width = rows
        .iter()
        .filter_map(|r| r.first())
        .map(|s| s.chars().count())
        .max()
        .unwrap_or(0);
    for r in rows {
        let name = r.first().copied().unwrap_or("");
        let path = r.get(1).copied().unwrap_or("");
        let ip = r.get(2).copied().unwrap_or("");
        let (mark, ip) = match path {
            "vpn" => ("✓ VPN  ", ip.to_string()),
            "direct" => ("✗ 直連 ", ip.to_string()),
            "wildcard" => ("* 萬用 ", format!("已學到 {ip} 個 IP")),
            _ => ("? 不明 ", ip.to_string()),
        };
        writeln!(
            out,
            "  {mark} {name}{}  {ip}",
            " ".repeat(width - name.chars().count())
        )
        .unwrap();
    }
    writeln!(out, "\n區網 IP：{}（{}）", get("lan_ip"), get("lan_if")).unwrap();
    out
}
