//! User installation and explicit privileged routing installation.
use crate::{
    config::{self, Paths},
    error::CmdResult,
    sys::Sys,
};
use std::os::unix::fs::DirBuilderExt;
use std::{
    env, fs,
    io::{self, Write},
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    time::Duration,
};

const HELPER: &str = "/Library/PrivilegedHelperTools/local.vpn-split";
const PLIST: &str = "/Library/LaunchDaemons/local.vpn-split.plist";
const LEGACY: &str = "/Library/PrivilegedHelperTools/local.vpn-split-dns";
const SERVICE: &str = "system/local.vpn-split";
const STATE: &str = "/var/run/vpn-split/state";

fn command(s: &dyn Sys, prog: &str, args: &[&str]) -> CmdResult {
    let code = s.status(prog, args).map_err(|e| e.to_string())?;
    if code == Some(0) {
        Ok(())
    } else {
        Err(format!("{prog} 執行失敗（exit {code:?}）").into())
    }
}

fn stop(s: &dyn Sys, sleep: &dyn Fn(Duration)) -> CmdResult {
    let query = || {
        s.quiet_status("launchctl", &["print", SERVICE])
            .map_err(|e| e.to_string())
    };
    match query()? {
        Some(113) => return Ok(()),
        Some(0) => command(s, "sudo", &["launchctl", "bootout", SERVICE])?,
        n => {
            return Err(format!(
                "無法查詢 launchd 服務（exit {}），保留既有安裝",
                n.unwrap_or(1)
            )
            .into())
        }
    }
    for _ in 0..50 {
        match query()? {
            Some(113) => return Ok(()),
            Some(0) => sleep(Duration::from_millis(200)),
            n => {
                return Err(format!(
                    "無法確認 launchd 狀態（exit {}），保留既有安裝",
                    n.unwrap_or(1)
                )
                .into())
            }
        }
    }
    Err("launchd 尚未停止舊服務，請稍後重試".into())
}

fn plist(conf: &str, uid: u32) -> String {
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
<key>Label</key><string>local.vpn-split</string>
<key>ProgramArguments</key><array><string>{HELPER}</string><string>daemon</string></array>
<key>EnvironmentVariables</key><dict><key>VPN_SPLIT_CONF_DIR</key><string>{conf}</string><key>VPN_SPLIT_UID</key><string>{uid}</string><key>PATH</key><string>/usr/bin:/bin:/usr/sbin:/sbin</string></dict>
<key>RunAtLoad</key><true/><key>KeepAlive</key><true/>
<key>StandardErrorPath</key><string>/var/log/vpn-split.log</string>
</dict></plist>
"#
    )
}

struct Temp(PathBuf);
impl Drop for Temp {
    fn drop(&mut self) {
        if self.0.is_dir() {
            let _ = fs::remove_dir_all(&self.0);
        } else {
            let _ = fs::remove_file(&self.0);
        }
    }
}
fn temp(dir: &Path) -> io::Result<(Temp, fs::File)> {
    for n in 0..1000 {
        let path = dir.join(format!(".vpn-split-install.{}.{n}", std::process::id()));
        match fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
        {
            Ok(f) => return Ok((Temp(path), f)),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "無法建立暫存檔",
    ))
}
fn stage_dir() -> io::Result<Temp> {
    for n in 0..1000 {
        let path = env::temp_dir().join(format!("vpn-split-install.{}.{n}", std::process::id()));
        match fs::DirBuilder::new().mode(0o700).create(&path) {
            Ok(()) => return Ok(Temp(path)),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "無法建立暫存目錄",
    ))
}
fn write_binary(dest: &Path, bytes: &[u8]) -> io::Result<()> {
    let (tmp, mut file) = temp(dest.parent().unwrap())?;
    file.write_all(bytes)?;
    file.set_permissions(fs::Permissions::from_mode(0o755))?;
    fs::rename(&tmp.0, dest)
}
fn remove(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}
fn executable(path: &Path) -> bool {
    fs::metadata(path).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}
