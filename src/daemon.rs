//! Root routing daemon: one thread owns every route change; the DNS forwarder runs in-process
//! and hands learned wildcard IPs to it over a channel.

use crate::config::{self, Mode, Paths};
use crate::dns::server::{self, Forwarder, Learn};
use crate::dns::upstream::{self, Upstreams};
use crate::journal;
use crate::routes;
use crate::sys::Sys;
use crate::txn;
use std::fs;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender};
use std::sync::Arc;
use std::time::{Duration, Instant};

pub const DNS_PORT: u16 = 53535;
pub const RESOLVER_DIR: &str = "/etc/resolver";
const RESOLVER_MARK: &str = "# managed by vpn-split";
const TICK: Duration = Duration::from_secs(5);

pub static STOP: AtomicBool = AtomicBool::new(false);

extern "C" fn on_signal(_: libc::c_int) {
    STOP.store(true, Ordering::SeqCst);
}

fn install_signal_handlers() {
    for sig in [libc::SIGINT, libc::SIGTERM, libc::SIGHUP] {
        // SAFETY: the handler only stores to an atomic, which is async-signal-safe.
        unsafe { libc::signal(sig, on_signal as *const () as libc::sighandler_t) };
    }
}

fn resolver_owned(path: &Path) -> bool {
    let is_file = fs::symlink_metadata(path).is_ok_and(|m| m.is_file());
    is_file && fs::read_to_string(path).is_ok_and(|t| t.lines().next() == Some(RESOLVER_MARK))
}

/// Points each wildcard suffix at the forwarder. Only files carrying the mark are ever touched.
pub fn sync_resolvers(dir: &Path, suffixes: &[String], port: u16) -> bool {
    let content = format!("{RESOLVER_MARK}\nnameserver 127.0.0.1\nport {port}\n");
    let mut changed = false;
    for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if resolver_owned(&entry.path()) && !suffixes.contains(&name) {
            changed |= fs::remove_file(entry.path()).is_ok();
        }
    }
    for suffix in suffixes {
        let file = dir.join(suffix);
        if fs::symlink_metadata(&file).is_ok() {
            if !resolver_owned(&file) {
                eprintln!(
                    "vpn-split: 已有其他 DNS 設定：{}，略過 *.{suffix}",
                    file.display()
                );
                continue;
            }
            if fs::read_to_string(&file).is_ok_and(|t| t == content) {
                continue;
            }
        }
        changed |= fs::create_dir_all(dir)
            .and_then(|_| fs::write(&file, &content))
            .is_ok();
    }
    changed
}

fn flush_dns(sys: &dyn Sys) {
    let _ = sys.run("dscacheutil", &["-flushcache"]);
    let _ = sys.run("killall", &["-HUP", "mDNSResponder"]);
}

/// The forwarder is bound once, on first need; resolver files exist only while it listens.
pub struct DnsService {
    port: u16,
    resolver_dir: PathBuf,
    learned: PathBuf,
    to_router: Sender<Learn>,
    fwd: Option<Arc<Forwarder>>,
}

impl DnsService {
    pub fn new(
        port: u16,
        resolver_dir: PathBuf,
        learned: PathBuf,
        to_router: Sender<Learn>,
    ) -> Self {
        DnsService {
            port,
            resolver_dir,
            learned,
            to_router,
            fwd: None,
        }
    }

    fn start(&mut self) -> Result<(), String> {
        let (udp, tcp) =
            server::bind(self.port).map_err(|e| format!("萬用網域 DNS 轉送器無法啟動：{e}"))?;
        let mut fwd = Forwarder::new(
            self.learned.clone(),
            Upstreams::system(),
            Box::new(upstream::exchange),
            self.to_router.clone(),
        );
        fwd.port = self.port;
        let fwd = Arc::new(fwd);
        server::spawn(fwd.clone(), udp, tcp);
        self.fwd = Some(fwd);
        Ok(())
    }

    pub fn sync(&mut self, sys: &dyn Sys, suffixes: &[String]) -> Result<(), String> {
        let started = if suffixes.is_empty() || self.fwd.is_some() {
            Ok(())
        } else {
            self.start()
        };
        let active: &[String] = if started.is_ok() { suffixes } else { &[] };
        if let Some(fwd) = &self.fwd {
            fwd.set_suffixes(active.to_vec());
        }
        if sync_resolvers(&self.resolver_dir, active, self.port) {
            flush_dns(sys);
        }
        started
    }

    fn set_split_applied(&self, on: bool) {
        if let Some(fwd) = &self.fwd {
            fwd.set_split_applied(on);
        }
    }

