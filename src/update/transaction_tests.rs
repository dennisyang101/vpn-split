use super::*;
use std::cell::RefCell;
struct Fake {
    files: RefCell<Vec<Vec<u8>>>,
    state: RefCell<Service>,
    fail: RefCell<Vec<String>>,
}
impl Fake {
    fn new(state: Service) -> Self {
        Self {
            files: RefCell::new(vec![
                b"old-cli".to_vec(),
                b"old-plugin".to_vec(),
                b"old-helper".to_vec(),
            ]),
            state: RefCell::new(state),
            fail: RefCell::new(Vec::new()),
        }
    }
    fn hit(&self, action: &str) -> Result<()> {
        if self.fail.borrow().first().is_some_and(|s| s == action) {
            self.fail.borrow_mut().remove(0);
            Err(format!("injected {action}").into())
        } else {
            Ok(())
        }
    }
}
impl Backend for Fake {
    fn service(&self) -> Result<Service> {
        Ok(*self.state.borrow())
    }
    fn read(&self, c: usize) -> Result<Vec<u8>> {
        Ok(self.files.borrow()[c].clone())
    }
    fn write(&self, c: usize, bytes: &[u8]) -> Result<()> {
        self.hit(&format!("write{c}"))?;
        self.files.borrow_mut()[c] = bytes.to_vec();
        Ok(())
    }
    fn stop(&self) -> Result<()> {
        self.hit("stop")?;
        *self.state.borrow_mut() = Service::Stopped;
        Ok(())
    }
    fn start(&self) -> Result<()> {
        self.hit("start")?;
        *self.state.borrow_mut() = Service::Active;
        Ok(())
    }
    fn verify(&self, files: &[Vec<u8>], state: Service) -> Result<()> {
        self.hit("verify")?;
        if self.files.borrow()[..files.len()] != *files || *self.state.borrow() != state {
            return Err("readback mismatch".into());
        }
        Ok(())
    }
}
struct Disk {
    paths: Vec<std::path::PathBuf>,
    state: std::cell::Cell<Service>,
    crash_at: std::cell::Cell<Option<usize>>,
}
impl Backend for Disk {
    fn service(&self) -> Result<Service> {
        Ok(self.state.get())
    }
    fn read(&self, c: usize) -> Result<Vec<u8>> {
        Ok(fs::read(&self.paths[c])?)
    }
    fn write(&self, c: usize, bytes: &[u8]) -> Result<()> {
        if self.crash_at.get() == Some(c) {
            self.crash_at.set(None);
            panic!("simulated process interruption");
        }
        atomic(&self.paths[c], bytes, 0o755)
    }
    fn stop(&self) -> Result<()> {
        self.state.set(Service::Stopped);
        Ok(())
    }
    fn start(&self) -> Result<()> {
        self.state.set(Service::Active);
        Ok(())
    }
    fn verify(&self, files: &[Vec<u8>], state: Service) -> Result<()> {
        for (i, bytes) in files.iter().enumerate() {
            if self.read(i)? != *bytes {
                return Err("disk readback mismatch".into());
            }
        }
        if self.state.get() != state {
            return Err("service state mismatch".into());
        }
        Ok(())
    }
}
#[test]
fn interrupted_disk_transaction_recovers_from_durable_backups_without_configuration_changes() {
    let dir = tempfile::tempdir().unwrap();
    let txn = dir.path().join("transaction");
    fs::create_dir(&txn).unwrap();
    let paths: Vec<_> = ["cli", "plugin", "helper"]
        .iter()
        .map(|n| dir.path().join(n))
        .collect();
    let old = vec![
        b"old-cli".to_vec(),
        b"old-plugin".to_vec(),
        b"old-helper".to_vec(),
    ];
    for (p, b) in paths.iter().zip(&old) {
        fs::write(p, b).unwrap();
    }
    let config = dir.path().join("hosts.txt");
    fs::write(&config, "retained.example\n").unwrap();
    let backend = Disk {
        paths: paths.clone(),
        state: std::cell::Cell::new(Service::Active),
        crash_at: std::cell::Cell::new(Some(1)),
    };
    assert!(
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| install(
            &backend,
            &txn,
            &new_files(Service::Active)
        )))
        .is_err()
    );
    assert!(txn.join("journal.json").exists());
    assert_eq!(fs::read(&paths[0]).unwrap(), b"new-cli");
    // A new adapter models a restarted updater. Recovery uses only durable data.
    let restarted = Disk {
        paths,
        state: std::cell::Cell::new(Service::Stopped),
        crash_at: std::cell::Cell::new(None),
    };
    recover(&restarted, &txn).unwrap();
    restarted.verify(&old, Service::Active).unwrap();
    assert_eq!(fs::read_to_string(config).unwrap(), "retained.example\n");
    assert!(!txn.join("journal.json").exists());
}
#[test]
fn corrupt_recovery_backup_is_retained_and_never_reported_as_success() {
    let dir = tempfile::tempdir().unwrap();
    let backend = Fake::new(Service::Active);
    *backend.fail.borrow_mut() = vec!["write1".into(), "write0".into()];
    assert!(install(&backend, dir.path(), &new_files(Service::Active)).is_err());
    fs::write(dir.path().join("old-0"), "corrupted").unwrap();
    let error = recover(&backend, dir.path()).unwrap_err().to_string();
    assert!(error.contains("corrupt"));
    assert!(dir.path().join("journal.json").exists());
}
fn new_files(service: Service) -> Vec<Vec<u8>> {
    let mut f = vec![b"new-cli".to_vec(), b"new-plugin".to_vec()];
    if service != Service::Absent {
        f.push(b"new-helper".to_vec());
    }
    f
}
#[test]
fn complete_transaction_preserves_absent_stopped_and_active_service_semantics() {
    for state in [Service::Absent, Service::Stopped, Service::Active] {
        let dir = tempfile::tempdir().unwrap();
        let backend = Fake::new(state);
        let files = new_files(state);
        let id = install(&backend, dir.path(), &files).unwrap();
        backend.verify(&files, state).unwrap();
        finalize(&backend, dir.path(), &id).unwrap();
        assert!(!dir.path().join("journal.json").exists());
    }
}
#[test]
fn stop_write_restart_and_validation_failures_restore_all_components() {
    for failure in ["stop", "write0", "write1", "write2", "start", "verify"] {
        let dir = tempfile::tempdir().unwrap();
        let backend = Fake::new(Service::Active);
        let old = backend.files.borrow().clone();
        *backend.fail.borrow_mut() = vec![failure.into()];
        assert!(
            install(&backend, dir.path(), &new_files(Service::Active)).is_err(),
            "{failure}"
        );
        backend.verify(&old, Service::Active).unwrap();
        assert!(!dir.path().join("journal.json").exists());
    }
}
#[test]
fn interrupted_and_failed_rollback_retains_recovery_and_blocks_success() {
    let dir = tempfile::tempdir().unwrap();
    let backend = Fake::new(Service::Active);
    let old = backend.files.borrow().clone();
    *backend.fail.borrow_mut() = vec!["write1".into(), "write0".into()];
    let error = install(&backend, dir.path(), &new_files(Service::Active))
        .unwrap_err()
        .to_string();
    assert!(error.contains("recovery"), "{error}");
    assert!(dir.path().join("journal.json").exists());
    recover(&backend, dir.path()).unwrap();
    backend.verify(&old, Service::Active).unwrap();
}
#[test]
fn unknown_service_fails_before_writing_a_journal_or_component() {
    let dir = tempfile::tempdir().unwrap();
    let backend = Fake::new(Service::Unknown);
    let old = backend.files.borrow().clone();
    assert!(install(&backend, dir.path(), &new_files(Service::Active)).is_err());
    assert_eq!(*backend.files.borrow(), old);
    assert!(!dir.path().join("journal.json").exists());
}

