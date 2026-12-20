//! Native file picking and explicit confirmation; no user data is interpolated into AppleScript.
use crate::{
    config::Paths,
    diag,
    sys::RealSys,
    transfer::{ExportPreview, ImportPreview},
};
use std::path::PathBuf;
use std::process::{Command, Stdio};

fn dialog(body: &str, args: &[&str]) -> Result<Option<String>, String> {
    let script = format!("on run argv\nactivate\ntry\n{body}\non error number -128\nreturn \"cancelled-transfer\"\nend try\nend run");
    let output = Command::new("osascript")
        .args(["-e", &script])
        .args(args)
        .stdin(Stdio::null())
        .output()
        .map_err(|_| "無法開啟系統對話框，請確認桌面已解鎖後重試")?;
    if !output.status.success() {
        return Err("系統對話框未能完成，請確認桌面已解鎖後重試".into());
    }
    let value = String::from_utf8(output.stdout).map_err(|_| "無法讀取對話框結果")?;
    let value = value.strip_suffix('\n').unwrap_or(&value).to_owned();
    if value == "cancelled-transfer" {
        Ok(None)
    } else {
        Ok(Some(value))
    }
}

fn pick(import: bool) -> Result<Option<PathBuf>, String> {
    let body = if import {
        "return \"selected-transfer:\" & POSIX path of (choose file with prompt \"選擇要匯入的清單（UTF-8 文字檔）\")"
    } else {
        "return \"selected-transfer:\" & POSIX path of (choose file name with prompt \"匯出清單：選擇儲存位置\" default name \"vpn-split-domains.txt\")"
    };
    dialog(body, &[])?
        .map(|value| {
            value
                .strip_prefix("selected-transfer:")
                .filter(|s| !s.is_empty())
                .map(PathBuf::from)
                .ok_or_else(|| "未取得有效的檔案選擇，未變更任何資料".into())
        })
        .transpose()
}

fn confirm(message: &str, button: &str) -> Result<bool, String> {
    let result = dialog("set answer to display dialog (item 1 of argv) with title \"vpn-split：清單確認\" buttons {\"取消\", item 2 of argv} default button \"取消\" cancel button \"取消\"\nif button returned of answer is (item 2 of argv) then return \"confirmed-transfer\"\nreturn \"cancelled-transfer\"", &[message, button])?;
    match result.as_deref() {
        None => Ok(false),
        Some("confirmed-transfer") => Ok(true),
        _ => Err("未取得明確確認，未變更任何資料；請重新操作".into()),
    }
}

fn writable(p: &Paths) -> Result<(), String> {
    if diag::list_is_read_only(&RealSys, p) {
        Err("清單目前唯讀，路由由 VPN App 管理；可匯出備份，但無法匯入".into())
    } else {
        Ok(())
    }
}

pub fn run(p: &Paths, action: &str) -> Result<Option<String>, String> {
    let import = action == "import";
    if import {
        writable(p)?;
    }
    let Some(path) = pick(import)? else {
        return Ok(None);
    };
    if import {
        let preview = ImportPreview::read(p, &path)?;
        let message = format!("將新增 {} 項，略過重複 {} 項。\n既有項目與註解會保留，不會取代整份清單。\n要合併匯入嗎？", preview.added, preview.duplicates);
        if !confirm(&message, "合併匯入")? {
            return Ok(None);
        }
        writable(p)?;
        preview.commit(p)?;
        Ok(Some(format!(
            "清單匯入完成：新增 {} 項，略過重複 {} 項。\n可在選單查看目前的連線狀態。",
            preview.added, preview.duplicates
        )))
    } else {
        let preview = ExportPreview::read(p, &path)?;
        if preview.existed
            && !confirm(
                "這個位置已有檔案，匯出將覆蓋它的內容。\n確定要覆蓋嗎？",
                "覆蓋匯出",
            )?
        {
            return Ok(None);
        }
        preview.commit(p)?;
        Ok(Some(format!(
            "已匯出 {} 項清單設定。\n備份僅含網域與 IP，不包含 VPN 設定或連線狀態。",
            preview.count
        )))
    }
}
