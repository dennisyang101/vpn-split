use super::*;
use crate::sys::Out;
use std::{collections::VecDeque, sync::Mutex};
struct Script {
    codes: Mutex<VecDeque<i32>>,
    calls: Mutex<Vec<String>>,
}
impl Script {
    fn new(c: &[i32]) -> Self {
        Self {
            codes: Mutex::new(c.iter().copied().collect()),
            calls: Mutex::new(vec![]),
        }
    }
    fn calls(&self) -> Vec<String> {
        self.calls.lock().unwrap().clone()
    }
}
impl Sys for Script {
    fn run(&self, _: &str, _: &[&str]) -> io::Result<Out> {
        panic!("unexpected run")
    }
    fn status(&self, p: &str, a: &[&str]) -> io::Result<Option<i32>> {
        self.calls
            .lock()
            .unwrap()
            .push(format!("{p} {}", a.join(" ")));
        Ok(Some(if p == "launchctl" {
            self.codes.lock().unwrap().pop_front().unwrap_or(0)
        } else {
            0
        }))
    }
}
#[test]
fn waits_for_launchd_to_unload_before_reinstall() {
    let s = Script::new(&[0, 0, 0, 113]);
    assert!(stop(&s, &|_| {}).is_ok());
    assert_eq!(s.calls().len(), 5);
}
#[test]
fn launchd_query_error_is_not_treated_as_unloaded() {
    let s = Script::new(&[99]);
    assert!(stop(&s, &|_| {}).err().unwrap().0.contains("exit 99"));
    assert_eq!(s.calls().len(), 1);
}
#[test]
fn uninstall_wait_failure_keeps_helper_and_plist() {
    let d = tempfile::tempdir().unwrap();
    let h = d.path().join("helper");
    fs::write(&h, "original").unwrap();
    fs::set_permissions(&h, fs::Permissions::from_mode(0o755)).unwrap();
    let s = Script::new(&[0, 99]);
    assert!(uninstall_routing(&s, &d.path().join("state"), &h, &|_| {}).is_err());
    assert_eq!(fs::read_to_string(h).unwrap(), "original");
    assert!(!s
        .calls()
        .iter()
        .any(|c| c.contains("rm -f") || c.contains("restore")));
}
#[test]
fn missing_service_is_idempotent_but_query_errors_are_not() {
    assert!(stop(&Script::new(&[113]), &|_| {}).is_ok());
    assert!(stop(&Script::new(&[5]), &|_| {}).is_err());
}
#[test]
fn reinstall_wait_timeout_does_not_replace_helper_or_bootstrap() {
    let s = Script::new(&[]);
    assert!(install_routing(
        &s,
        Path::new("bin"),
        Path::new("plist"),
        Path::new("absent"),
        &|_| {}
    )
    .is_err());
    assert_eq!(s.calls().len(), 52);
    assert!(!s
        .calls()
        .iter()
        .any(|c| c.contains("install") || c.contains("bootstrap")));
}
#[test]
fn routing_install_restores_existing_state_before_bootstrap() {
    let d = tempfile::tempdir().unwrap();
    let state = d.path().join("state");
    fs::write(&state, "journal").unwrap();
    let s = Script::new(&[113]);
    assert!(install_routing(&s, Path::new("bin"), Path::new("plist"), &state, &|_| {}).is_ok());
    let c = s.calls();
    assert!(c[2].contains("install -S"));
    assert_eq!(c[3], format!("sudo {HELPER} restore"));
    assert_eq!(c[4], format!("sudo rm -f {LEGACY}"));
    assert!(c[5].contains("install -m 644"));
    assert!(c[6].contains("launchctl bootstrap"));
}
#[test]
fn plist_matches_shell_installer() {
    let expected = r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
<key>Label</key><string>local.vpn-split</string>
<key>ProgramArguments</key><array><string>/Library/PrivilegedHelperTools/local.vpn-split</string><string>daemon</string></array>
<key>EnvironmentVariables</key><dict><key>VPN_SPLIT_CONF_DIR</key><string>/Users/test/config</string><key>VPN_SPLIT_UID</key><string>501</string><key>PATH</key><string>/usr/bin:/bin:/usr/sbin:/sbin</string></dict>
<key>RunAtLoad</key><true/><key>KeepAlive</key><true/>
<key>StandardErrorPath</key><string>/var/log/vpn-split.log</string>
</dict></plist>
"#;
    assert_eq!(plist("/Users/test/config", 501), expected);
}
