//! Platform adapter. Root never reads, writes or executes user paths with root privileges.
use super::{
    transaction::{self, Backend, Service},
    transport, Result, MAX_BINARY,
};
use serde::{Deserialize, Serialize};
use std::{
    fs,
    io::Read,
    os::unix::{
        fs::{MetadataExt, OpenOptionsExt},
        process::CommandExt,
    },
    path::{Path, PathBuf},
    process::Command,
    time::{Duration, Instant},
};
pub const HELPER: &str = "/Library/PrivilegedHelperTools/local.vpn-split";
pub const PLIST: &str = "/Library/LaunchDaemons/local.vpn-split.plist";
pub const PENDING: &str = "/Library/PrivilegedHelperTools/.vpn-split-update-pending";
pub fn root_pending() -> Result<bool> {
    #[cfg(test)]
    if let Some(value) = sandbox::with(|s| s.pending.try_exists().map_err(Into::into)) {
        return value;
    }
    match fs::symlink_metadata(PENDING) {
        Ok(m) if m.is_file() && m.uid() == 0 && m.mode() & 0o022 == 0 => Ok(true),
        Ok(_) => Err("untrusted system recovery marker".into()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e.into()),
    }
}
pub const ROOT_DIR: &str = "/Library/PrivilegedHelperTools/.vpn-split-update";
const SERVICE: &str = "system/local.vpn-split";

pub fn private_dir(path: &Path, uid: u32) -> Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    match fs::DirBuilder::new().mode(0o700).create(path) {
        Ok(()) => (),
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => (),
        Err(e) => return Err(e.into()),
    }
    let m = fs::symlink_metadata(path)?;
    if !m.is_dir() || m.uid() != uid || m.mode() & 0o077 != 0 {
        return Err("unsafe update directory ownership or permissions".into());
    }
    Ok(())
}
pub fn read_regular(path: &Path, limit: u64) -> Result<Vec<u8>> {
    read_checked(path, limit, None)
}
pub fn read_owned(path: &Path, limit: u64, uid: u32, forbidden: u32) -> Result<Vec<u8>> {
    read_checked(path, limit, Some((uid, forbidden)))
}
fn read_checked(path: &Path, limit: u64, identity: Option<(u32, u32)>) -> Result<Vec<u8>> {
    let file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    let m = file.metadata()?;
    if !m.is_file()
        || m.len() > limit
        || identity.is_some_and(|(uid, mask)| m.uid() != uid || m.mode() & mask != 0)
    {
        return Err("not a bounded regular file".into());
    }
    let mut bytes = Vec::new();
    file.take(limit + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > limit {
        return Err("file grew beyond bound".into());
    }
    Ok(bytes)
}
pub fn immutable_root_path(path: &Path) -> Result<()> {
    if !path.is_absolute() || fs::canonicalize(path)? != path {
        return Err("root staging path is not canonical".into());
    }
    for part in path.ancestors() {
        let m = fs::symlink_metadata(part)?;
        if m.uid() != 0 || m.mode() & 0o022 != 0 || m.file_type().is_symlink() {
            return Err("mutable root staging path".into());
        }
    }
    Ok(())
}
fn trusted_root_file(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|m| m.is_file() && m.uid() == 0 && m.mode() & 0o022 == 0)
}
fn classify(helper: bool, plist: bool, valid: bool, code: Option<i32>) -> Service {
    match (helper, plist, valid, code) {
        (false, false, _, Some(113)) => Service::Absent,
        (true, true, true, Some(113)) => Service::Stopped,
        (true, true, true, Some(0)) => Service::Active,
        _ => Service::Unknown,
    }
}
fn known_launch_state(code: Option<i32>, text: &str, daemon_pid: Option<i32>) -> bool {
    match code {
        Some(113) => daemon_pid.is_none(),
        Some(0) => {
            let values = |key: &str| -> Vec<&str> {
                text.lines()
                    .filter_map(|line| {
                        let (k, v) = line.trim().split_once(" = ")?;
                        (k == key).then_some(v)
                    })
                    .collect()
            };
            let states = values("state");
            let pids = values("pid");
            states == vec!["running"]
                && pids.len() == 1
                && daemon_pid.is_some()
                && pids[0].parse::<i32>().ok() == daemon_pid
        }
        _ => false,
    }
}
fn signal_zero(pid: i32) -> std::io::Result<()> {
    // Signal zero observes existence only; it never delivers a signal.
    if unsafe { libc::kill(pid, 0) } == 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}
