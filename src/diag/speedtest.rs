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
const BYTES: usize = 10_000_000;
const MAX_REQUESTS: usize = 25;
const TARGET_SECONDS: f64 = 5.0;
const MIN_SECONDS: f64 = 1.0;
const DEADLINE_SECONDS: f64 = 45.0;

#[cfg(test)]
#[path = "speedtest_tests.rs"]
mod tests;

#[derive(Debug)]
struct Sample {
    total: f64,
    first_byte: f64,
    dns: f64,
    connect: f64,
    tls: f64,
    remote: String,
    local: String,
    connects: u32,
}

impl Sample {
    fn parse(line: &str) -> Option<Self> {
        let f: Vec<_> = line.split_whitespace().collect();
        if f.len() != 10
            || f[0] != "10000000"
            || f[3] != "200"
            || !entry::valid_ip(f[2])
            || !entry::valid_ip(f[4])
        {
            return None;
        }
        let sample = Self {
            total: decimal(f[1])?,
            first_byte: decimal(f[5])?,
            dns: decimal(f[6])?,
            connect: decimal(f[7])?,
            tls: decimal(f[8])?,
            remote: f[2].into(),
            local: f[4].into(),
            connects: f[9].parse().ok()?,
        };
        let times = [
            sample.dns,
            sample.connect,
            sample.tls,
            sample.first_byte,
            sample.total,
        ];
        (times.iter().all(|n| n.is_finite())
            && times[1..].windows(2).all(|w| w[0] <= w[1])
            && sample.dns <= sample.first_byte
            && (sample.connect == 0.0 && sample.connects == 0 || sample.dns <= sample.connect)
            && sample.total > sample.first_byte)
            .then_some(sample)
    }
}

#[derive(Default)]
struct Measurement {
    samples: Vec<(Sample, bool)>,
    effective: usize,
    seconds: f64,
}

impl Measurement {
    fn add(&mut self, sample: Sample, first: bool) {
        let warmup = first || sample.connects != 0;
        if !warmup {
            self.effective += 1;
            self.seconds += sample.total - sample.first_byte;
        }
        self.samples.push((sample, warmup));
    }
    fn valid(&self) -> bool {
        self.effective >= 3 && self.seconds >= MIN_SECONDS
    }
    fn complete(&self) -> bool {
        self.effective >= 3 && self.seconds >= TARGET_SECONDS
    }
    fn mbps(&self) -> f64 {
        (self.effective * BYTES) as f64 * 8.0 / self.seconds / 1_000_000.0
    }
}

#[derive(PartialEq, Eq)]
struct PathState {
    addresses: Vec<String>,
    ipv4_config: Vec<String>,
    routes: Vec<routes::Route>,
    scoped: String,
}

fn path_state(
    sys: &dyn Sys,
    p: &Paths,
    kind: &str,
    iface: &str,
    remote: &str,
) -> Result<PathState, Failure> {
    if select(sys, p, kind)? != iface {
        return Err("測速期間網路介面狀態已變更".into());
    }
    let details = sys
        .output("ifconfig", &[iface])
        .ok_or("無法確認測速來源介面")?;
    if !details.starts_with(&format!("{iface}:"))
        || !details.contains("<UP,") && !details.contains("<UP>")
    {
        return Err("測速介面未就緒".into());
    }
    let addresses: Vec<String> = details
        .lines()
        .filter_map(|line| {
            let f: Vec<_> = line.split_whitespace().collect();
            (f.first() == Some(&"inet"))
                .then(|| f.get(1).copied())
                .flatten()
                .filter(|s| entry::valid_ip(s))
                .map(str::to_owned)
        })
        .collect();
    if addresses.is_empty() {
        return Err("測速介面沒有有效 IPv4 來源".into());
    }
    let ipv4_config = details
        .lines()
        .filter(|line| line.split_whitespace().next() == Some("inet"))
        .map(|line| line.split_whitespace().collect::<Vec<_>>().join(" "))
        .collect();
    let table = routes::route_table(sys).map_err(|_| "無法確認測速路由")?;
    let selected = table
        .into_iter()
        .filter(|r| r.dest == "0.0.0.0/0" || routes::HALVES.contains(&r.dest.as_str()))
        .collect();
    let scoped = sys
        .output("route", &["-n", "get", "-ifscope", iface, remote])
        .ok_or("無法確認下載連線使用指定介面")?;
    if !scoped
        .lines()
        .any(|l| l.trim() == format!("interface: {iface}"))
    {
        return Err("無法確認下載連線使用指定介面".into());
    }
    // Retain stable route identity, not volatile cache flags or expiry counters.
    let scoped = scoped
        .lines()
        .filter(|l| {
            ["gateway:", "interface:", "destination:", "mask:"]
                .iter()
                .any(|k| l.trim().starts_with(k))
        })
        .map(str::trim)
        .collect::<Vec<_>>()
        .join("\n");
    Ok(PathState {
        addresses,
        ipv4_config,
        routes: selected,
        scoped,
    })
}

