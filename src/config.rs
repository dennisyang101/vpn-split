//! User configuration: host list, mode, and provider files.

use crate::entry::normalize;
use std::env;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

pub const ROOT_RUN_DIR: &str = "/var/run/vpn-split";

#[derive(Debug, Clone)]
pub struct Paths {
    pub conf_dir: PathBuf,
    pub hosts: PathBuf,
    pub provider: PathBuf,
    pub mode_file: PathBuf,
    pub run_dir: PathBuf,
    pub state: PathBuf,
    pub learned: PathBuf,
    pub wildcards: PathBuf,
    pub is_root: bool,
    /// `VPN_SPLIT_UID`: the only user whose config files root will read.
    pub trusted_uid: Option<u32>,
}

impl Paths {
    pub fn new(
        conf_dir: PathBuf,
        run_dir: PathBuf,
        is_root: bool,
        trusted_uid: Option<u32>,
    ) -> Self {
        Paths {
            hosts: conf_dir.join("hosts.txt"),
            provider: conf_dir.join("provider.conf"),
            mode_file: conf_dir.join("mode"),
            state: run_dir.join("state"),
            learned: run_dir.join("learned"),
            wildcards: run_dir.join("wildcards"),
            conf_dir,
            run_dir,
            is_root,
            trusted_uid,
        }
    }