    fn clear(&mut self, sys: &dyn Sys) {
        if sync_resolvers(&self.resolver_dir, &[], self.port) {
            flush_dns(sys);
        }
    }
}

pub fn acquire_lock(run_dir: &Path) -> Result<(), String> {
    let lock = run_dir.join("lock");
    let pid_file = lock.join("pid");
    if fs::create_dir(&lock).is_err() {
        let sane = fs::symlink_metadata(&lock).is_ok_and(|m| m.is_dir())
            && fs::symlink_metadata(&pid_file).is_ok_and(|m| m.is_file());
        let pid = fs::read_to_string(&pid_file)
            .ok()
            .and_then(|s| s.trim().parse::<i32>().ok());
        if !sane || pid.is_none_or(process_alive) {
            return Err("daemon 已在執行或鎖定狀態不明".into());
        }
        let _ = fs::remove_file(&pid_file);
        fs::remove_dir(&lock)
            .and_then(|_| fs::create_dir(&lock))
            .map_err(|e| e.to_string())?;
    }
    fs::write(&pid_file, format!("{}\n", std::process::id())).map_err(|e| e.to_string())
}

pub fn release_lock(run_dir: &Path) {
    let _ = fs::remove_file(run_dir.join("lock/pid"));
    let _ = fs::remove_dir(run_dir.join("lock"));
}

fn process_alive(pid: i32) -> bool {
    // SAFETY: signal 0 only checks for existence/permission.
    pid > 0 && unsafe { libc::kill(pid, 0) } == 0
}

/// True when the lock names a live process (root can always signal it).
pub fn daemon_running(run_dir: &Path) -> bool {
    fs::read_to_string(run_dir.join("lock/pid"))
        .ok()
        .and_then(|s| s.trim().parse::<i32>().ok())
        .is_some_and(process_alive)
}

pub fn secure_run_dir(run_dir: &Path) -> Result<(), String> {
    if fs::symlink_metadata(run_dir).is_ok_and(|m| m.file_type().is_symlink()) {
        return Err("狀態資料夾不可為符號連結".into());
    }
    if !run_dir.exists() {
        fs::create_dir(run_dir)
            .and_then(|_| fs::set_permissions(run_dir, fs::Permissions::from_mode(0o755)))
            .map_err(|e| e.to_string())?;
    }
    let meta = fs::symlink_metadata(run_dir).map_err(|e| e.to_string())?;
    if !meta.is_dir() || meta.uid() != 0 || meta.mode() & 0o7777 != 0o755 {
        return Err("狀態資料夾必須為 root 擁有且權限 755".into());
    }
    for name in [
        "state",
        "state.new",
        "state.restored",
        "state.applied",
        "learned",
        "lock",
    ] {
        let path = run_dir.join(name);
        if fs::symlink_metadata(&path).is_ok_and(|m| m.file_type().is_symlink()) {
            return Err("狀態資料夾不可為符號連結".into());
        }
    }
    let state_ok = fs::metadata(run_dir.join("state")).map_or(true, |m| m.uid() == 0);
    if state_ok {
        Ok(())
    } else {
        Err("路由狀態檔擁有者不符".into())
    }
}

pub struct Daemon {
    pub p: Paths,
    uid: u32,
    dns: DnsService,
    rx: Receiver<Learn>,
}

impl Daemon {
    pub fn new(p: Paths, uid: u32, dns: DnsService, rx: Receiver<Learn>) -> Self {
        Daemon { p, uid, dns, rx }
    }

