use super::*;
pub(super) fn direct_iface(s: &str) -> bool {
    ["en", "bridge", "bond", "vlan"].iter().any(|p| {
        s.strip_prefix(p)
            .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
    })
}
fn select(sys: &dyn Sys, p: &Paths, kind: &str) -> Result<String, Failure> {
    if kind == "vpn" {
        return diagnostic_tunnel(sys, p)
            .map(|(_, i)| i)
            .ok_or_else(|| "VPN 測速需要有效的連線中 utun 隧道".into());
    }
    let hops = routes::exact_route(sys, "0.0.0.0/0").map_err(|_| Failure(String::new(), 1))?;
    if hops.len() != 1 {
        return Err(format!(
            "無法確認唯一的直連預設路由 [{}]",
            hops.iter()
                .map(|h| format!("{} {}", h.gw, h.iface))
                .collect::<Vec<_>>()
                .join("\n")
        )
        .into());
    }
    let iface = &hops[0].iface;
    if !direct_iface(iface) {
        return Err("直連介面不受支援或預設路由不明".into());
    }
    Ok(iface.clone())
}
pub fn speedtest(sys: &dyn Sys, p: &Paths, args: &[String]) -> CmdResult {
    let kind = match args {
        [] => "direct",
        [k] if k == "direct" || k == "vpn" => k,
        _ => return Err(Failure("speedtest [direct|vpn]".into(), 2)),
    };
    let iface = select(sys, p, kind)?;
    if kind == "vpn" {
        let ips = txn::resolve(sys, SPEED);
        if ips.is_empty() {
            return Err(format!("無法解析 {SPEED}").into());
        }
        for ip in ips {
            if routes::scoped_route_iface(sys, &iface, &ip).as_deref() != Some(&iface) {
                return Err(format!(
                    "VPN 隧道沒有通往 {SPEED} 的路由；分流模式請先執行 vpn-split add {SPEED}"
                )
                .into());
            }
        }
    }
    let out = sys
        .run_env(
            "curl",
            &[
                "-q",
                "-4",
                "--noproxy",
                "*",
                "--interface",
                &format!("if!{iface}"),
                "--connect-timeout",
                "5",
                "--max-time",
                "20",
                "-fsS",
                "-o",
                "/dev/null",
                "-w",
                "%{size_download} %{time_total} %{remote_ip} %{http_code} %{local_ip}",
                &format!("https://{SPEED}/__down?bytes=10000000"),
            ],
            &[
                "http_proxy",
                "https_proxy",
                "all_proxy",
                "HTTP_PROXY",
                "HTTPS_PROXY",
                "ALL_PROXY",
            ],
        )
        .ok()
        .filter(|o| o.ok)
        .ok_or("測速失敗，無可用結果")?;
    let f: Vec<_> = out.stdout.split_whitespace().collect();
    if f.len() < 5
        || f[0] != "10000000"
        || f[3] != "200"
        || !entry::valid_ip(f[2])
        || !entry::valid_ip(f[4])
        || !decimal(f[1]).is_some_and(|s| s > 0.0)
    {
        return Err("測速回應資料無效或下載未完成".into());
    }
    let details = sys.output("ifconfig", &[&iface]).unwrap_or_default();
    if !details.lines().any(|l| {
        let r: Vec<_> = l.split_whitespace().collect();
        r.first() == Some(&"inet") && r.get(1) == Some(&f[4])
    }) {
        return Err("測速來源 IP 與指定介面不符".into());
    }
    if routes::scoped_route_iface(sys, &iface, f[2]).as_deref() != Some(&iface) {
        return Err("無法確認下載連線使用指定介面".into());
    }
    if select(sys, p, kind)? != iface {
        return Err("測速期間網路介面狀態已變更".into());
    }
    let seconds = decimal(f[1]).unwrap();
    println!(
        "{} 測速：介面 {iface}，下載 10000000 bytes，耗時 {seconds:.3} s，平均 {:.1} Mbps",
        if kind == "vpn" { "VPN" } else { "直連" },
        80.0 / seconds
    );
    Ok(())
}