    /// Root always uses the fixed run dir; tests isolate user-side reads via `VPN_SPLIT_RUN_DIR`.
    pub fn from_env(euid: u32) -> Self {
        let home = env::var_os("HOME").map(PathBuf::from).unwrap_or_default();
        let conf = env::var_os("VPN_SPLIT_CONF_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join(".config/vpn-split"));
        let is_root = euid == 0;
        let run = match env::var_os("VPN_SPLIT_RUN_DIR") {
            Some(dir) if !is_root => PathBuf::from(dir),
            _ => PathBuf::from(ROOT_RUN_DIR),
        };
        let uid = env::var("VPN_SPLIT_UID").ok().and_then(|v| v.parse().ok());
        Paths::new(conf, run, is_root, uid)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Split,
    Full,
}

impl Mode {
    pub fn as_str(self) -> &'static str {
        match self {
            Mode::Split => "split",
            Mode::Full => "full",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Provider {
    Manual,
    Scutil(String),
    Hooks { start: PathBuf, stop: PathBuf },
}

impl Provider {
    pub fn kind(&self) -> &'static str {
        match self {
            Provider::Manual => "manual",
            Provider::Scutil(_) => "scutil",
            Provider::Hooks { .. } => "hooks",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EditAction {
    Add,
    Remove,
}

/// Reads a config file; as root, checks the opened file's owner so a symlink swap can't redirect it.
fn read_trusted(p: &Paths, path: &Path, owner_err: &str) -> Result<Option<String>, String> {
    let mut file = match File::open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("無法讀取 {}：{e}", path.display())),
    };
    if p.is_root {
        let owner = file.metadata().map_err(|e| e.to_string())?.uid();
        if p.trusted_uid != Some(owner) {
            return Err(owner_err.into());
        }
    }
    let mut text = String::new();
    file.read_to_string(&mut text)
        .map_err(|e| format!("無法讀取 {}：{e}", path.display()))?;
    Ok(Some(text))
}

fn entry_value(line: &str) -> String {
    let before_comment = line.split('#').next().unwrap_or("");
    before_comment
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect()
}

pub fn parse_entries(text: &str) -> Result<Vec<String>, String> {
    text.lines()
        .map(entry_value)
        .filter(|v| !v.is_empty())
        .map(|v| normalize(&v).map_err(|_| "清單包含無效項目，請檢查 hosts.txt".to_string()))
        .collect()
}

pub fn entries(p: &Paths) -> Result<Vec<String>, String> {
    match read_trusted(p, &p.hosts, "清單擁有者不符")? {
        Some(text) => parse_entries(&text),
        None => Ok(Vec::new()),
    }
}

pub fn mode(p: &Paths) -> Result<Mode, String> {
    let text = read_trusted(p, &p.mode_file, "模式檔擁有者不符")?.unwrap_or_default();
    Ok(if text.split('\n').next() == Some("full") {
        Mode::Full
    } else {
        Mode::Split
    })
}

pub fn set_mode(p: &Paths, mode: Mode) -> Result<(), String> {
    write_atomic(
        &p.conf_dir,
        &p.mode_file,
        &format!("{}\n", mode.as_str()),
        0o644,
    )
}

/// Writes via a temp file in the same directory, then renames over `dest`.
pub(crate) fn write_atomic(
    dir: &Path,
    dest: &Path,
    content: &str,
    perm: u32,
) -> Result<(), String> {
    fs::create_dir_all(dir).map_err(|e| format!("無法建立 {}：{e}", dir.display()))?;
    let mut tmp = tempfile_in(dir)?;
    let result = (|| {
        tmp.1.write_all(content.as_bytes())?;
        tmp.1.set_permissions(fs::Permissions::from_mode(perm))?;
        fs::rename(&tmp.0, dest)
    })();
    if let Err(e) = result {
        let _ = fs::remove_file(&tmp.0);
        return Err(format!("無法寫入 {}：{e}", dest.display()));
    }
    Ok(())
}

fn tempfile_in(dir: &Path) -> Result<(PathBuf, File), String> {
    for attempt in 0..100u32 {
        let path = dir.join(format!(".vpn-split.{}.{attempt}.tmp", std::process::id()));
        match fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
        {
            Ok(f) => return Ok((path, f)),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(format!("無法建立暫存檔：{e}")),
        }
    }
    Err("無法建立暫存檔".into())
}

/// `add`/`remove`: every item is validated before the file changes. Returns the lines to print.
pub(crate) fn hosts_lock(p: &Paths) -> Result<File, String> {
    fs::create_dir_all(&p.conf_dir).map_err(|_| "無法開啟清單資料夾，請檢查權限")?;
    let file = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(p.conf_dir.join(".hosts.lock"))
        .map_err(|_| "無法鎖定清單，請檢查資料夾權限")?;
    if !file.metadata().map_err(|e| e.to_string())?.is_file() {
        return Err("清單鎖定檔必須是一般檔案".into());
    }
    // SAFETY: the descriptor remains valid for the returned File's lifetime.
    if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        return Err("清單正在由其他操作更新，請稍後重試".into());
    }
    Ok(file)
}

pub fn edit(p: &Paths, action: EditAction, raw: &[String]) -> Result<Vec<String>, String> {
    let verb = if action == EditAction::Add {
        "add"
    } else {
        "remove"
    };
    if raw.is_empty() {
        return Err(format!("{verb} 需要至少一個項目"));
    }
    let values = raw
        .iter()
        .map(|r| normalize(r))
        .collect::<Result<Vec<_>, _>>()?;
    let _guard = hosts_lock(p)?;
    let mut printed = Vec::new();
    for val in values {
        let text = read_trusted(p, &p.hosts, "清單擁有者不符")?.unwrap_or_default();
        let mut out = String::new();
        for line in text.lines() {
            let check = entry_value(line);
            let matched =
                !check.is_empty() && normalize(&check).ok().as_deref() == Some(val.as_str());
            if !(action == EditAction::Remove && matched) {
                out.push_str(line);
                out.push('\n');
            }
        }
        if action == EditAction::Add && !parse_entries(&text)?.contains(&val) {
            out.push_str(&val);
            out.push('\n');
        }
        write_atomic(&p.conf_dir, &p.hosts, &out, 0o600)?;
        printed.push(format!("{verb}: {val}"));
    }
    Ok(printed)
}

pub fn parse_provider(text: &str) -> Result<Provider, String> {
    let mut seen: Vec<&str> = Vec::new();
    // split('\n') rather than lines(): a CRLF file must be rejected, not silently accepted.
    for line in text.split('\n') {
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((key, _)) = line.split_once('=') else {
            return Err("設定格式錯誤".into());
        };
        if line.contains('\r') {
            return Err("設定格式錯誤".into());
        }
        if !matches!(key, "kind" | "service" | "start" | "stop") {
            return Err(format!("未知設定：{key}"));
        }
        if seen.contains(&key) {
            return Err(format!("重複設定：{key}"));
        }
        seen.push(key);
    }
    let get = |key: &str| -> String {
        text.lines()
            .find_map(|l| {
                l.split_once('=')
                    .filter(|(k, _)| *k == key)
                    .map(|(_, v)| v.to_string())
            })
            .unwrap_or_default()
    };
    match get("kind").as_str() {
        "manual" => Ok(Provider::Manual),
        "scutil" => valid_service(&get("service")).map(Provider::Scutil),
        "hooks" => Ok(Provider::Hooks {
            start: valid_hook(&get("start"))?,
            stop: valid_hook(&get("stop"))?,
        }),
        _ => Err("Provider 必須為 manual、scutil 或 hooks".into()),
    }
}

fn valid_service(s: &str) -> Result<String, String> {
    let ok = !s.is_empty() && s.chars().count() <= 128 && !s.starts_with('-') && !s.contains('|');
    if ok {
        Ok(s.to_string())
    } else {
        Err("無效的 VPN service".into())
    }
}

fn valid_hook(s: &str) -> Result<PathBuf, String> {
    let executable =
        fs::metadata(s).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0);
    if s.starts_with('/') && executable {
        Ok(PathBuf::from(s))
    } else {
        Err("Hook 必須為絕對路徑的可執行檔".into())
    }
}

pub fn provider(p: &Paths) -> Result<Provider, String> {
    match fs::read_to_string(&p.provider) {
        Ok(text) => parse_provider(&text),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Provider::Manual),
        Err(e) => Err(format!("無法讀取設定：{e}")),
    }
}

pub fn show_provider(p: &Paths) -> String {
    fs::read_to_string(&p.provider).unwrap_or_else(|_| "kind=manual\n".into())
}

/// `config manual | scutil SERVICE | hooks START STOP`; the old file stays untouched on any error.
pub fn write_provider(p: &Paths, args: &[String]) -> Result<(), String> {
    let usage = || "config manual | scutil SERVICE | hooks START_PATH STOP_PATH".to_string();
    if args.iter().any(|a| a.contains('\n')) {
        return Err(usage());
    }
    let text = match args {
        [k] if k == "manual" => "kind=manual\n".to_string(),
        [k, service] if k == "scutil" => format!("kind=scutil\nservice={service}\n"),
        [k, start, stop] if k == "hooks" => format!("kind=hooks\nstart={start}\nstop={stop}\n"),
        _ => return Err(usage()),
    };
    parse_provider(&text)?;
    write_atomic(&p.conf_dir, &p.provider, &text, 0o600)
}

/// Root trusts config only if no user other than `uid` (or root) can alter it or any parent.
pub fn secure_config(p: &Paths, uid: u32) -> Result<(), String> {
    if uid == 0 || !p.conf_dir.is_absolute() {
        return Err("缺少受信任的設定擁有者 UID".into());
    }
    let mut dir = Some(p.conf_dir.as_path());
    while let Some(path) = dir {
        let meta = fs::symlink_metadata(path)
            .map_err(|_| format!("設定資料夾不可為符號連結：{}", path.display()))?;
        if !meta.is_dir() {
            return Err(format!("設定資料夾不可為符號連結：{}", path.display()));
        }
        if meta.uid() != uid && meta.uid() != 0 {
            return Err(format!("設定資料夾擁有者不符：{}", path.display()));
        }
        if meta.mode() & 0o022 != 0 {
            return Err(format!("設定資料夾可由其他使用者寫入：{}", path.display()));
        }
        dir = path.parent();
    }
    for path in [&p.hosts, &p.mode_file] {
        let Ok(meta) = fs::symlink_metadata(path) else {
            continue;
        };
        if !meta.is_file() || meta.uid() != uid {
            return Err("清單與模式必須由指定使用者擁有，且不可為符號連結".into());
        }
        if meta.mode() & 0o022 != 0 {
            return Err("清單與模式不可由其他使用者寫入".into());
        }
    }
    Ok(())
}

#[cfg(test)]
#[path = "config_tests.rs"]
mod tests;
