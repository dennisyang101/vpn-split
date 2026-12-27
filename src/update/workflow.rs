//! Explicit background checks and installs. Cache content is presentation, never authorization.
use super::{
    parse_release,
    platform::{self, Plan, Real},
    policy,
    transaction::{self, Backend, Service},
    transport, verify_archive, Result, Selection, API, MAX_ARCHIVE,
};
use crate::{config::Paths, error::CmdResult, ui};
use serde::{Deserialize, Serialize};
use sha2::Digest;
use std::{
    env, fs,
    os::unix::process::CommandExt,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, Instant},
};
#[derive(Default, Serialize, Deserialize)]
struct State {
    checked_at: u64,
    status: String,
    message: String,
    selection: Option<Selection>,
    #[serde(default)]
    recovery_required: bool,
}
fn load(dir: &Path) -> Result<State> {
    if !dir.join("state.json").try_exists()? {
        return Ok(State::default());
    }
    Ok(serde_json::from_slice(&platform::read_regular(
        &dir.join("state.json"),
        1_048_576,
    )?)?)
}
fn save(dir: &Path, state: &State) -> Result<()> {
    transaction::atomic(&dir.join("state.json"), &serde_json::to_vec(state)?, 0o600)
}
fn directory(p: &Paths) -> Result<PathBuf> {
    if p.is_root {
        return Err("更新必須以一般使用者執行".into());
    }
    let dir = p.conf_dir.join(".update");
    if !p.conf_dir.is_dir() {
        fs::create_dir_all(&p.conf_dir)?;
    }
    platform::private_dir(&dir, unsafe { libc::geteuid() })?;
    Ok(dir)
}
fn render(dir: &Path) -> Result<()> {
    let guard = ui::private_file(&dir.join("lock"))?;
    let idle = ui::lock(&guard);
    let state = load(dir)?;
    if !idle {
        println!("更新操作進行中，請勿重複點擊 | disabled=true");
    } else if state.recovery_required
        || dir.join("transaction/journal.json").try_exists()?
        || local_pending()?
        || platform::root_pending()?
    {
        println!("安裝尚待復原／驗證，請執行 update recover | disabled=true");
    } else if state.status == "running" {
        println!("上次更新操作中斷；尚未確認安裝，請執行復原 | disabled=true");
    } else if !state.message.is_empty() {
        println!("{} | disabled=true", ui::text(&state.message));
    } else {
        println!("尚未檢查更新 | disabled=true");
    }
    if state.checked_at != 0 {
        println!(
            "上次檢查：Unix {}（{} 秒前） | disabled=true",
            state.checked_at,
            ui::now().saturating_sub(state.checked_at)
        );
    }
    println!("官方版本與手動下載 | href=https://github.com/dennisyang101/vpn-split/releases");
    Ok(())
}
pub fn run(p: &Paths, args: &[String]) -> CmdResult {
    let result = (|| -> Result<()> {
        let dir = directory(p)?;
        match args {
            [action] if action == "render" => render(&dir),
            [action] if matches!(action.as_str(), "check" | "install" | "recover") => {
                Command::new(env::current_exe()?)
                    .arg("__update-worker")
                    .arg(action)
                    .process_group(0)
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .spawn()?;
                Ok(())
            }
            _ => Err("update render|check|install|recover".into()),
        }
    })();
    result.map_err(|e| e.to_string().into())
}
fn selection_by_id(selected: &Selection, deadline: Instant) -> Result<()> {
    let actual = parse_release(&transport::get(
        &format!("{API}/{}", selected.release_id),
        false,
        1_048_576,
        deadline,
    )?)?;
    if actual != *selected {
        return Err("selected release or asset identity changed; check again".into());
    }
    Ok(())
}
fn check(state: &mut State, dir: &Path) -> Result<()> {
    check_with(state, dir, &transport::get)
}
fn check_with(state: &mut State, dir: &Path, fetch: &Fetch) -> Result<()> {
    if state.recovery_required
        || dir.join("transaction/journal.json").try_exists()?
        || local_pending()?
        || platform::root_pending()?
    {
        return Err("安裝尚待復原；請先執行 update recover，未查詢網路".into());
    }
    state.checked_at = ui::now();
    state.selection = None;
    let selected = parse_release(&fetch(
        &format!("{API}/latest"),
        false,
        1_048_576,
        Instant::now() + Duration::from_secs(30),
    )?)?;
    let status = policy(env!("CARGO_PKG_VERSION"), &selected.version.to_string())?;
    state.status = status.into();
    state.message = match status {
        "new" => format!("可更新至 {}；安裝前會再次確認此版本", selected.version),
        "current" => "目前已是最新穩定版本".into(),
        "ahead" => "目前版本高於官方穩定版，不會降版".into(),
        _ => "開發／預發版本僅供手動下載，不會覆寫".into(),
    };
    if status == "new" {
        state.selection = Some(selected);
    }
    Ok(())
}
fn confirm(version: &str) -> bool {
    confirm_dialog(
        &format!("安裝 vpn-split {version}？既有設定將保留。如已安裝分流服務，安裝及最終確認可能各要求一次管理員授權，並短暫中斷路由；請保留獨立復原連線。"),
        "vpn-split 更新",
        "安裝",
    )
}
fn confirm_dialog(message: &str, title: &str, button: &str) -> bool {
    Command::new("osascript").args(["-e","on run argv","-e",
        "set answer to display dialog (item 1 of argv) with title (item 2 of argv) buttons {\"取消\", item 3 of argv} default button \"取消\" cancel button \"取消\"",
        "-e","if button returned of answer is (item 3 of argv) then return \"confirmed-update\"","-e","return \"\"","-e","end run",message,title,button])
        .stdin(Stdio::null()).stderr(Stdio::null()).output().is_ok_and(|o|o.status.success()&&o.stdout==b"confirmed-update\n")
}
fn bin_directory() -> Result<PathBuf> {
    #[cfg(test)]
    if let Some(path) = platform::sandbox::with(|s| s.helper.parent().unwrap().to_path_buf()) {
        return Ok(path);
    }
    let home = PathBuf::from(env::var_os("HOME").ok_or("HOME missing")?);
    Ok(env::var_os("VPN_SPLIT_BIN_DIR")
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".local/bin")))
}
fn plan() -> Result<Plan> {
    let home = PathBuf::from(env::var_os("HOME").ok_or("HOME missing")?);
    let bin = bin_directory()?;
    let output = Command::new("defaults")
        .args(["read", "com.ameba.SwiftBar", "PluginDirectory"])
        .output()?;
    let plugin = if output.status.success() && !output.stdout.is_empty() {
        PathBuf::from(std::str::from_utf8(&output.stdout)?.trim())
    } else {
        home.join(".config/swiftbar")
    };
    let cli = bin.join("vpn-split");
    if fs::canonicalize(&cli)? != fs::canonicalize(env::current_exe()?)? {
        return Err("請使用實際安裝的 CLI 執行更新".into());
    }
    Ok(Plan {
        uid: unsafe { libc::getuid() },
        gid: unsafe { libc::getgid() },
        cli,
        plugin: plugin.join("vpn-split.1m.sh"),
    })
}
fn quote(text: &str) -> String {
    format!("'{}'", text.replace('\'', "'\\''"))
}
fn authorize(selected: &Selection, plan: &Plan, digest: &str, action: &str) -> Result<String> {
    if digest.len() != 64
        || !digest.bytes().all(|b| b.is_ascii_hexdigit())
        || !selected.version.pre.is_empty()
        || !selected.version.build.is_empty()
    {
        return Err("invalid authorization payload".into());
    }
    let script = include_str!("root-bootstrap.sh").replace(
        "@@METADATA_SCRIPT@@",
        &quote(include_str!("root-metadata.js")),
    );
    let args = [
        selected.version.to_string(),
        digest.into(),
        serde_json::to_string(selected)?,
        serde_json::to_string(plan)?,
        action.into(),
    ];
    let shell = format!(
        "/usr/bin/env -i PATH=/usr/bin:/bin:/usr/sbin:/sbin /bin/bash -c {} -- {}",
        quote(&script),
        args.iter().map(|s| quote(s)).collect::<Vec<_>>().join(" ")
    );
    let output = native_output(Path::new("/usr/bin/osascript"), &shell)?;
    let id = std::str::from_utf8(&output)?.trim().to_owned();
    if id.len() != 64 || !id.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("missing root transaction identity; recovery retained".into());
    }
    Ok(id)
}
type Fetch<'a> = dyn Fn(&str, bool, u64, Instant) -> Result<Vec<u8>> + 'a;
fn staged_with(
    selected: &Selection,
    dir: &Path,
    fetch: &Fetch<'_>,
) -> Result<(tempfile::TempDir, Vec<u8>, Vec<u8>, String)> {
    let deadline = Instant::now() + Duration::from_secs(120);
    let actual = parse_release(&fetch(
        &format!("{API}/{}", selected.release_id),
        false,
        1_048_576,
        deadline,
    )?)?;
    if actual != *selected {
        return Err("selected release or asset identity changed; check again".into());
    }
    let archive = fetch(
        &selected.archive.browser_download_url,
        true,
        MAX_ARCHIVE,
        deadline,
    )?;
    let checksum = fetch(
        &selected.checksum.browser_download_url,
        true,
        1024,
        deadline,
    )?;
    if archive.len() as u64 != selected.archive.size
        || checksum.len() as u64 != selected.checksum.size
    {
        return Err("selected asset size mismatch".into());
    }
    let binary = verify_archive(&archive, &checksum)?;
    let stage = tempfile::Builder::new().prefix("stage-").tempdir_in(dir)?;
    let executable = stage.path().join("vpn-split");
    transaction::atomic(&executable, &binary, 0o500)?;
    let mut cmd = Command::new(&executable);
    cmd.arg("--version");
    let output = transport::capture(cmd, 4096, deadline)?;
    if output != format!("vpn-split {}\n", selected.version).as_bytes() {
        return Err("downloaded binary version mismatch".into());
    }
    let mut cmd = Command::new(&executable);
    cmd.arg("__update-plugin");
    let plugin = transport::capture(cmd, 1_048_576, deadline)?;
    if !plugin.starts_with(b"#!/bin/bash\n") {
        return Err("downloaded plugin missing".into());
    }
    let digest = format!("{:x}", sha2::Sha256::digest(&archive));
    Ok((stage, binary, plugin, digest))
}
fn native_shell(shell: &str) -> Result<()> {
    native_shell_with(Path::new("/usr/bin/osascript"), shell)
}
fn native_shell_with(osascript: &Path, shell: &str) -> Result<()> {
    native_output(osascript, shell).map(|_| ())
}
fn native_output(osascript: &Path, shell: &str) -> Result<Vec<u8>> {
    let result = Command::new(osascript)
        .args([
            "-e",
            "on run argv",
            "-e",
            "do shell script (item 1 of argv) with administrator privileges",
            "-e",
            "end run",
            shell,
        ])
        .stdin(Stdio::null())
        .output()?;
    if !result.status.success() {
        return Err(format!(
            "管理員授權取消或更新失敗；保留復原資料：{}",
            String::from_utf8_lossy(&result.stderr).trim()
        )
        .into());
    }
    Ok(result.stdout)
}
struct OperationLock(fs::File);
impl Drop for OperationLock {
    fn drop(&mut self) {
        use std::os::fd::AsRawFd;
        // SAFETY: the owned file descriptor remains valid until this guard is dropped.
        unsafe {
            libc::flock(self.0.as_raw_fd(), libc::LOCK_UN);
        }
    }
}
fn transaction_dir(plan: &Plan) -> Result<PathBuf> {
    Ok(
        fs::canonicalize(plan.cli.parent().ok_or("missing installation directory")?)?
            .join(".vpn-split-update"),
    )
}
fn journal_present(dir: &Path) -> Result<bool> {
    match fs::symlink_metadata(dir.join("journal.json")) {
        Ok(_) => Ok(true),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e.into()),
    }
}
fn local_pending() -> Result<bool> {
    let bin = bin_directory()?;
    if !bin.try_exists()? {
        return Ok(false);
    }
    let dir = fs::canonicalize(bin)?.join(".vpn-split-update");
    match fs::symlink_metadata(&dir) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e.into()),
        Ok(_) => platform::private_dir(&dir, unsafe { libc::geteuid() })?,
    }
    journal_present(&dir)
}
fn recover_local(plan: &Plan, txn: &Path) -> Result<()> {
    if !journal_present(txn)? {
        return Ok(());
    }
    let old: Plan = serde_json::from_slice(&platform::read_owned(
        &txn.join("plan.json"),
        65536,
        plan.uid,
        0o077,
    )?)?;
    if old.uid != plan.uid || old.gid != plan.gid || old.cli != plan.cli {
        return Err("recovery installation identity mismatch; data retained".into());
    }
    transaction::recover(
        &Real {
            plan: old,
            privileged: false,
        },
        txn,
    )
}
fn local_lock(plan: &Plan) -> Result<OperationLock> {
    let file = ui::private_file(
        &plan
            .cli
            .parent()
            .ok_or("missing installation directory")?
            .join(".vpn-split-update.lock"),
    )?;
    if !ui::lock(&file) {
        return Err("another update is using this installation".into());
    }
    Ok(OperationLock(file))
}
fn recover_user(dir: &Path) -> Result<String> {
    if !confirm_dialog(
        "復原中斷的更新並還原原版本？既有設定將保留，不會下載新版。若需復原既有分流服務，可能要求管理員授權並短暫中斷路由；請保留獨立復原連線。",
        "vpn-split 復原更新",
        "復原",
    ) {
        return Ok("已取消復原，未變更安裝".into());
    }
    let plan = plan()?;
    if platform::root_pending()? {
        native_shell(&format!(
            "/usr/bin/env -i PATH=/usr/bin:/bin:/usr/sbin:/sbin {} __update-recover",
            quote(&format!("{}/controller", platform::ROOT_DIR))
        ))?;
        if platform::root_pending()? {
            return Err("system recovery remains incomplete".into());
        }
        return Ok("中斷系統交易已復原；未下載或安裝新版本".into());
    }
    match platform::detect()? {
        Service::Absent => {
            let _lock = local_lock(&plan)?;
            let txn = transaction_dir(&plan)?;
            platform::private_dir(&txn, plan.uid)?;
            recover_local(&plan, &txn)?;
        }
        state @ (Service::Active | Service::Stopped) => {
            // No public root marker means no system transaction ever reached its journal.
            // In particular, cancelling the first authorization must not require a nonexistent controller.
            if local_pending()? || dir.join("transaction/journal.json").try_exists()? {
                return Err(
                    "user transaction and installed service state conflict; recovery data retained"
                        .into(),
                );
            }
            let backend = Real {
                plan,
                privileged: false,
            };
            backend.preflight(state)?;
            if backend.read(1)? != include_bytes!("../../menu/vpn-split.1m.sh") {
                return Err("installed plugin differs from CLI; manual repair required".into());
            }
            return Ok("沒有待復原的系統交易；現有 CLI、選單與 helper 已確認".into());
        }
        Service::Unknown => {
            return Err("服務狀態未知；保留復原資料，請先檢查 launchd 與 helper".into())
        }
    }
    Ok("中斷交易已復原；未下載或安裝新版本".into())
}
fn install(dir: &Path, state: &mut State) -> Result<String> {
    install_with(dir, state, &Native)
}
trait InstallSystem {
    fn confirm(&self, version: &str) -> bool;
    fn plan(&self) -> Result<Plan>;
    fn fetch(&self) -> &Fetch<'_>;
    fn authorize(&self, selected: &Selection, plan: &Plan, digest: &str) -> Result<String>;
    fn finalize(&self, id: &str) -> Result<()>;
}
struct Native;
impl InstallSystem for Native {
    fn confirm(&self, version: &str) -> bool {
        confirm(version)
    }
    fn plan(&self) -> Result<Plan> {
        plan()
    }
    fn fetch(&self) -> &Fetch<'_> {
        &transport::get
    }
    fn authorize(&self, selected: &Selection, plan: &Plan, digest: &str) -> Result<String> {
        authorize(selected, plan, digest, "install")
    }
    fn finalize(&self, id: &str) -> Result<()> {
        finalize_system(id)
    }
}
fn install_with(dir: &Path, state: &mut State, system: &dyn InstallSystem) -> Result<String> {
    let selected = state
        .selection
        .as_ref()
        .ok_or("請先檢查更新並選取版本；安裝尚未變更")?
        .clone();
    if policy(env!("CARGO_PKG_VERSION"), &selected.version.to_string())? != "new" {
        return Err("目前版本不可自動更新或降版".into());
    }
    if !system.confirm(&selected.version.to_string()) {
        return Ok("已取消更新，未變更安裝".into());
    }
    let plan = system.plan()?;
    let service = platform::detect()?;
    if service == Service::Unknown {
        return Err("分流服務狀態未知，已停止更新，未變更安裝".into());
    }
    let backend = Real {
        plan: plan.clone(),
        privileged: false,
    };
    let _local_lock = local_lock(&plan)?;
    let txn = transaction_dir(&plan)?;
    platform::private_dir(&txn, plan.uid)?;
    if platform::root_pending()? {
        return Err("pending system transaction; run update recover first".into());
    }
    if dir.join("transaction/journal.json").try_exists()? {
        return Err(
            "legacy configuration-scoped recovery data found; manual recovery required".into(),
        );
    }
    if service != Service::Absent && journal_present(&txn)? {
        return Err("user transaction conflicts with installed service; recovery retained".into());
    }
    // Only user-only recovery is allowed before native authorization.
    if service == Service::Absent {
        recover_local(&plan, &txn)?;
    }
    backend.preflight(service)?;
    let (_stage, binary, plugin, digest) = staged_with(&selected, dir, system.fetch())?;
    if service == Service::Absent {
        let current = backend.preflight(service)?;
        if policy(&current, &selected.version.to_string())? != "new" {
            return Err("installed version changed; check again".into());
        }
        state.recovery_required = true;
        save(dir, state)?;
        transaction::atomic(&txn.join("plan.json"), &serde_json::to_vec(&plan)?, 0o600)?;
        let files = [binary, plugin];
        let id = transaction::install(&backend, &txn, &files)?;
        if let Err(error) = backend.verify(&files, service) {
            return match transaction::recover(&backend, &txn) {
                Ok(()) => Err(format!(
                    "independent readback failed; old installation restored: {error}"
                )
                .into()),
                Err(rollback) => Err(format!(
                    "independent readback failed: {error}; recovery REQUIRED: {rollback}"
                )
                .into()),
            };
        }
        transaction::finalize(&backend, &txn, &id)?;
    } else {
        state.recovery_required = true;
        save(dir, state)?;
        let id = system.authorize(&selected, &plan, &digest)?;
        // Native success is followed by independent user-side readback of every component.
        if let Err(error) = backend.verify(&[binary.clone(), plugin, binary], service) {
            return Err(format!("independent user readback failed: {error}; COMPLETE recovery data retained; run update recover").into());
        }
        system.finalize(&id)?;
    }
    Ok(format!(
        "已安裝 {}；CLI、選單與既有服務已驗證",
        selected.version
    ))
}
pub fn worker(p: &Paths, args: &[String]) -> CmdResult {
    let result = (|| -> Result<()> {
        let [action] = args else {
            return Err("invalid update worker action".into());
        };
        if !matches!(action.as_str(), "check" | "install" | "recover") {
            return Err("invalid update worker action".into());
        }
        let dir = directory(p)?;
        let guard = ui::private_file(&dir.join("lock"))?;
        if !ui::lock(&guard) {
            return Ok(());
        }
        let guard = OperationLock(guard);
        let mut state = load(&dir)?;
        state.status = "running".into();
        save(&dir, &state)?;
        ui::refresh();
        let result = if action == "check" {
            check(&mut state, &dir)
        } else {
            (if action == "recover" {
                recover_user(&dir)
            } else {
                install(&dir, &mut state)
            })
            .map(|message| {
                if !message.starts_with("已取消") {
                    state.recovery_required = false;
                }
                state.message = message;
                state.status = if state.message.starts_with("已取消") {
                    "cancelled".into()
                } else {
                    "done".into()
                };
            })
        };
        if let Err(error) = result {
            state.status = "error".into();
            state.message = format!("更新未完成：{error}");
        }
        save(&dir, &state)?;
        drop(guard);
        ui::refresh();
        Ok(())
    })();
    result.map_err(|e| e.to_string().into())
}
fn clear_pending(marker: &Path) -> Result<()> {
    match fs::remove_file(marker) {
        Ok(()) => fs::File::open(marker.parent().ok_or("missing marker parent")?)?.sync_all()?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
        Err(e) => return Err(e.into()),
    }
    Ok(())
}
fn prepare_system(backend: &Real, txn: &Path, marker: &Path, files: &[Vec<u8>]) -> Result<String> {
    if journal_present(txn)? || marker.try_exists()? {
        return Err("pending system transaction; recover first".into());
    }
    if !matches!(backend.service()?, Service::Active | Service::Stopped) {
        return Err("existing system service required; no service will be added".into());
    }
    transaction::atomic(
        &txn.join("plan.json"),
        &serde_json::to_vec(&backend.plan)?,
        0o600,
    )?;
    transaction::atomic(marker, b"recovery-required\n", 0o644)?;
    let id = transaction::install(backend, txn, files)?;
    transaction::atomic(marker, id.as_bytes(), 0o644)?;
    Ok(id)
}
fn complete_prepared(
    backend: &Real,
    txn: &Path,
    marker: &Path,
    acknowledgement: Option<&str>,
    owner: u32,
) -> Result<()> {
    if let Some(id) = acknowledgement {
        let pending = platform::read_owned(marker, 128, owner, 0o022)?;
        if pending != id.as_bytes() {
            return Err("stale system acknowledgement; recovery retained".into());
        }
        transaction::finalize(backend, txn, id)?;
    } else {
        transaction::recover(backend, txn)?;
    }
    clear_pending(marker)
}
fn finalize_system(id: &str) -> Result<()> {
    if id.len() != 64 || !id.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("invalid transaction acknowledgement".into());
    }
    native_shell(&format!(
        "/usr/bin/env -i PATH=/usr/bin:/bin:/usr/sbin:/sbin {} __update-finalize {}",
        quote(&format!("{}/controller", platform::ROOT_DIR)),
        quote(id)
    ))?;
    if platform::root_pending()? {
        return Err("finalization incomplete; recovery data retained".into());
    }
    Ok(())
}
pub fn recover_root() -> CmdResult {
    complete_root(None)
}
pub fn finalize_root(id: &str) -> CmdResult {
    complete_root(Some(id))
}
fn complete_root(acknowledgement: Option<&str>) -> CmdResult {
    (|| -> Result<()> {
        if unsafe { libc::geteuid() } != 0 {
            return Err("native authorization required".into());
        }
        let executable = fs::canonicalize(env::current_exe()?)?;
        platform::immutable_root_path(&executable)?;
        if executable != Path::new(platform::ROOT_DIR).join("controller") {
            return Err("recovery requires immutable root-owned controller".into());
        }
        unsafe {
            if libc::setgroups(0, std::ptr::null()) != 0 {
                return Err("cannot clear supplementary groups".into());
            }
        }
        let root = Path::new(platform::ROOT_DIR);
        platform::private_dir(root, 0)?;
        let lock = ui::private_file(&root.join("lock"))?;
        if !ui::lock(&lock) {
            return Err("another system update is running".into());
        }
        let _lock = OperationLock(lock);
        let txn = root.join("transaction");
        platform::private_dir(&txn, 0)?;
        if journal_present(&txn)? {
            let plan: Plan = serde_json::from_slice(&platform::read_owned(
                &txn.join("plan.json"),
                65536,
                0,
                0o077,
            )?)?;
            platform::validate_identity(&plan)?;
            let backend = Real {
                plan,
                privileged: true,
            };
            return complete_prepared(
                &backend,
                &txn,
                Path::new(platform::PENDING),
                acknowledgement,
                0,
            );
        }
        if acknowledgement.is_some() {
            return Err("no transaction to acknowledge".into());
        }
        clear_pending(Path::new(platform::PENDING))
    })()
    .map_err(|e| e.to_string().into())
}
#[cfg(test)]
#[path = "workflow_tests.rs"]
mod tests;
pub fn root(args: &[String]) -> CmdResult {
    root_inner(args).map_err(|e| e.to_string().into())
}
fn root_inner(args: &[String]) -> Result<()> {
    if unsafe { libc::geteuid() } != 0 {
        return Err("root update worker requires native authorization".into());
    }
    let [selection, plan, action] = args else {
        return Err("invalid root update arguments".into());
    };
    if !matches!(action.as_str(), "install" | "recover") {
        return Err("invalid root action".into());
    }
    let selected: Selection = serde_json::from_str(selection)?;
    let plan: Plan = serde_json::from_str(plan)?;
    if plan.uid == 0
        || plan.gid == 0
        || !plan.cli.is_absolute()
        || !plan.plugin.is_absolute()
        || plan.cli.file_name().and_then(|n| n.to_str()) != Some("vpn-split")
        || plan.plugin.file_name().and_then(|n| n.to_str()) != Some("vpn-split.1m.sh")
    {
        return Err("invalid user installation identity".into());
    }
    platform::validate_identity(&plan)?;
    let executable = fs::canonicalize(env::current_exe()?)?;
    platform::immutable_root_path(&executable)?;
    if !executable.starts_with(platform::ROOT_DIR)
        || selected.version.to_string() != env!("CARGO_PKG_VERSION")
    {
        return Err("root worker must be the exact independently verified official release".into());
    }
    // Root must not retain supplementary administrator groups while operating on user files.
    unsafe {
        if libc::setgroups(0, std::ptr::null()) != 0 {
            return Err("cannot clear supplementary groups".into());
        }
    }
    let root = Path::new(platform::ROOT_DIR);
    platform::private_dir(root, 0)?;
    let lock = ui::private_file(&root.join("lock"))?;
    if !ui::lock(&lock) {
        return Err("another system update is already running".into());
    }
    let _lock = OperationLock(lock);
    let txn = root.join("transaction");
    platform::private_dir(&txn, 0)?;
    if journal_present(&txn)? || platform::root_pending()? {
        return Err("pending system transaction; run update recover first".into());
    }
    if action == "recover" {
        return Ok(());
    }
    selection_by_id(&selected, Instant::now() + Duration::from_secs(30))?;
    let backend = Real {
        plan,
        privileged: true,
    };
    let service = backend.service()?;
    if !matches!(service, Service::Active | Service::Stopped) {
        return Err("existing system service required; no service will be added".into());
    }
    let current = backend.preflight(service)?;
    if policy(&current, &selected.version.to_string())? != "new" {
        return Err("system update cannot overwrite a development build or downgrade".into());
    }
    transaction::atomic(
        &root.join("controller"),
        &platform::read_regular(&executable, super::MAX_BINARY)?,
        0o500,
    )?;
    let binary = platform::read_regular(&executable, super::MAX_BINARY)?;
    let id = prepare_system(
        &backend,
        &txn,
        Path::new(platform::PENDING),
        &[
            binary.clone(),
            include_bytes!("../../menu/vpn-split.1m.sh").to_vec(),
            binary,
        ],
    )?;
    println!("{id}");
    Ok(())
}
