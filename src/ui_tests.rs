use super::*;

#[test]
fn timeout_stops_the_child_process_group() {
    let dir = tempfile::tempdir().unwrap();
    let args = [
        "--ignored",
        "--exact",
        "ui::tests::slow_worker",
        "--nocapture",
    ]
    .map(String::from);
    let start = Instant::now();
    let (ok, timed_out, raw) = execute(dir.path(), &args, Duration::from_millis(300)).unwrap();
    assert!(!ok);
    assert!(timed_out);
    assert!(start.elapsed() < Duration::from_secs(3));
    sleep(Duration::from_millis(600));
    let pid: i32 = raw
        .lines()
        .find_map(|s| s.strip_prefix("child_pid="))
        .unwrap()
        .parse()
        .unwrap();
    // SAFETY: signal 0 only probes existence; it does not signal the process.
    assert_eq!(unsafe { libc::kill(pid, 0) }, -1);
}

// The child is another copy of the test executable, so this exercises the real
// process supervisor without adding a timeout override to the product CLI.
#[test]
#[ignore]
fn slow_worker() {
    let mut child = Command::new("/bin/sleep").arg("10").spawn().unwrap();
    println!("child_pid={}", child.id());
    child.wait().unwrap();
}

#[test]
fn health_invalid_response_is_not_reported_as_empty_list() {
    let result = summary("health", &[], false, "");
    assert!(result.contains("未完成"));
    assert!(!result.contains("沒有可測試"));
}

#[test]
fn refresh_targets_the_running_plugin_not_the_daily_install() {
    assert_eq!(
        refresh_url(Some("/plugins/vpn-split-qa.1m.sh")),
        "swiftbar://refreshplugin?name=vpn-split-qa"
    );
    assert_eq!(
        refresh_url(Some("/plugins/VPN & QA.1m.sh")),
        "swiftbar://refreshplugin?name=VPN%20%26%20QA"
    );
    assert_eq!(refresh_url(None), "swiftbar://refreshplugin?name=vpn-split");
}
