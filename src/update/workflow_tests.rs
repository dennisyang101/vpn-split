use super::super::{Asset, ASSET, CHECKSUM};
use super::*;
use serde_json::json;
use std::{cell::RefCell, io::Write, rc::Rc};
#[path = "workflow_integration_tests.rs"]
mod integration;
fn fixture(script: &str) -> (Selection, Vec<u8>, Vec<u8>, Vec<u8>) {
    let mut tar = tar::Builder::new(Vec::new());
    let mut h = tar::Header::new_gnu();
    h.set_size(script.len() as u64);
    h.set_mode(0o755);
    h.set_cksum();
    tar.append_data(&mut h, "vpn-split", script.as_bytes())
        .unwrap();
    let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    gz.write_all(&tar.into_inner().unwrap()).unwrap();
    let archive = gz.finish().unwrap();
    let checksum = format!("{:x}  {ASSET}\n", sha2::Sha256::digest(&archive)).into_bytes();
    let asset = |name: &str, id, size| Asset {
        id,
        name: name.into(),
        size,
        browser_download_url: super::super::asset_url("0.6.0", name),
    };
    let selected = Selection {
        version: semver::Version::parse("0.6.0").unwrap(),
        release_id: 42,
        archive: asset(ASSET, 7, archive.len() as u64),
        checksum: asset(CHECKSUM, 8, checksum.len() as u64),
    };
    let release=serde_json::to_vec(&json!({"id":42,"tag_name":"v0.6.0","draft":false,"prerelease":false,"assets":[selected.archive,selected.checksum]})).unwrap();
    (selected, release, archive, checksum)
}
#[test]
fn explicit_checks_record_attempt_time_and_current_new_ahead_errors() {
    for (version, status) in [
        ("0.6.0", "new"),
        (env!("CARGO_PKG_VERSION"), "current"),
        ("0.4.9", "ahead"),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let mut state = State::default();
        let (_, release, _, _) = fixture("fake");
        let mut value: serde_json::Value = serde_json::from_slice(&release).unwrap();
        value["tag_name"] = json!(format!("v{version}"));
        for (i, name) in [ASSET, CHECKSUM].iter().enumerate() {
            value["assets"][i]["browser_download_url"] =
                json!(super::super::asset_url(version, name));
        }
        let bytes = serde_json::to_vec(&value).unwrap();
        let fetch = move |url: &str, asset: bool, limit: u64, _: Instant| -> Result<Vec<u8>> {
            assert!(url.ends_with("/latest"));
            assert!(!asset);
            assert_eq!(limit, 1_048_576);
            Ok(bytes.clone())
        };
        check_with(&mut state, dir.path(), &fetch).unwrap();
        assert_eq!(state.status, status);
        assert!(state.checked_at > 0);
        assert_eq!(state.selection.is_some(), status == "new");
    }
    for malformed in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let mut state = State::default();
        let fetch = move |_: &str, _: bool, _: u64, _: Instant| -> Result<Vec<u8>> {
            if malformed {
                Ok(b"{broken".to_vec())
            } else {
                Err("offline / timeout / rate limit".into())
            }
        };
        assert!(check_with(&mut state, dir.path(), &fetch).is_err());
        assert!(state.checked_at > 0);
        assert!(state.selection.is_none());
    }
}
#[test]
fn pending_recovery_blocks_checks_without_contacting_network() {
    let dir = tempfile::tempdir().unwrap();
    let mut state = State {
        recovery_required: true,
        ..State::default()
    };
    let fetch = |_: &str, _: bool, _: u64, _: Instant| -> Result<Vec<u8>> {
        panic!("must not contact GitHub before recovery")
    };
    assert!(check_with(&mut state, dir.path(), &fetch).is_err());
    assert_eq!(state.checked_at, 0);
}
#[test]
fn stage_pins_release_identity_and_never_resolves_latest() {
    let dir = tempfile::tempdir().unwrap();
    let script="#!/bin/sh\ncase $1 in --version) printf 'vpn-split 0.6.0\\n';; __update-plugin) printf '#!/bin/bash\\n# plugin\\n';; *) exit 1;; esac\n";
    let (selected, release, archive, checksum) = fixture(script);
    let requests = Rc::new(RefCell::new(Vec::new()));
    let calls = requests.clone();
    let fetch = move |url: &str, _: bool, _: u64, _: Instant| -> Result<Vec<u8>> {
        calls.borrow_mut().push(url.to_owned());
        Ok(if url.ends_with("/42") {
            release.clone()
        } else if url.ends_with(".sha256") {
            checksum.clone()
        } else {
            archive.clone()
        })
    };
    let (_stage, binary, plugin, _digest) = staged_with(&selected, dir.path(), &fetch).unwrap();
    assert_eq!(binary, script.as_bytes());
    assert_eq!(plugin, b"#!/bin/bash\n# plugin\n");
    assert_eq!(requests.borrow().len(), 3);
    assert!(requests.borrow().iter().all(|s| !s.contains("latest")));
}
#[test]
fn changed_assets_and_checksums_are_rejected_before_execution() {
    for problem in ["identity", "checksum", "size"] {
        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join("executed");
        let script = format!(
            "#!/bin/sh\ntouch '{}'\nprintf 'vpn-split 0.6.0\\n'\n",
            marker.display()
        );
        let (mut selected, mut release, archive, mut checksum) = fixture(&script);
        match problem {
            "identity" => {
                let mut v: serde_json::Value = serde_json::from_slice(&release).unwrap();
                v["assets"][0]["id"] = json!(99);
                release = serde_json::to_vec(&v).unwrap();
            }
            "checksum" => checksum[0] = if checksum[0] == b'0' { b'1' } else { b'0' },
            "size" => {
                selected.archive.size += 1;
                let mut v: serde_json::Value = serde_json::from_slice(&release).unwrap();
                v["assets"][0]["size"] = json!(selected.archive.size);
                release = serde_json::to_vec(&v).unwrap();
            }
            _ => unreachable!(),
        }
        let fetch = move |url: &str, _: bool, _: u64, _: Instant| -> Result<Vec<u8>> {
            Ok(if url.ends_with("/42") {
                release.clone()
            } else if url.ends_with(".sha256") {
                checksum.clone()
            } else {
                archive.clone()
            })
        };
        assert!(
            staged_with(&selected, dir.path(), &fetch).is_err(),
            "{problem}"
        );
        assert!(!marker.exists(), "unverified binary executed: {problem}");
    }
}
#[test]
fn downloaded_version_mismatch_never_reaches_installation() {
    let dir = tempfile::tempdir().unwrap();
    let (selected, release, archive, checksum) =
        fixture("#!/bin/sh\nprintf 'vpn-split 0.7.0\\n'\n");
    let fetch = move |url: &str, _: bool, _: u64, _: Instant| -> Result<Vec<u8>> {
        Ok(if url.ends_with("/42") {
            release.clone()
        } else if url.ends_with(".sha256") {
            checksum.clone()
        } else {
            archive.clone()
        })
    };
    let error = staged_with(&selected, dir.path(), &fetch)
        .unwrap_err()
        .to_string();
    assert!(error.contains("version mismatch"), "{error}");
    assert_eq!(
        fs::read_dir(dir.path()).unwrap().count(),
        0,
        "rejected stage leaked"
    );
}
#[test]
fn install_lock_is_shared_across_configuration_directories() {
    let dir = tempfile::tempdir().unwrap();
    let plan = Plan {
        uid: unsafe { libc::getuid() },
        gid: unsafe { libc::getgid() },
        cli: dir.path().join("vpn-split"),
        plugin: dir.path().join("plugin"),
    };
    let lock = local_lock(&plan).unwrap();
    assert!(local_lock(&plan).is_err());
    drop(lock);
    assert!(local_lock(&plan).is_ok());
}
#[test]
fn crash_a_install_b_recover_a_share_one_history_and_actual_destinations() {
    let d = tempfile::tempdir().unwrap();
    let a = d.path().join("config-a");
    let b = d.path().join("config-b");
    fs::create_dir(&a).unwrap();
    fs::create_dir(&b).unwrap();
    let plan = Plan {
        uid: unsafe { libc::getuid() },
        gid: unsafe { libc::getgid() },
        cli: d.path().join("vpn-split"),
        plugin: d.path().join("vpn-split.1m.sh"),
    };
    let backend = Real {
        plan: plan.clone(),
        privileged: false,
    };
    transaction::atomic(
        &plan.cli,
        b"#!/bin/sh\nprintf 'vpn-split 0.5.0\\n'\n",
        0o755,
    )
    .unwrap();
    transaction::atomic(&plan.plugin, b"old-plugin", 0o755).unwrap();
    let old = vec![backend.read(0).unwrap(), backend.read(1).unwrap()];
    let ta = transaction_dir(&plan).unwrap();
    let tb = transaction_dir(&plan).unwrap();
    fs::create_dir_all(&ta).unwrap();
    fs::create_dir_all(&tb).unwrap();
    // A's unacknowledged install models a crash after privileged/local verification.
    let v2 = vec![
        b"#!/bin/sh\nprintf 'vpn-split 0.6.0\\n'\n".to_vec(),
        b"v2-plugin".to_vec(),
    ];
    transaction::install(&backend, &ta, &v2).unwrap();
    let v3 = vec![
        b"#!/bin/sh\nprintf 'vpn-split 0.7.0\\n'\n".to_vec(),
        b"v3-plugin".to_vec(),
    ];
    let id = transaction::install(&backend, &tb, &v3).unwrap();
    transaction::finalize(&backend, &tb, &id).unwrap();
    transaction::recover(&backend, &ta).unwrap();
    assert_eq!(
        backend.read(0).unwrap(),
        v3[0],
        "stale A must not undo completed B"
    );
    assert_eq!(backend.read(1).unwrap(), v3[1]);
    assert_ne!(old, v3);
}
#[test]
fn native_metadata_parser_validates_before_root_execution() {
    let dir = tempfile::tempdir().unwrap();
    let (selected, release, _, _) = fixture("fake");
    let path = dir.path().join("release.json");
    fs::write(&path, &release).unwrap();
    let parse = |selection: &Selection| -> Result<Vec<u8>> {
        let mut cmd = Command::new("/usr/bin/osascript");
        cmd.args([
            "-l",
            "JavaScript",
            "-e",
            include_str!("root-metadata.js"),
            &serde_json::to_string(selection)?,
            "0.6.0",
            "verify",
            path.to_str().unwrap(),
        ]);
        transport::capture(cmd, 65536, Instant::now() + Duration::from_secs(10))
    };
    assert_eq!(parse(&selected).unwrap(), b"verified-release\n");
    let mut changed = selected.clone();
    changed.archive.id += 1;
    assert!(parse(&changed).is_err());
    let mut value: serde_json::Value = serde_json::from_slice(&release).unwrap();
    value["prerelease"] = json!(true);
    fs::write(&path, serde_json::to_vec(&value).unwrap()).unwrap();
    assert!(parse(&selected).is_err());
    fs::write(&path, "{broken").unwrap();
    assert!(parse(&selected).is_err());
}
#[test]
fn cancelled_native_authorization_never_executes_mutating_payload() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("installation");
    fs::write(&target, "old").unwrap();
    let prompt = dir.path().join("osascript");
    fs::write(
        &prompt,
        "#!/bin/sh\nprintf 'User canceled. (-128)\\n' >&2\nexit 1\n",
    )
    .unwrap();
    fs::set_permissions(&prompt, fs::Permissions::from_mode(0o755)).unwrap();
    let error = native_shell_with(
        &prompt,
        &format!("printf new > {}", quote(target.to_str().unwrap())),
    )
    .unwrap_err()
    .to_string();
    assert!(error.contains("授權取消"));
    assert_eq!(fs::read_to_string(target).unwrap(), "old");
}
#[test]
fn shell_quoting_preserves_user_paths_without_interpolation() {
    let payload = "path with 'quotes; $(touch forbidden)\nline";
    let mut cmd = Command::new("/bin/sh");
    cmd.args(["-c", &format!("printf %s {}", quote(payload))]);
    assert_eq!(
        transport::capture(cmd, 4096, Instant::now() + Duration::from_secs(2)).unwrap(),
        payload.as_bytes()
    );
}
