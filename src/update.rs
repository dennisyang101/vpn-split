mod platform;
mod transaction;
mod transport;
mod workflow;
use semver::Version;
use serde::{Deserialize, Serialize};
use sha2::Digest;
pub use workflow::{finalize_root, recover_root, root, run, worker};
pub const ASSET: &str = "vpn-split-macos-universal.tar.gz";
pub const CHECKSUM: &str = "vpn-split-macos-universal.tar.gz.sha256";
type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Asset {
    pub id: u64,
    pub name: String,
    pub size: u64,
    pub browser_download_url: String,
}
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Selection {
    pub version: Version,
    pub release_id: u64,
    pub archive: Asset,
    pub checksum: Asset,
}
fn asset_url(version: &str, name: &str) -> String {
    format!("https://github.com/dennisyang101/vpn-split/releases/download/v{version}/{name}")
}
fn policy(current: &str, latest: &str) -> Result<&'static str> {
    let current = Version::parse(current)?;
    let latest = Version::parse(latest)?;
    if !current.pre.is_empty() || !current.build.is_empty() {
        return Ok("manual");
    }
    Ok(match current.cmp(&latest) {
        std::cmp::Ordering::Less => "new",
        std::cmp::Ordering::Equal => "current",
        std::cmp::Ordering::Greater => "ahead",
    })
}
const MAX_ARCHIVE: u64 = 64 * 1024 * 1024;
const MAX_BINARY: u64 = 128 * 1024 * 1024;
const API: &str = "https://api.github.com/repos/dennisyang101/vpn-split/releases";
fn parse_release(bytes: &[u8]) -> Result<Selection> {
    #[derive(Deserialize)]
    struct Release {
        id: u64,
        tag_name: String,
        draft: bool,
        prerelease: bool,
        assets: Vec<Asset>,
    }
    if bytes.len() > 1_048_576 {
        return Err("release response too large".into());
    }
    let release: Release = serde_json::from_slice(bytes)?;
    let version = Version::parse(
        release
            .tag_name
            .strip_prefix('v')
            .ok_or("invalid release tag")?,
    )?;
    if release.id == 0
        || release.draft
        || release.prerelease
        || !version.pre.is_empty()
        || !version.build.is_empty()
        || release.tag_name != format!("v{version}")
    {
        return Err("not an official stable release".into());
    }
    let find = |name: &str, limit| -> Result<Asset> {
        let candidates: Vec<_> = release.assets.iter().filter(|a| a.name == name).collect();
        if candidates.len() != 1 {
            return Err(format!("missing or duplicate asset: {name}").into());
        }
        let a = candidates[0];
        if a.id == 0
            || a.size == 0
            || a.size > limit
            || a.browser_download_url != asset_url(&version.to_string(), name)
        {
            return Err("invalid asset identity, URL or size".into());
        }
        Ok(a.clone())
    };
    Ok(Selection {
        version: version.clone(),
        release_id: release.id,
        archive: find(ASSET, MAX_ARCHIVE)?,
        checksum: find(CHECKSUM, 1024)?,
    })
}
fn allowed_url(raw: &str, asset: bool) -> bool {
    let Ok(url) = url::Url::parse(raw) else {
        return false;
    };
    if url.scheme() != "https"
        || !url.username().is_empty()
        || url.password().is_some()
        || url.port().is_some()
        || url.fragment().is_some()
    {
        return false;
    }
    if asset {
        (url.host_str() == Some("github.com")
            && url
                .path()
                .starts_with("/dennisyang101/vpn-split/releases/download/")
            && url.query().is_none())
            || (url.host_str() == Some("release-assets.githubusercontent.com")
                && url.path().starts_with("/github-production-release-asset/"))
    } else {
        url.host_str() == Some("api.github.com")
            && url
                .path()
                .starts_with("/repos/dennisyang101/vpn-split/releases/")
            && url.query().is_none()
    }
}
fn verify_archive(bytes: &[u8], checksum: &[u8]) -> Result<Vec<u8>> {
    use std::io::Read;
    if bytes.len() as u64 > MAX_ARCHIVE || checksum.len() > 1024 {
        return Err("download too large".into());
    }
    let text = std::str::from_utf8(checksum)?;
    let expected = format!("{:x}  {ASSET}\n", sha2::Sha256::digest(bytes));
    if text != expected {
        return Err("checksum mismatch or malformed checksum".into());
    }
    let decoder = flate2::read::MultiGzDecoder::new(bytes);
    let bound = MAX_BINARY + 1_048_576;
    let mut expanded = Vec::new();
    decoder.take(bound + 1).read_to_end(&mut expanded)?;
    if expanded.len() as u64 > bound {
        return Err("expanded archive too large".into());
    }
    let mut archive = tar::Archive::new(&expanded[..]);
    archive.set_ignore_zeros(true);
    let mut binary = None;
    for entry in archive.entries()?.raw(true) {
        let mut entry = entry?;
        if binary.is_some()
            || entry.path_bytes().as_ref() != b"vpn-split"
            || !entry.header().entry_type().is_file()
            || entry.size() == 0
            || entry.size() > MAX_BINARY
        {
            return Err("unsafe or duplicate archive entry".into());
        }
        let mut data = Vec::new();
        entry.read_to_end(&mut data)?;
        binary = Some(data);
    }
    binary.ok_or_else(|| "missing binary".into())
}
#[cfg(test)]
#[path = "update_tests.rs"]
mod tests;
