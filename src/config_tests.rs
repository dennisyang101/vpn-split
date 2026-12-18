use super::*;
use std::fs;
use std::os::unix::fs::{symlink, PermissionsExt};

struct Fixture {
    _dir: tempfile::TempDir,
    paths: Paths,
}

fn fixture() -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().canonicalize().unwrap();
    let conf = base.join("config with spaces");
    fs::create_dir(&conf).unwrap();
    let paths = Paths::new(conf, base.join("run"), false, None);
    Fixture { _dir: dir, paths }
}

fn uid() -> u32 {
    unsafe { libc::getuid() }
}

fn as_root(p: &Paths, trusted: Option<u32>) -> Paths {
    Paths::new(p.conf_dir.clone(), p.run_dir.clone(), true, trusted)
}

fn args(v: &[&str]) -> Vec<String> {
    v.iter().map(|s| s.to_string()).collect()
}

#[test]
fn entries_strip_comments_normalize_case_and_keep_unterminated_last_line() {
    let f = fixture();
    fs::write(
        &f.paths.hosts,
        "  # comment\nHTTPS://Example.Org:443/path # inline\n192.0.2.1",
    )
    .unwrap();
    assert_eq!(entries(&f.paths).unwrap(), ["example.org", "192.0.2.1"]);
}

#[test]
fn missing_hosts_file_is_empty_list() {
    assert!(entries(&fixture().paths).unwrap().is_empty());
}

#[test]
fn invalid_entry_fails_whole_list() {
    let f = fixture();
    fs::write(&f.paths.hosts, "example.com\nbad..x\n").unwrap();
    assert_eq!(
        entries(&f.paths).unwrap_err(),
        "清單包含無效項目，請檢查 hosts.txt"
    );
}

#[test]
fn root_reads_require_trusted_owner() {
    let f = fixture();
    fs::write(&f.paths.hosts, "example.com\n").unwrap();
    fs::write(&f.paths.mode_file, "full\n").unwrap();
    assert_eq!(
        entries(&as_root(&f.paths, None)).unwrap_err(),
        "清單擁有者不符"
    );
    assert_eq!(
        entries(&as_root(&f.paths, Some(uid() + 1))).unwrap_err(),
        "清單擁有者不符"
    );
    assert_eq!(
        mode(&as_root(&f.paths, Some(uid() + 1))).unwrap_err(),
        "模式檔擁有者不符"
    );
    assert_eq!(
        entries(&as_root(&f.paths, Some(uid()))).unwrap(),
        ["example.com"]
    );
    assert_eq!(mode(&as_root(&f.paths, Some(uid()))).unwrap(), Mode::Full);
}

#[test]
fn mode_defaults_to_split_unless_first_line_is_full() {
    let f = fixture();
    assert_eq!(mode(&f.paths).unwrap(), Mode::Split);
    fs::write(&f.paths.mode_file, "FULL\n").unwrap();
    assert_eq!(mode(&f.paths).unwrap(), Mode::Split);
    set_mode(&f.paths, Mode::Full).unwrap();
    assert_eq!(fs::read_to_string(&f.paths.mode_file).unwrap(), "full\n");
}

#[test]
fn add_normalizes_and_avoids_duplicates() {
    let f = fixture();
    let out = edit(
        &f.paths,
        EditAction::Add,
        &args(&["HTTPS://EXAMPLE.com:443/a", "example.com"]),
    )
    .unwrap();
    assert_eq!(out, ["add: example.com", "add: example.com"]);
    assert_eq!(fs::read_to_string(&f.paths.hosts).unwrap(), "example.com\n");
    assert_eq!(
        fs::metadata(&f.paths.hosts).unwrap().permissions().mode() & 0o777,
        0o600
    );
}

#[test]
fn remove_matches_normalized_entries_and_keeps_comments() {
    let f = fixture();
    fs::write(
        &f.paths.hosts,
        "# keep\nHTTPS://Example.Org/x # inline\n192.0.2.1",
    )
    .unwrap();
    edit(&f.paths, EditAction::Remove, &args(&["example.org"])).unwrap();
    assert_eq!(
        fs::read_to_string(&f.paths.hosts).unwrap(),
        "# keep\n192.0.2.1\n"
    );
}

#[test]
fn edit_rejects_any_invalid_item_before_writing() {
    let f = fixture();
    fs::write(&f.paths.hosts, "a.example\n").unwrap();
    let err = edit(&f.paths, EditAction::Add, &args(&["b.example", "bad..x"])).unwrap_err();
    assert!(err.contains("bad..x"));
    assert_eq!(fs::read_to_string(&f.paths.hosts).unwrap(), "a.example\n");
    assert!(edit(&f.paths, EditAction::Add, &[]).is_err());
}