    /// One pass of the control loop. Err means routes may be unsafe: exit and let launchd restart us.
    pub fn tick(&mut self, sys: &dyn Sys) -> Result<(), String> {
        config::secure_config(&self.p, self.uid)?;
        let entries = config::entries(&self.p);
        let suffixes: Vec<String> = entries
            .as_ref()
            .map(|e| {
                e.iter()
                    .filter_map(|s| s.strip_prefix("*."))
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default();
        if let Err(e) = entries
            .as_ref()
            .map_err(String::clone)
            .and_then(|_| self.dns.sync(sys, &suffixes))
        {
            eprintln!("vpn-split: {e}；萬用網域設定未套用");
        }
        match routes::tunnel(sys, journal::journaled_hop(&self.p)) {
            Ok(hop) if config::mode(&self.p)? == Mode::Split => {
                let learned =
                    journal::learned_targets(&self.p, entries.as_deref().unwrap_or_default());
                if let Err(e) = txn::apply_split(sys, &self.p, &hop, &learned) {
                    eprintln!("vpn-split: {e}");
                    eprintln!("vpn-split: 分流未套用，5 秒後重試");
                }
            }
            Ok(_) => txn::restore_routes(sys, &self.p)?,
            Err(_) => {
                txn::restore_routes(sys, &self.p)?;
                let _ = fs::remove_file(&self.p.state);
            }
        }
        let applied = journal::read(&self.p.state)
            .ok()
            .flatten()
            .is_some_and(|s| s.get("applied") == Some("split"));
        self.dns.set_split_applied(applied);
        Ok(())
    }

    /// Sleeps up to `limit`, returning early with the acks of any learned-IP messages or on STOP.
    pub fn wait(&self, limit: Duration) -> Vec<Sender<()>> {
        let deadline = Instant::now() + limit;
        loop {
            let slice = deadline
                .saturating_duration_since(Instant::now())
                .min(Duration::from_millis(250));
            match self.rx.recv_timeout(slice) {
                Ok(first) => {
                    let mut acks = vec![first.ack];
                    acks.extend(self.rx.try_iter().map(|l| l.ack));
                    return acks;
                }
                Err(RecvTimeoutError::Disconnected) => return Vec::new(),
                Err(RecvTimeoutError::Timeout) => {
                    if STOP.load(Ordering::SeqCst) || Instant::now() >= deadline {
                        return Vec::new();
                    }
                }
            }
        }
    }

    /// One control-loop pass. Only Learns queued before the tick starts are acked after it;
    /// one arriving mid-tick may postdate the tick's read of the learned file.
    pub fn cycle(&mut self, sys: &dyn Sys, mut acks: Vec<Sender<()>>) -> Result<(), String> {
        acks.extend(self.wait(Duration::ZERO));
        let result = self.tick(sys);
        Self::ack(acks);
        result
    }

    pub fn ack(acks: Vec<Sender<()>>) {
        for ack in acks {
            let _ = ack.send(());
        }
    }

    fn cleanup(&mut self, sys: &dyn Sys) -> Result<(), String> {
        self.dns.clear(sys);
        txn::restore_routes(sys, &self.p)?;
        release_lock(&self.p.run_dir);
        Ok(())
    }
}

/// `vpn-split daemon`, run by launchd as root.
pub fn run(sys: &dyn Sys, p: Paths) -> Result<(), String> {
    if !p.is_root {
        return Err("daemon 需要 root".into());
    }
    // Resolver files left by a killed daemon point at a dead forwarder; drop them before any early return.
    sync_resolvers(Path::new(RESOLVER_DIR), &[], DNS_PORT);
    secure_run_dir(&p.run_dir)?;
    let uid = p.trusted_uid.ok_or("缺少受信任的設定擁有者 UID")?;
    config::secure_config(&p, uid)?;
    acquire_lock(&p.run_dir)?;
    install_signal_handlers();
    let (tx, rx) = std::sync::mpsc::channel();
    let dns = DnsService::new(DNS_PORT, PathBuf::from(RESOLVER_DIR), p.learned.clone(), tx);
    let mut daemon = Daemon::new(p, uid, dns, rx);
    let result = control_loop(sys, &mut daemon);
    let cleaned = daemon.cleanup(sys);
    result.and(cleaned)
}

fn control_loop(sys: &dyn Sys, daemon: &mut Daemon) -> Result<(), String> {
    // Recover an interrupted transaction before accepting a new plan.
    let pending =
        journal::read(&daemon.p.state)?.is_some_and(|s| s.get("applied") == Some("pending"));
    if pending {
        txn::restore_routes(sys, &daemon.p)?;
    }
    let mut acks = Vec::new();
    while !STOP.load(Ordering::SeqCst) {
        daemon.cycle(sys, std::mem::take(&mut acks))?;
        acks = daemon.wait(TICK);
    }
    Ok(())
}

/// `vpn-split restore`: manual recovery while the service is stopped.
pub fn restore(sys: &dyn Sys, p: &Paths) -> Result<(), String> {
    if !p.is_root {
        return Err("restore 需要 root".into());
    }
    secure_run_dir(&p.run_dir)?;
    if daemon_running(&p.run_dir) {
        return Err("請先停止路由服務，再執行復原".into());
    }
    if sync_resolvers(Path::new(RESOLVER_DIR), &[], DNS_PORT) {
        flush_dns(sys);
    }
    txn::restore_routes(sys, p)
}

#[cfg(test)]
#[path = "daemon_tests.rs"]
mod tests;
