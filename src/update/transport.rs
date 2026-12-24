//! Bounded HTTPS. Never follows redirects before validating their destination.
use super::{allowed_url, Result};
use std::{
    fs,
    io::Read,
    os::unix::process::CommandExt,
    path::Path,
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};

pub fn capture(command: Command, limit: u64, deadline: Instant) -> Result<Vec<u8>> {
    let (code, bytes) = capture_status(command, limit, deadline)?;
    if code != Some(0) {
        return Err(format!("command failed (exit {code:?})").into());
    }
    Ok(bytes)
}
pub fn capture_status(
    mut command: Command,
    limit: u64,
    deadline: Instant,
) -> Result<(Option<i32>, Vec<u8>)> {
    let output = tempfile::tempfile()?;
    command
        .stdin(Stdio::null())
        .stdout(output.try_clone()?)
        .stderr(Stdio::null());
    // SAFETY: only async-signal-safe operations occur between fork and exec.
    unsafe {
        command.pre_exec(move || {
            let bound = libc::rlimit {
                rlim_cur: limit,
                rlim_max: limit,
            };
            if libc::setpgid(0, 0) != 0 || libc::setrlimit(libc::RLIMIT_FSIZE, &bound) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let mut child = command.spawn()?;
    let code = loop {
        if let Some(status) = child.try_wait()? {
            break status.code();
        }
        if Instant::now() >= deadline || output.metadata()?.len() > limit {
            // SAFETY: this child owns its isolated process group.
            unsafe {
                libc::kill(-(child.id() as i32), libc::SIGKILL);
            }
            child.wait()?;
            return Err("deadline or response limit exceeded".into());
        }
        thread::sleep(Duration::from_millis(20));
    };
    use std::io::{Seek, SeekFrom};
    let mut output = output;
    output.seek(SeekFrom::Start(0))?;
    let mut bytes = Vec::new();
    output.take(limit + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > limit {
        return Err("response too large".into());
    }
    Ok((code, bytes))
}

pub fn get(url: &str, asset: bool, limit: u64, deadline: Instant) -> Result<Vec<u8>> {
    get_with(Path::new("/usr/bin/curl"), url, asset, limit, deadline)
}
fn get_with(
    curl: &Path,
    initial: &str,
    asset: bool,
    limit: u64,
    deadline: Instant,
) -> Result<Vec<u8>> {
    let mut url = initial.to_owned();
    for _ in 0..4 {
        if !allowed_url(&url, asset) {
            return Err("untrusted download URL or redirect".into());
        }
        let dir = tempfile::tempdir()?;
        let body = dir.path().join("body");
        let headers = dir.path().join("headers");
        let seconds = deadline.saturating_duration_since(Instant::now()).as_secs();
        if seconds == 0 {
            return Err("download deadline exceeded".into());
        }
        let mut cmd = Command::new(curl);
        cmd.env_clear().env("PATH", "/usr/bin:/bin:/usr/sbin:/sbin");
        cmd.args([
            "-q",
            "--silent",
            "--show-error",
            "--proto",
            "=https",
            "--max-time",
            &seconds.to_string(),
            "--connect-timeout",
            "10",
            "--max-filesize",
            &limit.to_string(),
            "--user-agent",
            "vpn-split-updater",
            "--header",
            "Accept: application/vnd.github+json",
            "--dump-header",
        ])
        .arg(&headers)
        .arg("--output")
        .arg(&body)
        .arg("--write-out")
        .arg("%{http_code}")
        .arg("--url")
        .arg(&url);
        let status = capture(cmd, limit.max(65536), deadline)?;
        if fs::metadata(&headers)?.len() > 65536 || fs::metadata(&body)?.len() > limit {
            return Err("response too large".into());
        }
        let code = std::str::from_utf8(&status)?.parse::<u16>()?;
        if code == 200 {
            return Ok(fs::read(body)?);
        }
        if [301, 302, 303, 307, 308].contains(&code) && asset {
            let header = fs::read_to_string(headers)?;
            let locations: Vec<_> = header
                .lines()
                .filter_map(|line| {
                    let (key, value) = line.split_once(':')?;
                    key.eq_ignore_ascii_case("location").then_some(value.trim())
                })
                .collect();
            if locations.len() != 1 {
                return Err("ambiguous redirect".into());
            }
            url = locations[0].to_owned();
        } else {
            return Err(
                format!("GitHub HTTP {code} (offline, unavailable or rate limited)").into(),
            );
        }
    }
    Err("too many redirects".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    #[test]
    fn output_and_deadline_are_hard_bounds() {
        let until = Instant::now() + Duration::from_millis(100);
        let mut sleep = Command::new("/bin/sleep");
        sleep.arg("5");
        assert!(capture(sleep, 1024, until).is_err());
        let mut flood = Command::new("/usr/bin/yes");
        flood.arg("overflow");
        assert!(capture(flood, 4096, Instant::now() + Duration::from_secs(2)).is_err());
    }
    #[test]
    fn http_errors_and_unsafe_redirects_fail_without_following() {
        let dir = tempfile::tempdir().unwrap();
        let curl = dir.path().join("curl");
        for code in ["403", "429", "500", "302"] {
            fs::write(&curl, format!("#!/bin/sh\nwhile [ $# -gt 0 ]; do case $1 in --dump-header) shift; h=$1;; --output) shift; b=$1;; esac; shift; done\nprintf 'Location: https://evil.invalid/file\\r\\n' > \"$h\"\n: > \"$b\"\nprintf '{code}'\n")).unwrap();
            fs::set_permissions(&curl, fs::Permissions::from_mode(0o755)).unwrap();
            assert!(get_with(
                &curl,
                &super::super::asset_url("0.6.0", super::super::ASSET),
                true,
                1024,
                Instant::now() + Duration::from_secs(2)
            )
            .is_err());
        }
    }
}