pub fn speedtest(sys: &dyn Sys, p: &Paths, args: &[String]) -> CmdResult {
    let kind = match args {
        [] => "direct",
        [k] if k == "direct" || k == "vpn" => k,
        _ => return Err(Failure("speedtest [direct|vpn]".into(), 2)),
    };
    let start = std::time::Instant::now();
    let deadline = start + std::time::Duration::from_secs_f64(DEADLINE_SECONDS);
    let bounded = crate::sys::DeadlineSys {
        inner: sys,
        deadline,
    };
    let sys: &dyn Sys = &bounded;
    let version = sys.output("curl", &["-q", "--version"]).unwrap_or_default();
    let mut fields = version.split_whitespace();
    let supported = fields.next() == Some("curl")
        && fields.next().is_some_and(|v| {
            let numbers = v
                .split('.')
                .map(str::parse::<u32>)
                .collect::<Result<Vec<_>, _>>();
            numbers.is_ok_and(|n| n.len() == 3 && (n[0], n[1], n[2]) >= (8, 4, 0))
        });
    if !supported {
        return Err(
            "測速需要 curl 8.4.0 以上以強制限制未知長度下載量；請升級 curl 並確認 PATH".into(),
        );
    }
    let iface = select(sys, p, kind)?;
    let ips = txn::resolve(sys, SPEED);
    let remote = ips.first().ok_or_else(|| format!("無法解析 {SPEED}"))?;
    if kind == "vpn" {
        for ip in &ips {
            if routes::scoped_route_iface(sys, &iface, ip).as_deref() != Some(&iface) {
                return Err(format!(
                    "VPN 隧道沒有通往 {SPEED} 的路由；分流模式請先執行 vpn-split add {SPEED}"
                )
                .into());
            }
        }
    }
    let initial = path_state(sys, p, kind, &iface, remote)?;
    let mut result = Measurement::default();
    while !result.complete() {
        let count = 4.min(MAX_REQUESTS - result.samples.len());
        if count < 2 {
            break;
        }
        if path_state(sys, p, kind, &iface, remote)? != initial {
            return Err("測速期間來源或路由已變更".into());
        }
        let remaining = DEADLINE_SECONDS - start.elapsed().as_secs_f64();
        if remaining <= 0.0 {
            return Err("測速逾時，無可用結果".into());
        }
        // Every request has its own curl deadline. Their sum cannot exceed the remaining budget.
        let timeout = format!("{:.6}", (remaining / count as f64).floor());
        if timeout == "0.000000" {
            return Err("測速剩餘時間不足".into());
        }
        let binding = format!("if!{iface}");
        let resolve = format!("{SPEED}:443:{remote}");
        let url = format!("https://{SPEED}/__down?bytes={BYTES}");
        let mut args = vec!["-q", "-4", "--noproxy", "*", "--interface", &binding,
            "--resolve", &resolve, "--connect-timeout", "5", "--max-time", &timeout,
            "--max-filesize", "10000000", "--fail-early", "-fsS", "-w",
            "%{size_download} %{time_total} %{remote_ip} %{http_code} %{local_ip} %{time_starttransfer} %{time_namelookup} %{time_connect} %{time_appconnect} %{num_connects}\n"];
        for _ in 0..count {
            args.extend(["-o", "/dev/null", &url]);
        }
        let out = sys
            .run_env(
                "curl",
                &args,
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
            .ok_or("測速失敗（HTTP 錯誤、下載未完成或逾時），無可用結果")?;
        if !out.ok {
            let status = out
                .stdout
                .lines()
                .filter_map(|line| line.split_whitespace().nth(3)?.parse::<u16>().ok())
                .find(|code| (400..=599).contains(code));
            return Err(match status {
                Some(code) => format!("測速站回覆 HTTP {code}，無可用結果").into(),
                None => "測速失敗（下載未完成或逾時），無可用結果".into(),
            });
        }
        if start.elapsed().as_secs_f64() >= DEADLINE_SECONDS {
            return Err("測速逾時，無可用結果".into());
        }
        let samples: Vec<_> = out.stdout.lines().collect();
        if samples.len() != count {
            return Err("測速回應筆數不符或下載未完成".into());
        }
        for (i, line) in samples.iter().enumerate() {
            let sample = Sample::parse(line).ok_or("測速回應資料無效或下載未完成")?;
            if sample.remote != *remote
                || !initial.addresses.contains(&sample.local)
                || result
                    .samples
                    .first()
                    .is_some_and(|(s, _)| s.local != sample.local)
            {
                return Err("測速來源 IP 或測試站 IP 與指定路徑不符".into());
            }
            result.add(sample, i == 0);
        }
        if path_state(sys, p, kind, &iface, remote)? != initial {
            return Err("測速期間來源或路由已變更".into());
        }
    }
    if std::time::Instant::now() >= deadline {
        return Err("測速逾時，無可用結果".into());
    }
    if !result.valid() {
        return Err("有效取樣不足（至少 3 筆且傳輸時間 1 秒），無可用結果".into());
    }
    let sustained = result.complete();
    let label = if sustained {
        "持續下載估計"
    } else {
        "短下載平均（流量上限）"
    };
    println!(
        "{} 測速：介面 {iface}，{label}，平均 {:.1} Mbps",
        if kind == "vpn" { "VPN" } else { "直連" },
        result.mbps()
    );
    println!("measurement={}\nsource={SPEED}\neffective_bytes={}\ntransfer_seconds={:.6}\nsamples={}\nwarmup_bytes={}\ndownloaded_bytes={}\nwall_seconds={:.6}\nmbps={:.1}",
        if sustained { "sustained" } else { "short" }, result.effective * BYTES, result.seconds,
        result.effective, (result.samples.len() - result.effective) * BYTES,
        result.samples.len() * BYTES, start.elapsed().as_secs_f64(), result.mbps());
    for (i, (s, warmup)) in result.samples.iter().enumerate() {
        println!("sample={} warmup={warmup} bytes={BYTES} total={:.6} first_byte={:.6} dns={:.6} connect={:.6} tls={:.6} remote={} local={} new_connections={}",
            i + 1, s.total, s.first_byte, s.dns, s.connect, s.tls, s.remote, s.local, s.connects);
    }
    Ok(())
}
