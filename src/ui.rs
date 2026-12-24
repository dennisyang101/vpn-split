//! SwiftBar adapter. Existing CLI commands remain the source of truth; only this
//! boundary owns cached presentation, duplicate suppression and bounded execution.
use crate::{config::Paths, error::CmdResult};
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Command, Stdio};
use std::thread::sleep;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
pub(crate) mod network;

pub(crate) fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}
pub(crate) fn private_file(path: &Path) -> std::io::Result<File> {
    OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)
}
pub(crate) fn save(dir: &Path, name: &str, text: &str) -> std::io::Result<()> {
    let tmp = dir.join(format!("{name}.{}", std::process::id()));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&tmp)?;
    let result = file
        .write_all(text.as_bytes())
        .and_then(|_| fs::rename(&tmp, dir.join(name)));
    if result.is_err() {
        let _ = fs::remove_file(tmp);
    }
    result
}
pub(crate) fn lock(file: &File) -> bool {
    // SAFETY: flock only uses the valid descriptor for the lifetime of this File.
    unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) == 0 }
}
pub(crate) fn text(s: &str) -> String {
    s.chars()
        .filter(|c| !c.is_control())
        .map(|c| if c == '|' { '｜' } else { c })
        .take(240)
        .collect()
}
fn refresh_url(plugin_path: Option<&str>) -> String {
    let name = plugin_path
        .and_then(|p| Path::new(p).file_name())
        .and_then(|n| n.to_str())
        .and_then(|n| n.split('.').next())
        .unwrap_or("vpn-split");
    let encoded: String = name
        .bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() || b"-._~".contains(&b) {
                (b as char).to_string()
            } else {
                format!("%{b:02X}")
            }
        })
        .collect();
    format!("swiftbar://refreshplugin?name={encoded}")
}
pub(crate) fn refresh() {
    if std::env::var("SWIFTBAR").as_deref() == Ok("1") {
        let _ = Command::new("/usr/bin/open")
            .arg("-g")
            .arg(refresh_url(
                std::env::var("SWIFTBAR_PLUGIN_PATH").ok().as_deref(),
            ))
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
}
fn field<'a>(data: &'a str, key: &str) -> &'a str {
    data.lines()
        .filter_map(|l| l.split_once('='))
        .find(|(k, _)| *k == key)
        .map(|(_, v)| v)
        .unwrap_or("")
}
fn connection(data: &str) -> String {
    let vpn = match field(data, "connected") {
        "yes" => "VPN 已連線",
        "no" => "VPN 未連線，請至 VPN App 連線",
        _ => "無法確認 VPN 狀態，請檢查 VPN App",
    };
    let routing = if field(data, "routing_kind") == "external" {
        "路由由 VPN App 管理"
    } else if field(data, "connected") == "yes" && field(data, "daemon") == "running" {
        match (field(data, "mode"), field(data, "applied_mode")) {
            ("split", "split") => "分流已生效：僅清單目標走 VPN",
            ("full", "full") => "全部走 VPN 的設定已生效",
            _ => "模式尚未套用，請稍後重新整理；若持續未套用，請檢查分流服務",
        }
    } else {
        "分流尚未啟用；如需分流，請確認 VPN 與分流服務均已啟動"
    };
    format!("{vpn}\n{routing}")
}
fn failure(action: &str, raw: &str) -> String {
    let reason = if action == "doctor" {
        "無法確認分流設定與路由。請先確認 VPN 已連線、分流服務已啟用；外部 VPN App 管理的路由可能不支援分流。"
    } else if raw.contains("speed.cloudflare.com") && raw.contains("路由") {
        "測速網站尚未走 VPN。請從「新增網域或 IP」加入 speed.cloudflare.com，等分流生效後重試。"
    } else if raw.contains("隧道") || raw.contains("utun") {
        "找不到可確認的 VPN 連線。請先連上 VPN，再重新整理後重試。"
    } else if raw.contains("解析") {
        "無法查詢網站位址。請確認網路連線與網址後重試。"
    } else if raw.contains("清單") || matches!(action, "add" | "remove") {
        "請檢查輸入是否為有效的網域、網址、IPv4 或網段，並確認清單可以讀寫。"
    } else if raw.contains("直連") || raw.contains("預設路由") || raw.contains("介面") {
        "無法確認測試所用的網路。請確認網路與 VPN 狀態後重試；不會改用其他路徑。"
    } else {
        "請確認網路與 VPN App 狀態後重試；若持續失敗，可開啟進階資訊查看原因。"
    };
    let title = match action {
        "add" => "未能新增",
        "remove" => "未能移除",
        "mode" => "未能儲存模式",
        "connect" => "未能送出連線要求",
        "disconnect" => "未能送出中斷要求",
        "speedtest" => "測速未完成",
        _ => "檢查未完成",
    };
    format!("{title}\n{reason}")
}
fn summary(action: &str, args: &[String], ok: bool, raw: &str) -> String {
    if !(ok || action == "health" && raw.lines().any(|l| l.contains(" HTTPS="))) {
        return failure(action, raw);
    }
    match action {
        "status" => connection(raw),
        "doctor" => {
            let data = format!("{raw}\nrouting_kind=managed\nmode={}\n", field(raw, "mode"));
            connection(&data)
        }
        "speedtest" => {
            let number = |key| {
                field(raw, key)
                    .parse::<f64>()
                    .ok()
                    .filter(|n| n.is_finite() && *n > 0.0)
            };
            let parsed = number("mbps")
                .zip(number("downloaded_bytes"))
                .zip(number("effective_bytes"))
                .zip(number("transfer_seconds"));
            let label = match field(raw, "measurement") {
                "sustained" => "持續下載估計",
                "short" => "短下載平均（流量上限）",
                _ => return "未取得有效測速結果，請重試".into(),
            };
            if let Some((((speed, downloaded), effective), seconds)) = parsed {
                format!("{}{label}：{speed:.1} Mbps\n來源：speed.cloudflare.com\n下載 {:.0} MB（有效 {:.0} MB／{seconds:.3} s）\n排除暖機與首位元組等待，非線路峰值；路徑細節見進階輸出",
                    if args.first().map(String::as_str) == Some("vpn") { "VPN " } else { "直連" },
                    downloaded / 1_000_000.0, effective / 1_000_000.0)
            } else {
                "未取得有效測速結果，請重試".into()
            }
        }
        "health" => {
            let rows: Vec<_> = raw
                .lines()
                .filter_map(|line| {
                    let (host, rest) = line.split_once(' ')?;
                    if let Some(code) = rest.strip_prefix("HTTPS=") {
                        let code = code.split_whitespace().next().unwrap_or("");
                        let good = code.parse::<u16>().is_ok_and(|n| (200..400).contains(&n));
                        Some(format!(
                            "{} {host}：{}",
                            if good { "✓" } else { "⚠" },
                            if good {
                                "網站可連線"
                            } else if code == "failed" {
                                "網站連線失敗，請檢查網路或直接開啟網站確認"
                            } else {
                                "網站回應異常，請稍後重試或直接開啟網站確認"
                            }
                        ))
                    } else if rest.starts_with("interface=") {
                        Some(format!("{host}：IP／網段不提供網站連線測試"))
                    } else {
                        None
                    }
                })
                .collect();
            if rows.is_empty() {
                "沒有可測試的網站，請先新增一般網域（萬用網域不直接測試）".into()
            } else {
                format!(
                    "網站連線檢查結果{}\n{}",
                    if ok {
                        ""
                    } else {
                        "（部分目標未取得有效結果，請檢查網路後重試）"
                    },
                    rows.join("\n")
                )
            }
        }
        "add" => "已新增至清單；既有項目不會重複新增\n請重新整理確認實際路徑，儲存不代表路由已套用"
            .into(),
        "remove" => "已從清單移除。\n可在選單查看目前的連線狀態。".into(),
        "mode" => "模式已儲存，等待分流服務套用\n請重新整理確認實際生效狀態".into(),
        "connect" => "已送出 VPN 連線要求\n請重新整理確認是否已連線；分流生效狀態會另外顯示".into(),
        "disconnect" => "已送出 VPN 中斷要求\n請重新整理確認是否已中斷".into(),
        _ => unreachable!(),
    }
}

