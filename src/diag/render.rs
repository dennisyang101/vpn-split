use super::{Connection, DomainRoute, Info, RoutingKind};
use std::fmt::Write;

pub fn render_info(info: &Info) -> String {
    let mut out = format!(
        concat!(
            "routing_supported={}\nrouting_kind={}\nprovider={}\nconnected={}\n",
            "iface={}\nmode={}\napplied_mode={}\ndaemon={}\nlan_if={}\nlan_ip={}\n",
            "current_ip={}\ncurrent_iface={}\ncurrent_ms={}\nvpn_ip={}\n"
        ),
        if info.routing_kind == RoutingKind::Managed {
            "yes"
        } else {
            "no"
        },
        info.routing_kind.as_str(),
        info.provider.kind(),
        info.connected.as_str(),
        info.iface,
        info.mode.as_str(),
        if info.applied_mode.is_empty() {
            "none"
        } else {
            &info.applied_mode
        },
        if info.daemon_running {
            "running"
        } else {
            "stopped"
        },
        info.lan_if,
        info.lan_ip,
        info.current.public,
        info.current.via,
        info.current.ms,
        info.vpn_ip,
    );
    for domain in &info.domains {
        let (path, value) = match &domain.route {
            DomainRoute::Vpn(ip) => ("vpn", ip.clone()),
            DomainRoute::Direct(ip) => ("direct", ip.clone()),
            DomainRoute::Unknown(ip) => (
                "unknown",
                if ip.is_empty() {
                    "-".into()
                } else {
                    ip.clone()
                },
            ),
            DomainRoute::Wildcard(count) => ("wildcard", count.to_string()),
        };
        writeln!(out, "domain={} {path} {value}", domain.name).unwrap();
    }
    out
}

fn mode(s: &str) -> &str {
    match s {
        "split" => "分流",
        "full" => "全隧道",
        _ => "無",
    }
}
pub fn render_status(info: &Info) -> String {
    let (iface, current, via, ms, vpn) = (
        info.iface.as_str(),
        info.current.public.as_str(),
        info.current.via.as_str(),
        info.current.ms.as_str(),
        info.vpn_ip.as_str(),
    );
    let mut out = String::new();
    if info.routing_kind == RoutingKind::Managed
        && info.connected == Connection::Connected
        && info.mode.as_str() == info.applied_mode
        && info.daemon_running
    {
        writeln!(
            out,
            "{}：已套用（VPN {iface}，背景服務運作中）",
            mode(info.mode.as_str())
        )
        .unwrap();
    } else {
        match info.connected {
            Connection::Connected => writeln!(out, "VPN：已連線（{iface}）"),
            Connection::Disconnected => writeln!(out, "VPN：未連線"),
            _ => writeln!(out, "VPN：狀態不明"),
        }
        .unwrap();
        writeln!(
            out,
            "模式：想要 {}，目前已套用 {}\n背景服務：{}",
            mode(info.mode.as_str()),
            mode(&info.applied_mode),
            if info.daemon_running {
                "運作中"
            } else {
                "未執行"
            }
        )
        .unwrap();
    }
    if info.routing_kind == RoutingKind::External {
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
    let width = info
        .domains
        .iter()
        .map(|domain| domain.name.chars().count())
        .max()
        .unwrap_or(0);
    for domain in &info.domains {
        let name = &domain.name;
        let (mark, ip) = match &domain.route {
            DomainRoute::Vpn(ip) => ("✓ VPN  ", ip.clone()),
            DomainRoute::Direct(ip) => ("✗ 直連 ", ip.clone()),
            DomainRoute::Wildcard(count) => ("* 萬用 ", format!("已學到 {count} 個 IP")),
            DomainRoute::Unknown(ip) => (
                "? 不明 ",
                if ip.is_empty() {
                    "-".into()
                } else {
                    ip.clone()
                },
            ),
        };
        writeln!(
            out,
            "  {mark} {name}{}  {ip}",
            " ".repeat(width - name.chars().count())
        )
        .unwrap();
    }
    writeln!(out, "\n區網 IP：{}（{}）", info.lan_ip, info.lan_if).unwrap();
    out
}
