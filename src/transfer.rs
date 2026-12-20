//! Portable list transfers. Preview snapshots are immutable until explicitly committed.
use crate::{
    config::{self, Paths},
    entry::normalize,
};
use std::collections::HashSet;
use std::fs::{self, OpenOptions};
use std::io::Read;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

const MAX_BYTES: u64 = 1_048_576;

fn read_text(path: &Path) -> Result<String, String> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(path)
        .map_err(|_| "無法讀取檔案，請確認檔案存在且有讀取權限")?;
    if !file.metadata().map_err(|e| e.to_string())?.is_file() {
        return Err("請選擇一般文字檔案".into());
    }
    let mut bytes = Vec::new();
    file.take(MAX_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| "無法完整讀取檔案")?;
    if bytes.len() as u64 > MAX_BYTES {
        return Err("清單超過 1 MiB，請分成較小的檔案".into());
    }
    String::from_utf8(bytes).map_err(|_| "檔案不是 UTF-8 文字，請另存為 UTF-8 後重試".into())
}

fn optional_text(path: &Path) -> Result<Option<String>, String> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_symlink() || !meta.is_file() => {
            Err("清單與輸出檔必須是一般檔案，不可為符號連結".into())
        }
        Ok(_) => read_text(path).map(Some),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(_) => Err("無法檢查檔案，請確認資料夾權限".into()),
    }
}

fn parsed(text: &str) -> Result<Vec<String>, String> {
    let mut entries = Vec::new();
    for (i, line) in text.trim_start_matches('\u{feff}').lines().enumerate() {
        let value = line.split('#').next().unwrap_or("").trim();
        if !value.is_empty() {
            entries.push(normalize(value).map_err(|_| {
                format!(
                    "第 {} 行不是有效的網域、網址、IPv4 或 CIDR；未匯入任何項目",
                    i + 1
                )
            })?);
        }
    }
    Ok(entries)
}

pub struct ImportPreview {
    before: Option<String>,
    merged: String,
    pub added: usize,
    pub duplicates: usize,
}

impl ImportPreview {
    pub fn read(p: &Paths, source: &Path) -> Result<Self, String> {
        let incoming = parsed(&read_text(source)?)?;
        let _guard = config::hosts_lock(p)?;
        let before = optional_text(&p.hosts)?;
        let mut seen: HashSet<String> = config::parse_entries(before.as_deref().unwrap_or(""))?
            .into_iter()
            .collect();
        let mut merged = before.clone().unwrap_or_default();
        let mut added = 0;
        let mut duplicates = 0;
        for entry in incoming {
            if seen.insert(entry.clone()) {
                if !merged.is_empty() && !merged.ends_with('\n') {
                    merged.push('\n');
                }
                merged.push_str(&entry);
                merged.push('\n');
                added += 1;
            } else {
                duplicates += 1;
            }
        }
        if merged.len() as u64 > MAX_BYTES {
            return Err("合併後清單超過 1 MiB，請減少項目後重試".into());
        }
        Ok(Self {
            before,
            merged,
            added,
            duplicates,
        })
    }

    pub fn commit(&self, p: &Paths) -> Result<(), String> {
        let _guard = config::hosts_lock(p)?;
        if optional_text(&p.hosts)? != self.before {
            return Err("清單已變更，請重新匯入並確認預覽；本次未寫入".into());
        }
        if self.added != 0 {
            config::write_atomic(&p.conf_dir, &p.hosts, &self.merged, 0o600)?;
        }
        Ok(())
    }
}

fn destination(p: &Paths, path: &Path) -> Result<PathBuf, String> {
    let parent = path
        .parent()
        .and_then(|d| d.canonicalize().ok())
        .ok_or("無法開啟儲存資料夾，請選擇可寫入的位置")?;
    let name = path.file_name().ok_or("請選擇輸出檔案名稱")?;
    for protected in [&p.conf_dir, &p.run_dir] {
        if protected
            .canonicalize()
            .is_ok_and(|d| parent.starts_with(d))
        {
            return Err("請將備份存到設定與執行資料夾以外的位置".into());
        }
    }
    Ok(parent.join(name))
}

pub struct ExportPreview {
    dest: PathBuf,
    before: Option<String>,
    content: String,
    pub existed: bool,
    pub count: usize,
}

impl ExportPreview {
    pub fn read(p: &Paths, path: &Path) -> Result<Self, String> {
        let dest = destination(p, path)?;
        let before = optional_text(&dest)?;
        let _guard = config::hosts_lock(p)?;
        let mut seen = HashSet::new();
        let content: String =
            config::parse_entries(optional_text(&p.hosts)?.as_deref().unwrap_or(""))?
                .into_iter()
                .filter(|entry| seen.insert(entry.clone()))
                .map(|entry| entry + "\n")
                .collect();
        Ok(Self {
            dest,
            existed: before.is_some(),
            before,
            count: seen.len(),
            content,
        })
    }

    pub fn commit(&self, p: &Paths) -> Result<(), String> {
        let _guard = config::hosts_lock(p)?;
        if destination(p, &self.dest)? != self.dest || optional_text(&self.dest)? != self.before {
            return Err("輸出檔已變更，請重新選擇並確認；本次未覆蓋".into());
        }
        config::write_atomic(
            self.dest.parent().unwrap(),
            &self.dest,
            &self.content,
            0o600,
        )
    }
}

#[cfg(test)]
#[path = "transfer_tests.rs"]
mod tests;