// Killing the whole process group also stops curl and provider hooks. Output goes
// to a private file, not a pipe that can deadlock when an arbitrary hook fills it.
fn execute(
    dir: &Path,
    args: &[String],
    timeout: Duration,
) -> std::io::Result<(bool, bool, String)> {
    let output = private_file(&dir.join("output"))?;
    output.set_len(0)?;
    let mut command = Command::new(std::env::current_exe()?);
    command
        .args(args)
        .stdin(Stdio::null())
        .stdout(output.try_clone()?)
        .stderr(output.try_clone()?);
    // SAFETY: setpgid is async-signal-safe and does not touch allocator state.
    unsafe {
        command.pre_exec(|| {
            if libc::setpgid(0, 0) == 0 {
                Ok(())
            } else {
                Err(std::io::Error::last_os_error())
            }
        });
    }
    let mut child = command.spawn()?;
    let start = Instant::now();
    let (ok, timed_out) = loop {
        if let Some(status) = child.try_wait()? {
            break (status.success(), false);
        }
        if start.elapsed() >= timeout || output.metadata()?.len() > 1_048_576 {
            // SAFETY: child owns this new process group; a negative PID targets it.
            unsafe {
                libc::kill(-(child.id() as i32), libc::SIGKILL);
            }
            child.wait()?;
            break (false, true);
        }
        sleep(Duration::from_millis(50));
    };
    let mut raw = String::new();
    File::open(dir.join("output"))?
        .take(1_048_576)
        .read_to_string(&mut raw)?;
    Ok((ok, timed_out, raw))
}
fn render(dir: &Path) -> std::io::Result<()> {
    if !dir.try_exists()? {
        return Ok(());
    }
    let file = private_file(&dir.join("lock"))?;
    let idle = lock(&file);
    let value = match fs::read_to_string(dir.join("result")) {
        Ok(value) => value,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(e),
    };
    let mut lines = value.lines();
    let stamp = lines
        .next()
        .and_then(|s| s.parse::<u64>().ok())
        .unwrap_or(0);
    let state = lines.next().unwrap_or("");
    if !idle {
        println!("操作進行中，請稍候（避免重複點擊） | disabled=true");
    } else if state == "running" {
        println!("上次操作中斷，結果未確認。請重新檢查狀態後再試。 | disabled=true");
    } else if stamp != 0 {
        let age = now().saturating_sub(stamp);
        println!(
            "上次操作：{age} 秒前{} | disabled=true",
            if age >= 300 {
                "（非即時結果，請重新檢查）"
            } else {
                "（僅代表當時狀態）"
            }
        );
        for line in lines.take(100) {
            println!("{} | disabled=true", text(line));
        }
    }
    Ok(())
}
fn confirm_remove(target: &str) -> bool {
    Command::new("osascript").args(["-e", "on run argv", "-e",
        "set answer to display dialog (\"要從 VPN 清單移除「\" & item 1 of argv & \"」嗎？\") with title \"vpn-split\" buttons {\"取消\", \"移除\"} default button \"取消\" cancel button \"取消\"",
        "-e", "if button returned of answer is \"移除\" then return \"confirmed-remove\"",
        "-e", "return \"\"", "-e", "end run", target])
        .stdin(Stdio::null()).stderr(Stdio::null()).output()
        .is_ok_and(|o| o.status.success() && o.stdout == b"confirmed-remove\n")
}
fn present_result(message: &str) {
    if std::env::var("SWIFTBAR").as_deref() != Ok("1") {
        return;
    }
    let readable: String = message.lines().take(20).collect::<Vec<_>>().join("\n");
    let _ = Command::new("osascript").args(["-e", "on run argv", "-e", "activate", "-e",
        "display dialog (item 1 of argv) with title \"vpn-split：操作結果\" buttons {\"好\"} default button \"好\" giving up after 30",
        "-e", "end run", &readable]).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).status();
}
pub fn run(p: &Paths, args: &[String]) -> CmdResult {
    if args == ["menu-info"] {
        return network::render(p).map_err(|e| e.to_string().into());
    }
    if matches!(args.first().map(String::as_str), Some("render" | "details")) {
        return worker(p, args);
    }
    // SwiftBar owns the caller, not the supervisor. Its cancellation must not
    // release the work lock or abandon the timeout for a running provider hook.
    let status = Command::new(std::env::current_exe().map_err(|e| e.to_string())?)
        .arg("__ui-worker")
        .args(args)
        .process_group(0)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map_err(|e| e.to_string())?;
    if status.success() {
        Ok(())
    } else {
        Err("無法完成選單操作，請確認設定目錄可以讀寫".into())
    }
}
pub fn worker(p: &Paths, args: &[String]) -> CmdResult {
    run_inner(p, args).map_err(|e| {
        if args.first().map(String::as_str) != Some("render") && std::env::var("SWIFTBAR").as_deref() == Ok("1") {
            let _ = Command::new("osascript").args(["-e",
                "display dialog \"無法完成操作或儲存結果。請確認設定目錄可以讀寫，重新整理後再試。\" with title \"vpn-split\" buttons {\"好\"} default button \"好\""])
                .stdout(Stdio::null()).stderr(Stdio::null()).status();
        }
        e.to_string().into()
    })
}
fn run_inner(p: &Paths, args: &[String]) -> Result<(), Box<dyn std::error::Error>> {
    if p.is_root {
        return Err("選單操作必須以一般使用者執行".into());
    }
    let action = args.first().map(String::as_str).unwrap_or("");
    let rest = &args[args.len().min(1)..];
    let dir = p.conf_dir.join(".ui");
    if action == "render" && rest.is_empty() {
        return Ok(render(&dir)?);
    }
    if action == "details" && rest.is_empty() {
        if dir.join("output").is_file() {
            Command::new("/usr/bin/open")
                .arg("-t")
                .arg(dir.join("output"))
                .status()?;
        }
        return Ok(());
    }
    let valid = match action {
        "status" | "doctor" | "health" | "connect" | "disconnect" | "import" | "export" => {
            rest.is_empty()
        }
        "speedtest" => rest.len() == 1 && matches!(rest[0].as_str(), "direct" | "vpn"),
        "mode" => rest.len() == 1 && matches!(rest[0].as_str(), "split" | "full"),
        "add" | "remove" => rest.len() == 1,
        _ => false,
    };
    if !valid {
        return Err("不支援的選單操作".into());
    }
    if action == "remove" && !confirm_remove(&rest[0]) {
        return Ok(());
    }
    fs::create_dir_all(&dir)?;
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o700))?;
    let guard = private_file(&dir.join("lock"))?;
    if !lock(&guard) {
        return Ok(());
    }
    if matches!(action, "import" | "export") {
        refresh();
        let outcome = crate::transfer_ui::run(p, action);
        let message = match outcome {
            Ok(Some(message)) => message,
            Ok(None) => {
                drop(guard);
                refresh();
                return Ok(());
            }
            Err(error) => format!(
                "{}\n{error}",
                if action == "import" {
                    "未能匯入清單"
                } else {
                    "未能匯出清單"
                }
            ),
        };
        save(&dir, "output", &message)?;
        save(&dir, "result", &format!("{}\ndone\n{message}\n", now()))?;
        drop(guard);
        refresh();
        present_result(&message);
        return Ok(());
    }
    save(&dir, "result", &format!("{}\nrunning\n", now()))?;
    refresh();
    let already_listed = action == "add"
        && crate::entry::normalize(&rest[0])
            .ok()
            .is_some_and(|target| {
                crate::config::entries(p).is_ok_and(|entries| entries.contains(&target))
            });
    let cli_args = if action == "status" {
        vec!["info".into()]
    } else {
        args.to_vec()
    };
    let result = execute(
        &dir,
        &cli_args,
        Duration::from_secs(if action == "health" { 120 } else { 45 }),
    );
    let succeeded = matches!(&result, Ok((true, false, _)));
    let message = match result {
        Ok((_, true, _)) => {
            "操作逾時，結果未確認\n請檢查網路與 VPN 狀態後重試；若剛才變更設定，請先重新整理確認"
                .into()
        }
        Ok((true, false, _)) if already_listed => "此項目已在清單中，未重複新增".into(),
        Ok((ok, _, raw)) => summary(action, rest, ok, &raw),
        Err(_) => "操作未完成\n請確認設定目錄可以讀寫，並重新檢查狀態後再試".into(),
    };
    save(&dir, "result", &format!("{}\ndone\n{message}\n", now()))?;
    drop(guard);
    refresh();
    if !succeeded || !matches!(action, "add" | "remove") {
        present_result(&message);
    }
    Ok(())
}

#[cfg(test)]
#[path = "ui_tests.rs"]
mod tests;
