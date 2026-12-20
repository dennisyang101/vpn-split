use super::*;
use crate::config::{self, EditAction, Paths};
use std::fs;
use std::os::unix::fs::symlink;
use std::path::PathBuf;

fn setup() -> (tempfile::TempDir, Paths, PathBuf) {
    let tmp = tempfile::tempdir().unwrap();
    let p = Paths::new(
        tmp.path().join("config"),
        tmp.path().join("run"),
        false,
        None,
    );
    fs::create_dir_all(&p.conf_dir).unwrap();
    let source = tmp.path().join("incoming.txt");
    (tmp, p, source)
}

#[test]
fn import_merges_normalized_entries_preserving_existing_bytes_and_order() {
    let (_tmp, p, source) = setup();
    fs::write(&p.hosts, "# retained\r\nExample.ORG # note\r\n").unwrap();
    fs::write(&source, "\u{feff}# incoming\r\nHTTPS://Example.ORG/path\r\n*.EXAMPLE.COM\r\n192.0.2.7\r\n192.0.2.0/24\r\n*.example.com\r\n").unwrap();
    let preview = ImportPreview::read(&p, &source).unwrap();
    assert_eq!(preview.added, 3);
    assert_eq!(preview.duplicates, 2);
    assert_eq!(
        fs::read_to_string(&p.hosts).unwrap(),
        "# retained\r\nExample.ORG # note\r\n"
    );
    preview.commit(&p).unwrap();
    assert_eq!(
        fs::read_to_string(&p.hosts).unwrap(),
        "# retained\r\nExample.ORG # note\r\n*.example.com\n192.0.2.7\n192.0.2.0/24\n"
    );
}

#[test]
fn invalid_import_is_all_or_nothing_and_reports_line() {
    let (_tmp, p, source) = setup();
    fs::write(&p.hosts, "existing.example\n").unwrap();
    fs::write(&source, "# comment\nnew.example\nbad domain!\n").unwrap();
    let error = ImportPreview::read(&p, &source).err().unwrap();
    assert!(error.contains("第 3 行"), "{error}");
    assert_eq!(fs::read_to_string(&p.hosts).unwrap(), "existing.example\n");
}

#[test]
fn stale_preview_cannot_overwrite_a_concurrent_cli_edit() {
    let (_tmp, p, source) = setup();
    fs::write(&source, "incoming.example\n").unwrap();
    let preview = ImportPreview::read(&p, &source).unwrap();
    config::edit(&p, EditAction::Add, &["other.example".into()]).unwrap();
    assert!(preview.commit(&p).unwrap_err().contains("清單已變更"));
    assert_eq!(fs::read_to_string(&p.hosts).unwrap(), "other.example\n");
}

#[test]
fn import_and_cli_edits_share_the_same_nonblocking_lock() {
    let (_tmp, p, source) = setup();
    fs::write(&source, "incoming.example\n").unwrap();
    let preview = ImportPreview::read(&p, &source).unwrap();
    let _guard = config::hosts_lock(&p).unwrap();
    assert!(preview.commit(&p).is_err());
    assert!(config::edit(&p, EditAction::Add, &["other.example".into()]).is_err());
    assert!(!p.hosts.exists());
}

#[test]
fn export_roundtrips_only_unique_configured_entries() {
    let (tmp, p, source) = setup();
    fs::write(&p.hosts, "# private note\nHTTPS://EXAMPLE.ORG/path\n*.example.com\n192.0.2.7\n192.0.2.0/24\nexample.org\n").unwrap();
    fs::write(p.conf_dir.join("provider.conf"), "kind=manual\n").unwrap();
    let export = ExportPreview::read(&p, &source).unwrap();
    assert!(!export.existed);
    assert_eq!(export.count, 4);
    export.commit(&p).unwrap();
    assert_eq!(
        fs::read_to_string(&source).unwrap(),
        "example.org\n*.example.com\n192.0.2.7\n192.0.2.0/24\n"
    );
    let other = Paths::new(
        tmp.path().join("other"),
        tmp.path().join("other-run"),
        false,
        None,
    );
    let import = ImportPreview::read(&other, &source).unwrap();
    import.commit(&other).unwrap();
    assert_eq!(
        config::entries(&other).unwrap(),
        vec!["example.org", "*.example.com", "192.0.2.7", "192.0.2.0/24"]
    );
}

#[test]
fn export_detects_destination_changes_and_rejects_config_or_symlink_targets() {
    let (_tmp, p, source) = setup();
    fs::write(&p.hosts, "example.org\n").unwrap();
    fs::write(&source, "old backup\n").unwrap();
    let preview = ExportPreview::read(&p, &source).unwrap();
    assert!(preview.existed);
    fs::write(&source, "new backup\n").unwrap();
    assert!(preview.commit(&p).is_err());
    assert_eq!(fs::read_to_string(&source).unwrap(), "new backup\n");
    assert!(ExportPreview::read(&p, &p.hosts).is_err());
    assert!(ExportPreview::read(&p, &p.provider).is_err());
    let link = source.with_extension("link");
    symlink(&source, &link).unwrap();
    assert!(ExportPreview::read(&p, &link).is_err());
}

#[test]
fn empty_import_is_a_noop_and_bad_files_leave_hosts_untouched() {
    let (_tmp, p, source) = setup();
    fs::write(&source, "# empty\n\n").unwrap();
    let preview = ImportPreview::read(&p, &source).unwrap();
    assert_eq!((preview.added, preview.duplicates), (0, 0));
    preview.commit(&p).unwrap();
    assert!(!p.hosts.exists());
    for bytes in [vec![0xff], vec![b'a'; 1_048_577]] {
        fs::write(&source, bytes).unwrap();
        assert!(ImportPreview::read(&p, &source).is_err());
        assert!(!p.hosts.exists());
    }
    assert!(ImportPreview::read(&p, &p.conf_dir).is_err());
    fs::remove_file(&source).unwrap();
    assert!(ImportPreview::read(&p, &source).is_err());
}