fn install_routing(
    s: &dyn Sys,
    bin: &Path,
    staged: &Path,
    state: &Path,
    sleep: &dyn Fn(Duration),
) -> CmdResult {
    stop(s, sleep)?;
    command(
        s,
        "sudo",
        &[
            "install",
            "-d",
            "-m",
            "755",
            "-o",
            "root",
            "-g",
            "wheel",
            "/Library/PrivilegedHelperTools",
        ],
    )?;
    command(
        s,
        "sudo",
        &[
            "install",
            "-S",
            "-m",
            "755",
            "-o",
            "root",
            "-g",
            "wheel",
            &bin.to_string_lossy(),
            HELPER,
        ],
    )?;
    if state.exists() {
        command(s, "sudo", &[HELPER, "restore"])?;
    }
    command(s, "sudo", &["rm", "-f", LEGACY])?;
    command(
        s,
        "sudo",
        &[
            "install",
            "-m",
            "644",
            "-o",
            "root",
            "-g",
            "wheel",
            &staged.to_string_lossy(),
            PLIST,
        ],
    )?;
    command(s, "sudo", &["launchctl", "bootstrap", "system", PLIST])
}
fn uninstall_routing(
    s: &dyn Sys,
    state: &Path,
    helper: &Path,
    sleep: &dyn Fn(Duration),
) -> CmdResult {
    let exists = executable(helper);
    if state.exists() && !exists {
        return Err("缺少系統 helper，無法安全復原既有路由".into());
    }
    stop(s, sleep)?;
    if exists {
        command(s, "sudo", &[&helper.to_string_lossy(), "restore"])?;
    }
    command(s, "sudo", &["rm", "-f", PLIST, HELPER, LEGACY])
}

pub fn run(p: &Paths, s: &dyn Sys, uninstall: bool, routing: bool) -> CmdResult {
    if !uninstall && p.is_root {
        return Err("請以一般使用者執行，由 sudo 授權系統安裝".into());
    }
    if uninstall && routing && p.is_root {
        return Err("請以一般使用者執行".into());
    }
    let home = PathBuf::from(env::var_os("HOME").unwrap_or_default());
    let bin = env::var_os("VPN_SPLIT_BIN_DIR")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".local/bin"));
    let plugin = s
        .output(
            "defaults",
            &["read", "com.ameba.SwiftBar", "PluginDirectory"],
        )
        .filter(|v| !v.trim().is_empty())
        .map(|v| PathBuf::from(v.trim()))
        .unwrap_or_else(|| home.join(".config/swiftbar"));
    let local = || -> io::Result<()> {
        if uninstall {
            for path in [
                bin.join("vpn-split"),
                bin.join("vpn-split-dns"),
                plugin.join("vpn-split.1m.sh"),
            ] {
                remove(&path)?;
            }
        } else {
            for dir in [&bin, &p.conf_dir, &plugin] {
                fs::create_dir_all(dir)?;
            }
            for (path, value) in [
                (&p.hosts, "speed.cloudflare.com\napi.ipify.org\n"),
                (&p.mode_file, "split\n"),
            ] {
                match fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(path)
                {
                    Ok(mut f) => f.write_all(value.as_bytes())?,
                    Err(e) if e.kind() == io::ErrorKind::AlreadyExists => (),
                    Err(e) => return Err(e),
                }
            }
            write_binary(&bin.join("vpn-split"), &fs::read(env::current_exe()?)?)?;
            write_binary(
                &plugin.join("vpn-split.1m.sh"),
                include_str!("../menu/vpn-split.1m.sh").as_bytes(),
            )?;
            remove(&bin.join("vpn-split-dns"))?;
        }
        Ok(())
    };
    if uninstall {
        if routing {
            uninstall_routing(s, Path::new(STATE), Path::new(HELPER), &std::thread::sleep)?;
        }
        local().map_err(|e| e.to_string())?;
        println!(
            "CLI and plugin removed. Configuration retained at {}.",
            p.conf_dir.display()
        );
    } else {
        local().map_err(|e| e.to_string())?;
        if !routing {
            println!(
                "User CLI and SwiftBar plugin installed. No daemon or privileged routes installed."
            );
            return Ok(());
        }
        config::provider(p)?;
        config::entries(p)?;
        // SAFETY: getuid has no preconditions.
        let uid = unsafe { libc::getuid() };
        config::secure_config(p, uid)?;
        let conf = p.conf_dir.to_str().ok_or("設定路徑含不支援字元")?;
        if conf.contains(['\n', '<', '>', '&']) {
            return Err("設定路徑含不支援字元".into());
        }
        let stage = stage_dir().map_err(|e| e.to_string())?;
        let staged = stage.0.join("service.plist");
        fs::write(&staged, plist(conf, uid)).map_err(|e| e.to_string())?;
        command(s, "plutil", &["-lint", &staged.to_string_lossy()])?;
        println!("即將安裝系統路由服務，VPN 支援時會調整 IPv4 路由。請先確保有獨立復原連線。");
        install_routing(
            s,
            &bin.join("vpn-split"),
            &staged,
            Path::new(STATE),
            &std::thread::sleep,
        )?;
        println!("路由服務已安裝。UID {uid}，設定 {conf}。請執行 doctor 檢查實際套用狀態。");
    }
    Ok(())
}
#[cfg(test)]
#[path = "install_tests.rs"]
mod tests;
