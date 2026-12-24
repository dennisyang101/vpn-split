use super::*;
use crate::update::platform::sandbox::{self, System};
use std::cell::Cell;

struct Harness {
    plan: Plan,
    system: Rc<System>,
    transaction: PathBuf,
    fetch: Box<Fetch<'static>>,
    confirmation: Cell<bool>,
    cancel_auth: Cell<bool>,
    damage_after_root_verify: Cell<bool>,
    reject_finalize: Cell<bool>,
    confirmations: RefCell<Vec<String>>,
    authorizations: Cell<usize>,
    finalized: Cell<usize>,
}
impl InstallSystem for Harness {
    fn plan(&self) -> Result<Plan> {
        Ok(self.plan.clone())
    }
    fn confirm(&self, version: &str) -> bool {
        self.confirmations.borrow_mut().push(version.into());
        self.confirmation.get()
    }
    fn fetch(&self) -> &Fetch<'_> {
        &*self.fetch
    }
    fn authorize(&self, selected: &Selection, plan: &Plan, digest: &str) -> Result<String> {
        self.authorizations.set(self.authorizations.get() + 1);
        if self.cancel_auth.get() {
            return Err("native authorization cancelled".into());
        }
        assert_eq!(plan.cli, self.plan.cli);
        let (_, binary, plugin, actual_digest) =
            staged_with(selected, &self.transaction, self.fetch())?;
        assert_eq!(actual_digest, digest);
        let backend = Real {
            plan: plan.clone(),
            privileged: true,
        };
        let id = prepare_system(
            &backend,
            &self.transaction,
            &self.system.pending,
            &[binary.clone(), plugin, binary],
        )?;
        // Privileged verification has succeeded. This is a real filesystem mismatch
        // observed only by the independent ordinary-user adapter that follows.
        if self.damage_after_root_verify.get() {
            transaction::atomic(&plan.plugin, b"damaged after root verification", 0o755)?;
        }
        Ok(id)
    }
    fn finalize(&self, id: &str) -> Result<()> {
        assert!(self.transaction.join("old-0").exists());
        assert_eq!(fs::read(&self.system.pending)?, id.as_bytes());
        if self.reject_finalize.get() {
            return Err("second native authorization cancelled; recovery retained".into());
        }
        complete_prepared(
            &Real {
                plan: self.plan.clone(),
                privileged: true,
            },
            &self.transaction,
            &self.system.pending,
            Some(id),
            self.plan.uid,
        )?;
        self.finalized.set(self.finalized.get() + 1);
        Ok(())
    }
}
impl Harness {
    fn new(base: &Path, service: Service) -> Self {
        let canonical = fs::canonicalize(base).unwrap();
        let base = canonical.as_path();
        let plan = Plan {
            uid: unsafe { libc::getuid() },
            gid: unsafe { libc::getgid() },
            cli: base.join("vpn-split"),
            plugin: base.join("vpn-split.1m.sh"),
        };
        let script = "#!/bin/sh\ncase $1 in --version) printf 'vpn-split 0.6.0\\n';; __update-plugin) printf '#!/bin/bash\\n# installed 0.6.0 plugin\\n';; *) exit 1;; esac\n";
        let (_, release, archive, checksum) = fixture(script);
        let requests = Rc::new(RefCell::new(Vec::new()));
        let calls = requests.clone();
        let fetch = Box::new(
            move |url: &str, _: bool, _: u64, _: Instant| -> Result<Vec<u8>> {
                calls.borrow_mut().push(url.to_owned());
                Ok(if url.ends_with("/latest") || url.ends_with("/42") {
                    release.clone()
                } else if url.ends_with(".sha256") {
                    checksum.clone()
                } else {
                    archive.clone()
                })
            },
        );
        let old = b"#!/bin/sh\nprintf 'vpn-split 0.5.0\\n'\n";
        transaction::atomic(&plan.cli, old, 0o755).unwrap();
        transaction::atomic(&plan.plugin, b"old plugin", 0o755).unwrap();
        let helper = base.join("helper");
        if service != Service::Absent {
            transaction::atomic(&helper, old, 0o755).unwrap();
        }
        let pid = base.join("pid");
        transaction::atomic(&pid, b"42\n", 0o644).unwrap();
        let transaction = base.join("root-transaction");
        platform::private_dir(&transaction, plan.uid).unwrap();
        let system = Rc::new(System {
            helper,
            pending: base.join("pending"),
            pid,
            state: Cell::new(service),
            failures: RefCell::new(Vec::new()),
            events: RefCell::new(Vec::new()),
        });
        Self {
            plan,
            system,
            transaction,
            fetch,
            confirmation: Cell::new(true),
            cancel_auth: Cell::new(false),
            damage_after_root_verify: Cell::new(false),
            reject_finalize: Cell::new(false),
            confirmations: RefCell::new(Vec::new()),
            authorizations: Cell::new(0),
            finalized: Cell::new(0),
        }
    }
    fn recover(&self) {
        complete_prepared(
            &Real {
                plan: self.plan.clone(),
                privileged: true,
            },
            &self.transaction,
            &self.system.pending,
            None,
            self.plan.uid,
        )
        .unwrap();
    }
}
#[test]
fn integrated_partial_crash_under_a_is_discovered_and_recovered_under_b() {
    let d = tempfile::tempdir().unwrap();
    let h = Harness::new(d.path(), Service::Absent);
    let _scope = sandbox::enter(h.system.clone());
    let a = d.path().join("config-a");
    let b = d.path().join("config-b");
    platform::private_dir(&a, h.plan.uid).unwrap();
    platform::private_dir(&b, h.plan.uid).unwrap();
    let mut sa = State::default();
    check_with(&mut sa, &a, h.fetch()).unwrap();
    let mut sb = State {
        selection: sa.selection.clone(),
        ..State::default()
    };
    h.system.failures.borrow_mut().push("interrupt1".into());
    assert!(
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| install_with(
            &a, &mut sa, &h
        )))
        .is_err()
    );
    assert_eq!(
        Real {
            plan: h.plan.clone(),
            privileged: false
        }
        .version(0)
        .unwrap(),
        "0.6.0"
    );
    assert_eq!(fs::read(&h.plan.plugin).unwrap(), b"old plugin");
    assert!(local_pending().unwrap());
    assert!(check_with(&mut State::default(), &b, &|_, _, _, _| panic!(
        "pending A must block B network"
    ))
    .is_err());
    install_with(&b, &mut sb, &h).unwrap();
    recover_local(&h.plan, &transaction_dir(&h.plan).unwrap()).unwrap();
    assert_eq!(
        Real {
            plan: h.plan.clone(),
            privileged: false
        }
        .version(0)
        .unwrap(),
        "0.6.0"
    );
    assert_eq!(
        fs::read(&h.plan.plugin).unwrap(),
        b"#!/bin/bash\n# installed 0.6.0 plugin\n"
    );
    assert!(!local_pending().unwrap());
}
#[test]
fn system_finalization_rejects_stale_acknowledgements_and_changed_bytes_or_state() {
    for problem in ["stale", "bytes", "state"] {
        let d = tempfile::tempdir().unwrap();
        let h = Harness::new(d.path(), Service::Active);
        let _scope = sandbox::enter(h.system.clone());
        let selected = parse_release(
            &(h.fetch())(&format!("{API}/42"), false, 1048576, Instant::now()).unwrap(),
        )
        .unwrap();
        let (_, binary, plugin, _) = staged_with(&selected, d.path(), h.fetch()).unwrap();
        let backend = Real {
            plan: h.plan.clone(),
            privileged: true,
        };
        let files = [binary.clone(), plugin, binary];
        let first = prepare_system(&backend, &h.transaction, &h.system.pending, &files).unwrap();
        h.recover();
        let second = prepare_system(&backend, &h.transaction, &h.system.pending, &files).unwrap();
        assert_ne!(first, second);
        match problem {
            "bytes" => transaction::atomic(&h.plan.plugin, b"changed", 0o755).unwrap(),
            "state" => h.system.state.set(Service::Stopped),
            _ => (),
        }
        let ack = if problem == "stale" { &first } else { &second };
        assert!(complete_prepared(
            &backend,
            &h.transaction,
            &h.system.pending,
            Some(ack),
            h.plan.uid
        )
        .is_err());
        assert!(h.system.pending.exists());
        for name in ["journal.json", "old-0", "old-1", "old-2"] {
            assert!(h.transaction.join(name).exists());
        }
        h.recover();
        assert_eq!(backend.version(0).unwrap(), "0.5.0");
        assert_eq!(backend.service().unwrap(), Service::Active);
    }
}
#[test]
fn integrated_check_confirm_install_reads_real_cli_plugin_helper_and_preserves_configuration() {
    for service in [Service::Absent, Service::Stopped, Service::Active] {
        let d = tempfile::tempdir().unwrap();
        let h = Harness::new(d.path(), service);
        let _scope = sandbox::enter(h.system.clone());
        let config = d.path().join("config");
        platform::private_dir(&config, h.plan.uid).unwrap();
        for (name, data) in [
            ("hosts.txt", "retained.example\n"),
            ("provider.conf", "scutil\nOffice VPN\n"),
            ("mode", "global\n"),
        ] {
            fs::write(config.join(name), data).unwrap();
        }
        let before: Vec<_> = ["hosts.txt", "provider.conf", "mode"]
            .map(|n| fs::read(config.join(n)).unwrap())
            .into();
        let mut state = State::default();
        check_with(&mut state, &config, h.fetch()).unwrap();
        assert_eq!(state.selection.as_ref().unwrap().release_id, 42);
        let result = install_with(&config, &mut state, &h).unwrap();
        assert!(result.contains("已安裝 0.6.0"));
        assert_eq!(*h.confirmations.borrow(), ["0.6.0"]);
        let user = Real {
            plan: h.plan.clone(),
            privileged: false,
        };
        assert_eq!(user.version(0).unwrap(), "0.6.0");
        assert_eq!(
            user.read(1).unwrap(),
            b"#!/bin/bash\n# installed 0.6.0 plugin\n"
        );
        assert_eq!(user.service().unwrap(), service);
        if service == Service::Absent {
            assert!(
                !h.system.helper.exists(),
                "must not implicitly install a service"
            );
            assert_eq!(h.authorizations.get(), 0);
            assert!(!journal_present(&transaction_dir(&h.plan).unwrap()).unwrap());
        } else {
            assert_eq!(user.version(2).unwrap(), "0.6.0");
            assert_eq!(h.authorizations.get(), 1);
            assert_eq!(h.finalized.get(), 1);
            assert!(!h.system.pending.exists());
            assert!(!journal_present(&h.transaction).unwrap());
        }
        assert_eq!(
            *h.system.events.borrow(),
            if service == Service::Active {
                vec!["stop", "start"]
            } else {
                vec![]
            }
        );
        let after: Vec<_> = ["hosts.txt", "provider.conf", "mode"]
            .map(|n| fs::read(config.join(n)).unwrap())
            .into();
        assert_eq!(before, after);
    }
}
#[test]
fn integrated_final_user_readback_failure_retains_complete_offline_recovery() {
    for service in [Service::Stopped, Service::Active] {
        let d = tempfile::tempdir().unwrap();
        let h = Harness::new(d.path(), service);
        let _scope = sandbox::enter(h.system.clone());
        let old = [
            fs::read(&h.plan.cli).unwrap(),
            fs::read(&h.plan.plugin).unwrap(),
            fs::read(&h.system.helper).unwrap(),
        ];
        let mut state = State::default();
        check_with(&mut state, d.path(), h.fetch()).unwrap();
        h.damage_after_root_verify.set(true);
        let error = install_with(d.path(), &mut state, &h)
            .unwrap_err()
            .to_string();
        assert!(error.contains("COMPLETE recovery data retained"), "{error}");
        assert!(state.recovery_required);
        assert_eq!(h.finalized.get(), 0);
        for n in ["journal.json", "old-0", "old-1", "old-2", "plan.json"] {
            assert!(h.transaction.join(n).exists(), "{n}");
        }
        assert!(
            check_with(&mut State::default(), d.path(), &|_, _, _, _| panic!(
                "pending must block network"
            ))
            .is_err()
        );
        h.recover();
        assert_eq!(
            [
                fs::read(&h.plan.cli).unwrap(),
                fs::read(&h.plan.plugin).unwrap(),
                fs::read(&h.system.helper).unwrap()
            ],
            old
        );
        assert_eq!(platform::detect().unwrap(), service);
    }
}
#[test]
fn integrated_unknown_cancel_stop_restart_and_finalize_failures_never_claim_success() {
    for failure in [
        "unknown",
        "confirm",
        "authorize",
        "stop",
        "start",
        "finalize",
    ] {
        let d = tempfile::tempdir().unwrap();
        let service = if failure == "unknown" {
            Service::Unknown
        } else {
            Service::Active
        };
        let h = Harness::new(d.path(), service);
        let _scope = sandbox::enter(h.system.clone());
        let old = [
            fs::read(&h.plan.cli).unwrap(),
            fs::read(&h.plan.plugin).unwrap(),
            fs::read(&h.system.helper).unwrap(),
        ];
        let mut state = State::default();
        check_with(&mut state, d.path(), h.fetch()).unwrap();
        match failure {
            "confirm" => h.confirmation.set(false),
            "authorize" => h.cancel_auth.set(true),
            "finalize" => h.reject_finalize.set(true),
            "stop" | "start" => h.system.failures.borrow_mut().push(failure.into()),
            _ => (),
        }
        let result = install_with(d.path(), &mut state, &h);
        if failure == "confirm" {
            assert!(result.unwrap().starts_with("已取消"));
        } else {
            assert!(result.is_err(), "{failure}");
        }
        if failure == "finalize" {
            assert!(journal_present(&h.transaction).unwrap());
            h.recover();
        }
        assert_eq!(
            [
                fs::read(&h.plan.cli).unwrap(),
                fs::read(&h.plan.plugin).unwrap(),
                fs::read(&h.system.helper).unwrap()
            ],
            old,
            "{failure}"
        );
        assert_eq!(h.system.state.get(), service);
        assert_eq!(h.finalized.get(), 0);
        if matches!(failure, "unknown" | "confirm") {
            assert_eq!(h.authorizations.get(), 0);
        }
    }
}
