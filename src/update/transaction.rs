//! Durable all-component transaction, independent of authorization and launchd.
use super::Result;
use serde::{Deserialize, Serialize};
use std::{fs, path::Path};
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub enum Service {
    Absent,
    Stopped,
    Active,
    Unknown,
}
pub trait Backend {
    fn service(&self) -> Result<Service>;
    fn read(&self, component: usize) -> Result<Vec<u8>>;
    fn write(&self, component: usize, bytes: &[u8]) -> Result<()>;
    fn stop(&self) -> Result<()>;
    fn start(&self) -> Result<()>;
    fn verify(&self, files: &[Vec<u8>], state: Service) -> Result<()>;
}
#[derive(Serialize, Deserialize)]
struct Journal {
    state: Service,
    hashes: Vec<String>,
    installed: Vec<String>,
    nonce: String,
}
fn hash(bytes: &[u8]) -> String {
    use sha2::Digest;
    format!("{:x}", sha2::Sha256::digest(bytes))
}
pub fn atomic(path: &Path, bytes: &[u8], mode: u32) -> Result<()> {
    use std::{io::Write, os::unix::fs::PermissionsExt};
    let parent = path.parent().ok_or("missing parent")?;
    let mut file = tempfile::NamedTempFile::new_in(parent)?;
    file.as_file()
        .set_permissions(fs::Permissions::from_mode(mode))?;
    file.write_all(bytes)?;
    file.as_file().sync_all()?;
    file.persist(path).map_err(|e| e.error)?;
    fs::File::open(parent)?.sync_all()?;
    Ok(())
}
fn finish(dir: &Path) -> Result<()> {
    fs::remove_file(dir.join("journal.json"))?;
    fs::File::open(dir)?.sync_all()?;
    for i in 0..3 {
        let _ = fs::remove_file(dir.join(format!("old-{i}")));
    }
    Ok(())
}
pub fn install(b: &dyn Backend, dir: &Path, files: &[Vec<u8>]) -> Result<String> {
    recover(b, dir)?;
    let state = b.service()?;
    if state == Service::Unknown || files.len() != if state == Service::Absent { 2 } else { 3 } {
        return Err("unknown or inconsistent service state".into());
    }
    let mut hashes = Vec::new();
    for i in 0..files.len() {
        let bytes = b.read(i)?;
        hashes.push(hash(&bytes));
        atomic(&dir.join(format!("old-{i}")), &bytes, 0o600)?;
    }
    atomic(
        &dir.join("journal.json"),
        &serde_json::to_vec(&Journal {
            state,
            hashes,
            installed: files.iter().map(|f| hash(f)).collect(),
            nonce: tempfile::Builder::new()
                .rand_bytes(32)
                .tempfile_in(dir)?
                .path()
                .to_string_lossy()
                .into_owned(),
        })?,
        0o600,
    )?;
    let result: Result<()> = (|| {
        if state == Service::Active {
            b.stop()?;
        }
        for (i, bytes) in files.iter().enumerate() {
            b.write(i, bytes)?;
        }
        if state == Service::Active {
            b.start()?;
        }
        b.verify(files, state)?;
        Ok(())
    })();
    match result {
        Ok(()) => identity(dir),
        Err(error) => match recover(b, dir) {
            Ok(()) => Err(format!("update failed; old installation restored: {error}").into()),
            Err(rollback) => Err(format!(
                "update failed: {error}; recovery REQUIRED at {}: {rollback}",
                dir.display()
            )
            .into()),
        },
    }
}
fn journal_bytes(dir: &Path) -> Result<Vec<u8>> {
    use std::os::unix::fs::MetadataExt;
    let m = fs::symlink_metadata(dir)?;
    if !m.is_dir() || m.mode() & 0o022 != 0 {
        return Err("untrusted recovery directory".into());
    }
    super::platform::read_owned(&dir.join("journal.json"), 4096, m.uid(), 0o077)
}
pub fn identity(dir: &Path) -> Result<String> {
    Ok(hash(&journal_bytes(dir)?))
}
pub fn finalize(b: &dyn Backend, dir: &Path, expected: &str) -> Result<()> {
    let bytes = journal_bytes(dir)?;
    if hash(&bytes) != expected {
        return Err("stale transaction acknowledgement; recovery retained".into());
    }
    let journal: Journal = serde_json::from_slice(&bytes)?;
    if journal.state == Service::Unknown
        || journal.installed.len() != journal.hashes.len()
        || journal.installed.len()
            != if journal.state == Service::Absent {
                2
            } else {
                3
            }
    {
        return Err("invalid finalization manifest".into());
    }
    let files: Vec<_> = (0..journal.installed.len())
        .map(|i| b.read(i))
        .collect::<Result<_>>()?;
    if files.iter().map(|f| hash(f)).collect::<Vec<_>>() != journal.installed {
        return Err("installed bytes changed before finalization; recovery retained".into());
    }
    b.verify(&files, journal.state)?;
    finish(dir)
}
pub fn recover(b: &dyn Backend, dir: &Path) -> Result<()> {
    let path = dir.join("journal.json");
    match fs::symlink_metadata(&path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e.into()),
        Ok(_) => (),
    }
    let journal: Journal = serde_json::from_slice(&journal_bytes(dir)?)?;
    if journal.state == Service::Unknown
        || journal.hashes.len()
            != if journal.state == Service::Absent {
                2
            } else {
                3
            }
    {
        return Err("invalid recovery manifest".into());
    }
    let mut old = Vec::new();
    for (i, expected) in journal.hashes.iter().enumerate() {
        let path = dir.join(format!("old-{i}"));
        use std::os::unix::fs::MetadataExt;
        let bytes = super::platform::read_owned(
            &path,
            super::MAX_BINARY,
            fs::symlink_metadata(dir)?.uid(),
            0o077,
        )?;
        if hash(&bytes) != *expected {
            return Err("corrupt recovery backup; retained for manual recovery".into());
        }
        old.push(bytes);
    }
    match b.service()? {
        Service::Unknown => return Err("cannot determine service state during recovery".into()),
        Service::Active if journal.state != Service::Absent => b.stop()?,
        Service::Absent if journal.state != Service::Absent => {
            return Err("installed service disappeared".into())
        }
        Service::Stopped | Service::Active if journal.state == Service::Absent => {
            return Err("service appeared during user-only transaction".into())
        }
        _ => (),
    }
    for (i, bytes) in old.iter().enumerate() {
        b.write(i, bytes)?;
    }
    if journal.state == Service::Active {
        b.start()?;
    }
    b.verify(&old, journal.state)?;
    finish(dir)
}
#[cfg(test)]
#[path = "transaction_tests.rs"]
mod tests;
