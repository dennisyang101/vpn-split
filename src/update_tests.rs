use super::*;
use serde_json::json;

fn release(version: &str) -> Vec<u8> {
    serde_json::to_vec(&json!({"id": 42, "tag_name": format!("v{version}"), "draft": false,
        "prerelease": false, "assets": [
            {"id": 7, "name": ASSET, "size": 123, "browser_download_url": asset_url(version, ASSET)},
            {"id": 8, "name": CHECKSUM, "size": 110, "browser_download_url": asset_url(version, CHECKSUM)}
        ]})).unwrap()
}

#[test]
fn semantic_policy_is_not_lexicographic_and_development_is_readonly() {
    assert_eq!(policy("0.9.0", "0.10.0").unwrap(), "new");
    assert_eq!(policy("1.0.0", "0.10.0").unwrap(), "ahead");
    assert_eq!(policy("0.5.0", "0.5.0").unwrap(), "current");
    for current in ["0.5.0-rc.1", "0.5.0+dev"] {
        assert_eq!(policy(current, "0.6.0").unwrap(), "manual");
    }
    assert!(policy("unknown", "0.6.0").is_err());
}

#[test]
fn release_parsing_pins_exact_asset_identity_and_rejects_unsafe_metadata() {
    let selected = parse_release(&release("0.10.0")).unwrap();
    assert_eq!(selected.version.to_string(), "0.10.0");
    assert_eq!(selected.archive.id, 7);
    assert_eq!(selected.release_id, 42);
    for change in [
        "draft",
        "prerelease",
        "url",
        "missing",
        "duplicate",
        "size",
        "tag",
    ] {
        let mut value: serde_json::Value = serde_json::from_slice(&release("0.10.0")).unwrap();
        match change {
            "draft" | "prerelease" => value[change] = json!(true),
            "url" => {
                value["assets"][0]["browser_download_url"] = json!("https://evil.invalid/file")
            }
            "missing" => value["assets"] = json!([]),
            "duplicate" => {
                let a = value["assets"][0].clone();
                value["assets"].as_array_mut().unwrap().push(a);
            }
            "size" => value["assets"][0]["size"] = json!(999999999),
            "tag" => value["tag_name"] = json!("v0.10.0-rc.1"),
            _ => unreachable!(),
        }
        assert!(
            parse_release(&serde_json::to_vec(&value).unwrap()).is_err(),
            "{change}"
        );
    }
    assert!(parse_release(b"{broken").is_err());
}

#[test]
fn checksum_and_archive_are_verified_before_any_execution() {
    use std::io::Write;
    let mut tar = tar::Builder::new(Vec::new());
    let mut header = tar::Header::new_gnu();
    header.set_size(4);
    header.set_mode(0o755);
    header.set_cksum();
    tar.append_data(&mut header, "vpn-split", &b"fake"[..])
        .unwrap();
    let bytes = tar.into_inner().unwrap();
    let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    gz.write_all(&bytes).unwrap();
    let gz = gz.finish().unwrap();
    let checksum = format!("{:x}  {ASSET}\n", sha2::Sha256::digest(&gz));
    assert_eq!(verify_archive(&gz, checksum.as_bytes()).unwrap(), b"fake");
    assert!(verify_archive(&gz, format!("{}  {ASSET}\n", "0".repeat(64)).as_bytes()).is_err());
    assert!(verify_archive(&gz, b"invalid").is_err());
}

#[test]
fn archive_rejects_traversal_absolute_paths_duplicates_links_and_special_entries() {
    use std::io::Write;
    for (name, kind, count) in [
        ("../escape", tar::EntryType::Regular, 1),
        ("/vpn-split", tar::EntryType::Regular, 1),
        ("vpn-split", tar::EntryType::Regular, 2),
        ("vpn-split", tar::EntryType::Symlink, 1),
        ("vpn-split", tar::EntryType::Link, 1),
        ("vpn-split", tar::EntryType::Directory, 1),
        ("vpn-split", tar::EntryType::Fifo, 1),
        ("vpn-split", tar::EntryType::XGlobalHeader, 1),
    ] {
        let mut archive = tar::Builder::new(Vec::new());
        for _ in 0..count {
            let mut h = tar::Header::new_gnu();
            h.set_size(4);
            h.set_mode(0o755);
            h.set_entry_type(kind);
            h.as_mut_bytes()[..100].fill(0);
            h.as_mut_bytes()[..name.len()].copy_from_slice(name.as_bytes());
            h.set_cksum();
            archive.append(&h, &b"fake"[..]).unwrap();
        }
        let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        gz.write_all(&archive.into_inner().unwrap()).unwrap();
        let bytes = gz.finish().unwrap();
        let checksum = format!("{:x}  {ASSET}\n", sha2::Sha256::digest(&bytes));
        assert!(
            verify_archive(&bytes, checksum.as_bytes()).is_err(),
            "{name} {kind:?} {count}"
        );
    }
}
#[test]
fn archive_rejects_hidden_entries_after_end_markers() {
    use std::io::Write;
    let mut first = tar::Builder::new(Vec::new());
    let mut h = tar::Header::new_gnu();
    h.set_size(4);
    h.set_mode(0o755);
    h.set_cksum();
    first
        .append_data(&mut h, "vpn-split", &b"fake"[..])
        .unwrap();
    let mut raw = first.into_inner().unwrap();
    let mut second = tar::Builder::new(Vec::new());
    let mut h = tar::Header::new_gnu();
    h.set_size(4);
    h.set_mode(0o755);
    h.set_cksum();
    second
        .append_data(&mut h, "vpn-split", &b"evil"[..])
        .unwrap();
    raw.extend(second.into_inner().unwrap());
    let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    gz.write_all(&raw).unwrap();
    let bytes = gz.finish().unwrap();
    let checksum = format!("{:x}  {ASSET}\n", sha2::Sha256::digest(&bytes));
    assert!(verify_archive(&bytes, checksum.as_bytes()).is_err());
}
#[test]
fn redirect_policy_rejects_non_official_hosts_credentials_and_downgrades() {
    assert!(allowed_url(
        "https://release-assets.githubusercontent.com/github-production-release-asset/one?sig=a",
        true
    ));
    for url in [
        "http://github.com/dennisyang101/vpn-split",
        "https://evil.invalid/",
        "https://user@github.com/dennisyang101/vpn-split",
        "https://github.com.evil.invalid/",
        "https://github.com:444/dennisyang101/vpn-split",
    ] {
        assert!(!allowed_url(url, true), "{url}");
    }
}