#[test]
fn privileged_verification_does_not_discard_independent_readback_recovery() {
    let dir = tempfile::tempdir().unwrap();
    let b = Fake::new(Service::Active);
    let old = b.files.borrow().clone();
    install(&b, dir.path(), &new_files(Service::Active)).unwrap();
    assert!(
        dir.path().join("journal.json").exists(),
        "must retain rollback until independent acknowledgement"
    );
    recover(&b, dir.path()).unwrap();
    b.verify(&old, Service::Active).unwrap();
}

#[test]
fn recovery_rejects_nonregular_oversized_and_untrusted_inputs_without_losing_data() {
    use std::os::unix::fs::PermissionsExt;
    for name in ["journal.json", "old-0"] {
        for problem in ["fifo", "symlink", "oversize", "permissions", "corrupt"] {
            let dir = tempfile::tempdir().unwrap();
            let b = Fake::new(Service::Active);
            *b.fail.borrow_mut() = vec!["write1".into(), "write0".into()];
            assert!(install(&b, dir.path(), &new_files(Service::Active)).is_err());
            let path = dir.path().join(name);
            let original = fs::read(&path).unwrap();
            fs::remove_file(&path).unwrap();
            match problem {
                "fifo" => {
                    use std::os::unix::ffi::OsStrExt;
                    let c = std::ffi::CString::new(path.as_os_str().as_bytes()).unwrap();
                    assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
                }
                "symlink" => {
                    let target = dir.path().join("target");
                    atomic(&target, &original, 0o600).unwrap();
                    std::os::unix::fs::symlink(target, &path).unwrap();
                }
                "oversize" => {
                    let f = fs::File::create(&path).unwrap();
                    f.set_permissions(fs::Permissions::from_mode(0o600))
                        .unwrap();
                    f.set_len(if name == "journal.json" {
                        4097
                    } else {
                        super::super::MAX_BINARY + 1
                    })
                    .unwrap();
                }
                "permissions" => atomic(&path, &original, 0o666).unwrap(),
                "corrupt" => atomic(&path, b"corrupt", 0o600).unwrap(),
                _ => unreachable!(),
            }
            let before = b.files.borrow().clone();
            let start = std::time::Instant::now();
            assert!(recover(&b, dir.path()).is_err(), "{name} {problem}");
            assert!(start.elapsed() < std::time::Duration::from_secs(1));
            assert_eq!(*b.files.borrow(), before);
            assert!(fs::symlink_metadata(&path).is_ok());
            assert!(dir.path().join("journal.json").exists());
        }
    }
}

#[test]
fn recovery_rejects_symlink_backup_without_mutation() {
    let dir = tempfile::tempdir().unwrap();
    let b = Fake::new(Service::Active);
    *b.fail.borrow_mut() = vec!["write1".into(), "write0".into()];
    assert!(install(&b, dir.path(), &new_files(Service::Active)).is_err());
    let backup = dir.path().join("old-0");
    fs::rename(&backup, dir.path().join("target")).unwrap();
    std::os::unix::fs::symlink(dir.path().join("target"), &backup).unwrap();
    let before = b.files.borrow().clone();
    assert!(
        recover(&b, dir.path()).is_err(),
        "must not follow recovery symlinks"
    );
    assert_eq!(*b.files.borrow(), before);
    assert!(dir.path().join("journal.json").exists());
}