fn observed_pid(
    path: &Path,
    owner: u32,
    probe: &dyn Fn(i32) -> std::io::Result<()>,
) -> Result<Option<i32>> {
    match fs::symlink_metadata(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
        Ok(_) => (),
    }
    let bytes = read_owned(path, 32, owner, 0o022)?;
    let pid = std::str::from_utf8(&bytes)?.trim().parse::<i32>()?;
    if pid <= 0 {
        return Err("invalid daemon PID".into());
    }
    match probe(pid) {
        Ok(()) => Ok(Some(pid)),
        Err(e) if e.raw_os_error() == Some(libc::EPERM) => Ok(Some(pid)),
        Err(e) if e.raw_os_error() == Some(libc::ESRCH) => Ok(None),
        Err(e) => Err(e.into()),
    }
}
pub fn detect() -> Result<Service> {
    #[cfg(test)]
    if let Some(value) = sandbox::with(|s| s.detect()) {
        return value;
    }
    let exists = |path: &str| -> Result<bool> {
        match fs::symlink_metadata(path) {
            Ok(_) => Ok(true),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(e.into()),
        }
    };
    let helper = exists(HELPER)?;
    let plist = exists(PLIST)?;
    let valid = trusted_root_file(Path::new(HELPER))
        && trusted_root_file(Path::new(PLIST))
        && valid_plist(&read_regular(Path::new(PLIST), 65536).unwrap_or_default());
    let mut cmd = Command::new("/bin/launchctl");
    cmd.args(["print", SERVICE]);
    let (code, bytes) =
        transport::capture_status(cmd, 65536, Instant::now() + Duration::from_secs(3))?;
    let pid = observed_pid(
        &Path::new(crate::config::ROOT_RUN_DIR).join("lock/pid"),
        0,
        &signal_zero,
    )?;
    let text = String::from_utf8(bytes)?;
    if !known_launch_state(code, &text, pid) {
        return Ok(Service::Unknown);
    }
    Ok(classify(helper, plist, valid, code))
}
fn valid_plist(bytes: &[u8]) -> bool {
    let Ok(value) = plist::Value::from_reader(std::io::Cursor::new(bytes)) else {
        return false;
    };
    let Some(d) = value.as_dictionary() else {
        return false;
    };
    let expected = vec![
        plist::Value::String(HELPER.into()),
        plist::Value::String("daemon".into()),
    ];
    d.get("Label").and_then(plist::Value::as_string) == Some("local.vpn-split")
        && d.get("ProgramArguments").and_then(plist::Value::as_array) == Some(&expected)
        && !d.contains_key("Program")
}
fn validate_user_path(path: &Path, uid: u32) -> Result<()> {
    if !path.is_absolute() || fs::canonicalize(path)? != path {
        return Err("user installation paths must be canonical without symlinks".into());
    }
    let m = fs::symlink_metadata(path)?;
    if !m.is_file() || m.uid() != uid || m.mode() & 0o022 != 0 {
        return Err("user installation must be a non-shared regular file owned by its user".into());
    }
    let parent = path.parent().ok_or("missing user install directory")?;
    if fs::symlink_metadata(parent)?.uid() != uid {
        return Err("installation directory is not user owned".into());
    }
    for ancestor in parent.ancestors() {
        let m = fs::symlink_metadata(ancestor)?;
        if !m.is_dir() || (m.uid() != 0 && m.uid() != uid) || m.mode() & 0o022 != 0 {
            return Err("user installation has an untrusted or shared ancestor".into());
        }
    }
    Ok(())
}
pub fn validate_identity(plan: &Plan) -> Result<()> {
    // SAFETY: root updater workers are single-threaded; only the primary gid is copied.
    let primary = unsafe {
        let p = libc::getpwuid(plan.uid);
        if p.is_null() {
            return Err("unknown update user".into());
        }
        (*p).pw_gid
    };
    if plan.uid == 0 || plan.gid != primary {
        return Err("invalid update user or primary group".into());
    }
    Ok(())
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Plan {
    pub uid: u32,
    pub gid: u32,
    pub cli: PathBuf,
    pub plugin: PathBuf,
}
pub struct Real {
    pub plan: Plan,
    pub privileged: bool,
}
impl Real {
    fn path(&self, c: usize) -> Result<PathBuf> {
        #[cfg(test)]
        if c == 2 {
            if let Some(path) = sandbox::with(|s| s.helper.clone()) {
                return Ok(path);
            }
        }
        match c {
            0 => Ok(self.plan.cli.clone()),
            1 => Ok(self.plan.plugin.clone()),
            2 => Ok(PathBuf::from(HELPER)),
            _ => Err("invalid component".into()),
        }
    }
    fn user<T>(&self, action: impl FnOnce() -> Result<T>) -> Result<T> {
        #[cfg(test)]
        if sandbox::with(|_| ()).is_some() {
            return action();
        }
        if !self.privileged {
            return action();
        }
        // SAFETY: updater workers are single-threaded. No user code is executed in this scope.
        unsafe {
            if libc::setegid(self.plan.gid) != 0 || libc::seteuid(self.plan.uid) != 0 {
                return Err("cannot assume user identity".into());
            }
        }
        let result = action();
        // Failure to restore root terminates this worker; do not continue with ambiguous credentials.
        unsafe {
            if libc::seteuid(0) != 0 || libc::setegid(0) != 0 {
                std::process::abort();
            }
        }
        result
    }
    pub fn version(&self, component: usize) -> Result<String> {
        let mut command = Command::new(self.path(component)?);
        command
            .arg("--version")
            .env_clear()
            .env("PATH", "/usr/bin:/bin:/usr/sbin:/sbin");
        if component < 2 && self.privileged && self.must_drop_credentials() {
            command.uid(self.plan.uid).gid(self.plan.gid);
        }
        let bytes = transport::capture(command, 4096, Instant::now() + Duration::from_secs(5))?;
        let text = std::str::from_utf8(&bytes)?.trim();
        let version = text
            .strip_prefix("vpn-split ")
            .ok_or("unreadable installed version")?;
        semver::Version::parse(version)?;
        Ok(version.to_owned())
    }
    fn launch(&self, args: &[&str]) -> Result<()> {
        if !self.privileged {
            return Err("authorization required".into());
        }
        #[cfg(test)]
        if let Some(value) = sandbox::with(|s| s.launch(args)) {
            return value;
        }
        let mut cmd = Command::new("/bin/launchctl");
        cmd.args(args);
        transport::capture(cmd, 65536, Instant::now() + Duration::from_secs(15))?;
        Ok(())
    }
    pub fn preflight(&self, state: Service) -> Result<String> {
        if state == Service::Unknown {
            return Err("routing service state unknown; no installation changed".into());
        }
        self.user(|| {
            validate_user_path(&self.plan.cli, self.plan.uid)?;
            validate_user_path(&self.plan.plugin, self.plan.uid)
        })?;
        let current = self.version(0)?;
        if state != Service::Absent && self.version(2)? != current {
            return Err("CLI/helper versions differ; repair existing installation first".into());
        }
        Ok(current)
    }
    fn must_drop_credentials(&self) -> bool {
        #[cfg(test)]
        if sandbox::with(|_| ()).is_some() {
            return false;
        }
        true
    }
}
impl Backend for Real {
    fn service(&self) -> Result<Service> {
        detect()
    }
    fn read(&self, c: usize) -> Result<Vec<u8>> {
        let action = || read_regular(&self.path(c)?, MAX_BINARY);
        if c < 2 {
            self.user(action)
        } else {
            action()
        }
    }
    fn write(&self, c: usize, bytes: &[u8]) -> Result<()> {
        #[cfg(test)]
        if let Some(result) = sandbox::with(|s| s.before_write(c)) {
            result?;
        }
        if c == 2 && !self.privileged {
            return Err("authorization required".into());
        }
        let action = || transaction::atomic(&self.path(c)?, bytes, 0o755);
        if c < 2 {
            self.user(action)
        } else {
            action()
        }
    }
    fn stop(&self) -> Result<()> {
        if detect()? == Service::Stopped {
            return Ok(());
        }
        self.launch(&["bootout", SERVICE])?;
        let until = Instant::now() + Duration::from_secs(15);
        loop {
            match detect()? {
                Service::Stopped => return Ok(()),
                Service::Active | Service::Unknown if Instant::now() < until => {
                    std::thread::sleep(Duration::from_millis(100))
                }
                _ => return Err("service did not stop cleanly".into()),
            }
        }
    }
    fn start(&self) -> Result<()> {
        let result: Result<()> = (|| {
            self.launch(&["bootstrap", "system", PLIST])?;
            let until = Instant::now() + Duration::from_secs(15);
            loop {
                if detect()? == Service::Active {
                    return Ok(());
                }
                if Instant::now() >= until {
                    return Err(
                        "service restart readback failed: daemon did not become healthy".into(),
                    );
                }
                std::thread::sleep(Duration::from_millis(100));
            }
        })();
        if let Err(error) = result {
            // A loaded-but-crashing new job must be removed before the transaction restores old bytes.
            return match self.stop() {
                Ok(()) => Err(error),
                Err(stop) => Err(format!(
                    "{error}; unable to stop failed new service: {stop}; recovery retained"
                )
                .into()),
            };
        }
        Ok(())
    }
    fn verify(&self, files: &[Vec<u8>], state: Service) -> Result<()> {
        for (c, bytes) in files.iter().enumerate() {
            if self.read(c)? != *bytes {
                return Err("installed component content mismatch".into());
            }
        }
        let version = self.version(0)?;
        if state != Service::Absent && self.version(2)? != version {
            return Err("installed CLI/helper version mismatch".into());
        }
        if self.service()? != state {
            return Err("installed service state mismatch".into());
        }
        Ok(())
    }
}
#[cfg(test)]
#[path = "platform_sandbox.rs"]
pub(super) mod sandbox;
#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    #[test]
    fn ordinary_user_eperm_liveness_works_before_auth_and_after_install() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("pid");
        fs::write(&p, "42\n").unwrap();
        let uid = unsafe { libc::geteuid() };
        for _boundary in ["preflight", "independent readback"] {
            let pid = observed_pid(&p, uid, &|_| {
                Err(std::io::Error::from_raw_os_error(libc::EPERM))
            })
            .unwrap();
            assert!(known_launch_state(
                Some(0),
                "state = running\npid = 42\n",
                pid
            ));
        }
        assert_eq!(
            observed_pid(&p, uid, &|_| Err(std::io::Error::from_raw_os_error(
                libc::ESRCH
            )))
            .unwrap(),
            None
        );
        assert!(observed_pid(&p, uid + 1, &|_| Ok(())).is_err());
        fs::set_permissions(&p, fs::Permissions::from_mode(0o666)).unwrap();
        assert!(observed_pid(&p, uid, &|_| Ok(())).is_err());
        fs::remove_file(&p).unwrap();
        std::os::unix::fs::symlink("other", &p).unwrap();
        assert!(observed_pid(&p, uid, &|_| Ok(())).is_err());
    }
    #[test]
    fn loaded_but_crashing_or_unconfirmed_daemon_is_not_a_healthy_service() {
        assert!(known_launch_state(
            Some(0),
            "state = running\npid = 42\n",
            Some(42)
        ));
        assert!(known_launch_state(Some(113), "", None));
        for (code, text, pid) in [
            (Some(0), "state = waiting\npid = 42", Some(42)),
            (Some(0), "state = running\npid = 42", None),
            (Some(0), "state = running\npid = 41", Some(42)),
            (Some(113), "", Some(42)),
            (None, "", None),
        ] {
            assert!(!known_launch_state(code, text, pid));
        }
    }
    #[test]
    fn service_detection_distinguishes_absence_stopped_and_unknown() {
        assert_eq!(classify(false, false, false, Some(113)), Service::Absent);
        assert_eq!(classify(true, true, true, Some(113)), Service::Stopped);
        assert_eq!(classify(true, true, true, Some(0)), Service::Active);
        for tuple in [
            (false, true, true, Some(113)),
            (true, false, true, Some(0)),
            (true, true, false, Some(0)),
            (false, false, false, Some(0)),
            (true, true, true, None),
            (true, true, true, Some(1)),
        ] {
            assert_eq!(
                classify(tuple.0, tuple.1, tuple.2, tuple.3),
                Service::Unknown
            );
        }
    }
    #[test]
    fn user_path_validation_rejects_writable_ancestors_before_execution() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("vpn-split");
        fs::write(&file, "#!/bin/sh\n").unwrap();
        let uid = unsafe { libc::geteuid() };
        // Scratch ancestry is user-controlled and cannot be assumed safe for a different user.
        assert!(validate_user_path(&file, uid + 1).is_err());
        fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o777)).unwrap();
        assert!(validate_user_path(&file, uid).is_err());
        let link = dir.path().join("plugin");
        std::os::unix::fs::symlink(&file, &link).unwrap();
        assert!(validate_user_path(&link, uid).is_err());
    }
    #[test]
    fn staging_rejects_symlinks_world_writable_and_wrong_owner() {
        let dir = tempfile::tempdir().unwrap();
        let private = dir.path().join("private");
        let uid = unsafe { libc::geteuid() };
        private_dir(&private, uid).unwrap();
        assert!(private_dir(&private, uid + 1).is_err());
        fs::set_permissions(&private, fs::Permissions::from_mode(0o777)).unwrap();
        assert!(private_dir(&private, uid).is_err());
        let link = dir.path().join("link");
        std::os::unix::fs::symlink(&private, &link).unwrap();
        assert!(private_dir(&link, uid).is_err());
        assert!(immutable_root_path(&private).is_err());
        let target = dir.path().join("file");
        fs::write(&target, "safe").unwrap();
        let link = dir.path().join("file-link");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        assert!(read_regular(&link, 1024).is_err());
    }
}
