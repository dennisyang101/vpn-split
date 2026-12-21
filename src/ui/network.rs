//! Menu rendering never waits for DNS or HTTP. A separate, bounded supervisor
//! owns the snapshot lock, so closing SwiftBar's action cannot abandon the work.
use super::*;
use crate::{config, entry};
use std::os::fd::FromRawFd;
use std::os::unix::fs::MetadataExt;

const INTERVAL: u64 = 60;
const MAX_AGE: u64 = 300;

fn inputs(p: &Paths) -> Result<(String, Vec<String>), String> {
    let entries = config::entries(p)?;
    let key = format!(
        "{:?} {:?} {:?}",
        config::provider(p)?,
        config::mode(p)?,
        entries
    );
    Ok((key, entries))
}

fn read(path: &Path) -> std::io::Result<String> {
    match fs::read_to_string(path) {
        Ok(value) => Ok(value),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
        Err(e) => Err(e),
    }
}

fn parts(value: &str) -> (u64, &str, &str) {
    let mut parts = value.splitn(3, '\n');
    (
        parts.next().and_then(|s| s.parse().ok()).unwrap_or(0),
        parts.next().unwrap_or(""),
        parts.next().unwrap_or(""),
    )
}

pub(super) fn render(p: &Paths) -> Result<(), Box<dyn std::error::Error>> {
    if p.is_root {
        return Err("選單操作必須以一般使用者執行".into());
    }
    let (key, entries) = inputs(p)?;
    let dir = p.conf_dir.join(".ui/network");
    fs::create_dir_all(&dir)?;
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o700))?;
    let guard = private_file(&dir.join("lock"))?;
    let idle = lock(&guard);
    let snapshot = read(&dir.join("snapshot"))?;
    let (stamp, saved_key, raw) = parts(&snapshot);
    let age = now().saturating_sub(stamp);
    let usable = stamp != 0 && stamp <= now() && saved_key == key && age <= MAX_AGE;
    let attempt = read(&dir.join("attempt"))?;
    let (started, started_key, _) = parts(&attempt);
    let due = started == 0 || started > now() || started_key != key || now() - started >= INTERVAL;
    let mut updating = !idle;
    if idle && due {
        save(&dir, "attempt", &format!("{}\n{key}\n", now()))?;
        // stdin deliberately transfers the already-held flock across exec. It
        // is not an input pipe; stdout/stderr are detached from SwiftBar.
        match Command::new(std::env::current_exe()?)
            .arg("__ui-network")
            .stdin(Stdio::from(guard))
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .process_group(0)
            .spawn()
        {
            Ok(_) => updating = true,
            Err(_) => save(&dir, "error", "無法啟動背景更新，請稍後重新整理")?,
        }
    }
    let error = read(&dir.join("error"))?;
    let state = if updating {
        "updating"
    } else if !error.is_empty() || !usable {
        "failed"
    } else if age >= INTERVAL {
        "stale"
    } else {
        "ready"
    };
    println!(
        "network_state={state}\nnetwork_age={}",
        if usable {
            age.to_string()
        } else {
            String::new()
        }
    );
    if usable {
        // A snapshot is used only with exactly the same list, mode and provider.
        // The visible menu labels it as historical, never a live route guarantee.
        print!("{raw}");
    } else {
        let kind = match field(raw, "routing_kind") {
            "external" => "external",
            kind @ ("managed" | "unverified") if stamp != 0 && age <= MAX_AGE => kind,
            _ => "pending",
        };
        println!(
            "routing_kind={kind}\nprovider={}\nconnected=unknown\niface=\nmode={}\napplied_mode=none\ndaemon=stopped\nlan_ip=\ncurrent_ip=\ncurrent_iface=\nvpn_ip=",
            config::provider(p)?.kind(), config::mode(p)?.as_str()
        );
        for host in entries {
            if entry::valid_wildcard(&host) {
                println!("domain={host} wildcard -");
            } else {
                println!("domain={host} unknown -");
            }
        }
    }
    Ok(())
}

pub(crate) fn worker(p: &Paths) -> Result<(), Box<dyn std::error::Error>> {
    if p.is_root {
        return Err("選單操作必須以一般使用者執行".into());
    }
    let dir = p.conf_dir.join(".ui/network");
    // SAFETY: this private worker owns fd 0 from spawn's Stdio::from(File).
    // It never reads stdin or constructs another owner of that descriptor.
    let inherited = unsafe { File::from_raw_fd(0) };
    let expected = private_file(&dir.join("lock"))?;
    let a = inherited.metadata()?;
    let b = expected.metadata()?;
    if (a.dev(), a.ino()) != (b.dev(), b.ino()) || !lock(&inherited) {
        return Err("背景更新需要選單的工作鎖".into());
    }
    let (key, _) = inputs(p)?;
    save(&dir, "attempt", &format!("{}\n{key}\n", now()))?;
    let args = ["info".into()];
    let result = execute(&dir, &args, Duration::from_secs(15));
    match result {
        Ok((true, false, raw)) if inputs(p)?.0 == key => {
            save(&dir, "snapshot", &format!("{}\n{key}\n{raw}", now()))?;
            save(&dir, "error", "")?;
        }
        Ok((true, false, _)) => {
            // The next render starts a new generation using the latest config.
        }
        _ => save(&dir, "error", "背景更新失敗或逾時，請稍後重新整理")?,
    }
    drop(inherited);
    refresh();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snapshot_keeps_timestamp_config_and_payload_separate() {
        assert_eq!(
            parts("12\nconfig\ndata\nmore\n"),
            (12, "config", "data\nmore\n")
        );
        assert_eq!(parts("broken"), (0, "", ""));
    }
}