#[test]
fn provider_defaults_to_manual_and_preserves_service_spaces() {
    let f = fixture();
    assert_eq!(provider(&f.paths).unwrap(), Provider::Manual);
    write_provider(&f.paths, &args(&["scutil", "Office VPN (work)"])).unwrap();
    assert_eq!(
        provider(&f.paths).unwrap(),
        Provider::Scutil("Office VPN (work)".into())
    );
    assert_eq!(
        fs::read_to_string(&f.paths.provider).unwrap(),
        "kind=scutil\nservice=Office VPN (work)\n"
    );
    assert_eq!(
        fs::metadata(&f.paths.provider)
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o600
    );
}

#[test]
fn config_failure_is_atomic() {
    let f = fixture();
    write_provider(&f.paths, &args(&["manual"])).unwrap();
    let before = fs::read(&f.paths.provider).unwrap();
    for bad in [
        args(&["nonsense"]),
        args(&["hooks", "/missing/start", "/missing/stop"]),
        args(&["scutil", "first\nkind=hooks"]),
        args(&["scutil", "-bad"]),
        args(&["scutil", "a|b"]),
        args(&["manual", "extra"]),
    ] {
        assert!(write_provider(&f.paths, &bad).is_err(), "{bad:?}");
        assert_eq!(fs::read(&f.paths.provider).unwrap(), before);
    }
    let leftovers: Vec<_> = fs::read_dir(&f.paths.conf_dir)
        .unwrap()
        .filter_map(|e| e.ok())
        .collect();
    assert_eq!(leftovers.len(), 1);
}

#[test]
fn provider_file_rejects_unknown_duplicate_and_malformed_lines() {
    for (text, msg) in [
        ("kind=manual\nfoo=1\n", "未知設定：foo"),
        ("kind=manual\nkind=manual\n", "重複設定：kind"),
        ("kind=manual\nnoequals\n", "設定格式錯誤"),
        ("kind=manual\r\n", "設定格式錯誤"),
        ("kind=other\n", "Provider 必須為 manual、scutil 或 hooks"),
        (
            "# only comment\n",
            "Provider 必須為 manual、scutil 或 hooks",
        ),
    ] {
        assert_eq!(parse_provider(text).unwrap_err(), msg, "{text:?}");
    }
    assert_eq!(
        parse_provider("# c\n\nkind=manual\n").unwrap(),
        Provider::Manual
    );
}

#[test]
fn hooks_must_be_absolute_executables() {
    let f = fixture();
    let hook = f.paths.conf_dir.join("start hook");
    fs::write(&hook, "#!/bin/sh\n").unwrap();
    let h = hook.to_str().unwrap();
    assert!(write_provider(&f.paths, &args(&["hooks", h, h])).is_err());
    fs::set_permissions(&hook, fs::Permissions::from_mode(0o755)).unwrap();
    write_provider(&f.paths, &args(&["hooks", h, h])).unwrap();
    assert_eq!(
        provider(&f.paths).unwrap(),
        Provider::Hooks {
            start: hook.clone(),
            stop: hook.clone()
        }
    );
    assert!(write_provider(&f.paths, &args(&["hooks", "relative", h])).is_err());
}

#[test]
fn secure_config_accepts_private_tree() {
    let f = fixture();
    fs::write(&f.paths.hosts, "a.example\n").unwrap();
    fs::set_permissions(&f.paths.hosts, fs::Permissions::from_mode(0o644)).unwrap();
    secure_config(&f.paths, uid()).unwrap();
}

#[test]
fn secure_config_rejects_symlinks_and_writable_files() {
    let f = fixture();
    assert!(secure_config(&f.paths, 0).is_err());
    fs::write(&f.paths.hosts, "a.example\n").unwrap();
    fs::set_permissions(&f.paths.hosts, fs::Permissions::from_mode(0o666)).unwrap();
    assert_eq!(
        secure_config(&f.paths, uid()).unwrap_err(),
        "清單與模式不可由其他使用者寫入"
    );
    fs::remove_file(&f.paths.hosts).unwrap();
    symlink("/etc/hosts", &f.paths.hosts).unwrap();
    assert_eq!(
        secure_config(&f.paths, uid()).unwrap_err(),
        "清單與模式必須由指定使用者擁有，且不可為符號連結"
    );
    fs::remove_file(&f.paths.hosts).unwrap();
    fs::set_permissions(&f.paths.conf_dir, fs::Permissions::from_mode(0o777)).unwrap();
    assert!(secure_config(&f.paths, uid())
        .unwrap_err()
        .starts_with("設定資料夾可由其他使用者寫入"));
    let link = f.paths.conf_dir.parent().unwrap().join("link");
    symlink(&f.paths.conf_dir, &link).unwrap();
    let linked = Paths::new(link, f.paths.run_dir.clone(), false, None);
    assert!(secure_config(&linked, uid())
        .unwrap_err()
        .starts_with("設定資料夾不可為符號連結"));
}
