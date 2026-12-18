# vpn-split Rust Rewrite Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Replace the Bash CLI/daemon and the Python DNS forwarder with one Rust binary that coworkers install from GitHub Releases with one command.

**Architecture:** One `vpn-split` binary, subcommands identical to today plus `install`/`uninstall`. All OS access (netstat, route, ifconfig, dscacheutil, scutil, curl, launchctl) goes through a `Sys` trait so route transactions are unit-tested against a fake routing table; the real impl shells out exactly like the Bash version, which keeps the Python black-box tests' PATH mocks working. The root daemon runs the DNS forwarder on threads in the same process; a DNS thread sends learned IPs to the routing thread over a channel and answers only after the routing thread acks (or 3 s timeout).

**Tech Stack:** Rust stable (1.90), std only plus `libc` (geteuid, signals). No async runtime. Python `unittest` stays as the black-box harness. GitHub Actions `macos-latest`.

**Spec:** Linear DEN-5 (https://linear.app/dennisy/issue/DEN-5). Current behaviour reference: `vpn-split`, `vpn-split-dns`, `lib/routing-service.sh` at commit `b108b44`.

## Global Constraints

- Feature parity: domain, `*.domain`, IPv4, CIDR; split/full; status, info, doctor, check, health, speedtest, routing-plan, restore; manual/scutil/hooks providers.
- Config files unchanged: `~/.config/vpn-split/{hosts.txt,mode,provider.conf}`; state format in `/var/run/vpn-split/state` unchanged (`gw=`, `iface=`, `applied=`, `desired=`, `owned=`, `removed=` lines) so a shell-era journal restores.
- Root always uses `/var/run/vpn-split` and `PATH=/usr/bin:/bin:/usr/sbin:/sbin`; non-root honours `VPN_SPLIT_RUN_DIR`, `VPN_SPLIT_CONF_DIR`, and `PATH`.
- Paths/labels kept: `/Library/PrivilegedHelperTools/local.vpn-split`, `/Library/LaunchDaemons/local.vpn-split.plist`, label `local.vpn-split`, DNS port `53535`, resolver mark `# managed by vpn-split`.
- All user-facing messages keep the existing Traditional Chinese strings verbatim (tests match on them).
- Universal binary (arm64 + x86_64). No IPv6, no signing/notarization.
- SwiftBar plugin stays shell; it is embedded in the binary (`include_str!`) and written out by `install`.

## Review Focus

1. Daemon killed mid-transaction (`applied=pending`) then restarted by launchd → recovery runs before any new plan; test `recovers_pending_journal_on_start` (Task 4).
2. VPN reconnect binds a new route to `en0` while gateway is the VPN → route deleted immediately, transaction rolled back; test `add_rejects_route_bound_to_wrong_iface` (Task 4).
3. DNS forwarder must be listening before `/etc/resolver/*` files are written, and files removed on any exit path (incl. SIGTERM); test `resolvers_written_only_after_listener_bound` (Task 6).
4. Upgrading over the shell install with an applied split → old journal restored by the new binary, `local.vpn-split-dns` and stale resolver files gone; test `upgrade_from_shell_install_cleans_dns_helper` (Task 8).
5. Wildcard IP that conflicts with an existing /32 (e.g. VPN endpoint) → skipped, DNS still answers without waiting 3 s; test `conflicting_learned_ip_acks_immediately` (Task 6).

---

## File Structure

```
Cargo.toml
src/main.rs          arg dispatch, usage, exit codes
src/entry.rs         valid_ip/cidr/domain/wildcard, normalize, canonical
src/config.rs        Paths, hosts/mode/provider read+write, secure_config, owner checks
src/sys.rs           trait Sys + RealSys (Command with PATH policy) + FakeSys (cfg(test))
src/routes.rs        RouteTable parse (netstat), exact_route, conflicts, tunnel detection
src/journal.rs       State file read/append/atomic rewrite
src/txn.rs           apply_split, add_targets, restore_routes
src/dns/wire.rs      read_name, question, a_records, servfail
src/dns/upstream.rs  parse scutil --dns, failure-ordered upstreams, exchange (UDP→TCP)
src/dns/server.rs    UDP+TCP listeners, learn → channel → ack
src/daemon.rs        lock, signal cleanup, main loop, resolver files
src/diag.rs          info, status render, check, health, speedtest, doctor
src/install.rs       install/uninstall, plist, launchd wait, shell-upgrade migration
menu/vpn-split.1m.sh moved from repo root, embedded
scripts/install.sh   curl one-liner: download release, verify sha256, run `install`
.github/workflows/check.yml, release.yml
tests/test_integration.py  retargeted via VPN_SPLIT_CLI; `source`-based cases removed (ported to Rust)
```

Deleted at the end (Task 9): `vpn-split`, `vpn-split-dns`, `lib/routing-service.sh`, `install.command`, `uninstall.command`, `tests/test.sh`, `tests/test_dns.py`.

---

### Task 1: Crate scaffold + entry parsing

**Files:** Create `Cargo.toml`, `src/main.rs`, `src/entry.rs`. Modify `Makefile`, `.github/workflows/check.yml`, `.gitignore` (`/target`).

**Produces:** `entry::{valid_ip, valid_cidr, valid_domain, valid_wildcard}(&str) -> bool`, `entry::normalize(&str) -> Result<String, String>`, `entry::canonical(&str) -> Option<String>` (`"10.1.2.3/8"` → `"10.0.0.0/8"`, `"1.2.3.4"` → `"1.2.3.4/32"`).

- [ ] Port every validation case from `tests/test.sh` (leading zeros rejected, `256.x` rejected, all-numeric domain rejected, label 64 chars rejected, `HTTPS://EXAMPLE.com:443/a` → `example.com`, `*.Example.COM` → `*.example.com`) as `#[test]`s in `entry.rs`; run `cargo test` → FAIL.
- [ ] Implement; `cargo test` → PASS.
- [ ] `Makefile`: `test` runs `cargo test` then the Python suites; CI installs nothing extra (Rust preinstalled on macos runners).
- [ ] Commit `feat(rust): scaffold crate with entry validation (DEN-5)`.

### Task 2: Config + editing commands

**Files:** Create `src/config.rs`. Modify `src/main.rs`, `tests/test_integration.py`.

**Consumes:** Task 1 `normalize`. **Produces:** `Paths::from_env(euid) -> Paths`, `config::entries(&Paths) -> Result<Vec<String>, String>`, `config::mode(&Paths) -> Mode`, `config::provider(&Paths) -> Result<Provider, String>` (`enum Provider { Manual, Scutil(String), Hooks{start, stop} }`), `config::secure_config(&Paths, uid) -> Result<(), String>`.

- [ ] Point `test_integration.py` at `os.environ.get("VPN_SPLIT_CLI", ROOT/"target/debug/vpn-split")`; mark `source`-based tests `@unittest.skip("ported to Rust")` and list each one in a Rust test with the same name.
- [ ] Rust tests: `secure_config_rejects_symlinks_and_writable_files`, `config_failure_is_atomic`, root owner-mismatch reads fail (`清單擁有者不符`).
- [ ] Implement `add/remove/rm/list/ls/mode/config/connect/disconnect`; writes are temp-file + rename, mode 600; root reads check the **opened** fd's owner (`File::metadata`).
- [ ] `cargo build && python3 tests/test_integration.py` — config/hooks tests PASS.
- [ ] Commit.

### Task 3: Sys trait, route table, tunnel detection

**Files:** Create `src/sys.rs`, `src/routes.rs`.

**Produces:** `trait Sys { fn run(&self, prog: &str, args: &[&str]) -> io::Result<Output>; }`, `RealSys::new(euid)`, `FakeSys` (scripted route table that `route add/delete` mutate, failure injection per target). `RouteTable::parse(netstat: &str) -> Vec<Route{dest, gw, iface}>` (expands `0/1`, `128.0/1`, `default`; skips `I`-flag rows), `routes::tunnel(&dyn Sys, &Journal) -> TunnelResult { Ok(gw, iface) | None | Ambiguous }`.

- [ ] Tests: `real_tunnel_parser_rejects_mismatched_halves`, `interface_scoped_defaults_do_not_count_as_default_route`, compressed destinations (`10.8/16` → `10.8.0.0/16`).
- [ ] Implement; add `routing-plan` and `doctor` subcommands.
- [ ] Python tests touching routing-plan/doctor PASS. Commit.

### Task 4: Route transaction

**Files:** Create `src/journal.rs`, `src/txn.rs`.

**Consumes:** Task 3. **Produces:** `txn::apply_split(sys, paths, gw, iface, learned: &[Ipv4Addr]) -> Result<Applied, String>`, `txn::restore_routes(sys, paths) -> Result<(), String>`.

Port `apply_split`/`add_targets`/`restore_routes` line-for-line in semantics: journal before mutation; `/1` halves restored before host routes are removed; only routes still matching `gw iface` are touched; incremental add when only additions.

- [ ] Tests against `FakeSys` (acceptance list): `add_failure_rolls_back`, `delete_half_failure_rolls_back`, `journal_write_failure_rolls_back` (read-only run dir), `recovers_pending_journal_on_start`, `conflicting_route_is_never_overwritten`, `add_rejects_route_bound_to_wrong_iface`, `failed_route_query_preserves_recovery_journal`, `pure_additions_extend_without_rebuild`, `shell_era_state_file_restores` (fixture copied from a real shell journal).
- [ ] Implement; `cargo test txn` PASS. Commit.

### Task 5: DNS wire + upstreams

**Files:** Create `src/dns/wire.rs`, `src/dns/upstream.rs`.

**Produces:** `wire::question(&[u8]) -> Result<(String, usize)>`, `wire::a_records(&[u8]) -> Vec<Ipv4Addr>`, `wire::servfail(&[u8]) -> Option<Vec<u8>>`, `upstream::parse(scutil_text, name, own_port) -> Vec<IpAddr>`, `Upstreams` (10 s cache, keeps last text on timeout, failed servers last for 60 s), `upstream::exchange(server, query) -> io::Result<Vec<u8>>`.

- [ ] Port all 11 cases from `tests/test_dns.py` (compression loop > 16 hops rejected, own-port resolver skipped, longest split-DNS domain wins). FAIL → implement → PASS. Commit.

### Task 6: Daemon with in-process forwarder

**Files:** Create `src/dns/server.rs`, `src/daemon.rs`.

**Consumes:** Tasks 2–5. **Produces:** `daemon::run(sys, paths) -> Result<(), String>`; `vpn-split restore`.

Threads: routing loop (owns all route mutation; wakes on 5 s tick or channel message), UDP listener, TCP listener. Learn message = `(name, Vec<Ipv4Addr>, Sender<()>)`; routing thread runs `apply_split` with the new learned set then acks. In split mode the DNS thread waits ≤ 3 s for the ack; in full mode it doesn't wait. Learned pairs are still appended to `$RUN_DIR/learned` (status reads them).

- [ ] Tests: `resolvers_written_only_after_listener_bound`, `resolver_files_without_mark_are_untouched`, `conflicting_learned_ip_acks_immediately`, `answer_sent_after_route_added` (FakeSys records order of `route add` vs socket send), lock file with live pid refuses second daemon.
- [ ] SIGTERM/SIGINT/SIGHUP set an `AtomicBool`; cleanup (remove resolver files, restore routes, release lock) runs on every exit path.
- [ ] Manual smoke as root on a test VPN: `sudo target/debug/vpn-split daemon`, add `*.example.com`, `dig @127.0.0.1 -p 53535 a.example.com` then `route -n get` → utun. Commit.

### Task 7: Diagnostics

**Files:** Create `src/diag.rs`.

- [ ] Implement `info`, `status`, `check`, `health`, `speedtest [direct|vpn]` with identical key=value output and rendered text; curl invoked with the same flags (proxy env stripped, `--interface if!<iface>`).
- [ ] All remaining non-installer Python integration tests PASS against the Rust binary; `vpn-split.1m.sh` menu tests PASS with `VPN_SPLIT_BIN` set to the Rust binary. Commit.

### Task 8: Installer

**Files:** Create `src/install.rs`; move `vpn-split.1m.sh` → `menu/`.

**Produces:** `vpn-split install [--routing]`, `vpn-split uninstall [--routing]` (run as normal user; sudo only for root steps).

- [ ] Ported tests: `waits_for_launchd_to_unload_before_reinstall`, `launchd_query_error_is_not_treated_as_unloaded`, `uninstall_wait_failure_keeps_helper_and_plist`, `reinstall_wait_timeout_does_not_replace_helper_or_bootstrap`, `installer_seeds_defaults_only_when_hosts_file_is_absent`, `sandbox_install_upgrade_uninstall`, `upgrade_from_shell_install_cleans_dns_helper`.
- [ ] Install copies `current_exe()` to `~/.local/bin/vpn-split` and (with `--routing`) to the helper path via `sudo install -S -m 755 -o root -g wheel`; plist identical to today's. Upgrade: bootout → wait → `sudo <new helper> restore` → `sudo rm -f /Library/PrivilegedHelperTools/local.vpn-split-dns ~/.local/bin/vpn-split-dns` → bootstrap. Commit.

### Task 9: Release pipeline + cleanup

**Files:** Create `.github/workflows/release.yml`, `scripts/install.sh`. Modify `README.md`, `check.yml`, `Makefile`. Delete the shell/Python implementation files listed above.

- [ ] `release.yml` on tag `v*`: build `aarch64-apple-darwin` + `x86_64-apple-darwin`, `lipo -create`, tar `vpn-split-macos-universal.tar.gz` + `.sha256`, upload with `install.sh` via `gh release create`.
- [ ] `install.sh`: `curl -fsSL https://github.com/dennisyang101/vpn-split/releases/latest/download/install.sh | bash -s -- [--routing]`; downloads to `mktemp -d`, verifies sha256, strips quarantine (`xattr -d com.apple.quarantine`), runs `./vpn-split install "$@"`.
- [ ] `check.yml`: `cargo fmt --check`, `cargo clippy -- -D warnings`, `cargo test`, `cargo build`, Python suite, `shellcheck menu/vpn-split.1m.sh scripts/install.sh`.
- [ ] README: install/upgrade/uninstall for coworkers. Commit; tag `v0.1.0-rc1` and verify on a clean user account (no Xcode CLT).
