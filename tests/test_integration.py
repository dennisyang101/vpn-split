"""Sandboxed CLI, menu, installer, and trust-boundary checks. No external network operations."""

import fcntl
import http.server
import os
import shlex
import subprocess
import tempfile
import threading
import time
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
CLI = Path(os.environ.get("VPN_SPLIT_CLI", ROOT / "target/debug/vpn-split")).resolve()


class Integration(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory(prefix="vpn-split-integration-", dir=os.environ.get("TMPDIR"))
        self.addCleanup(self.temp.cleanup)
        self.base = Path(self.temp.name).resolve()
        self.home = self.base / "home with 'quote"
        self.conf = self.home / ".config/vpn-split"
        self.bin = self.base / "mocks"
        self.plugin = self.home / "menu plugins"
        self.conf.mkdir(parents=True)
        self.bin.mkdir()
        self.env = dict(os.environ, HOME=str(self.home), VPN_SPLIT_CONF_DIR=str(self.conf),
                        VPN_SPLIT_UID=str(os.getuid()), PLUGIN_DIR=str(self.plugin),
                        VPN_SPLIT_RUN_DIR=str(self.base / "run"),
                        CALL_LOG=str(self.base / "calls"), PATH=f"{self.bin}:{os.environ['PATH']}",
                        CURL_MODE="fail", VPN_MODE="none")
        self.script("defaults", 'printf "%s\\n" "$PLUGIN_DIR"')
        self.script("sudo", 'printf "sudo\\n" >> "$CALL_LOG"; exit 99')
        self.script("launchctl", 'printf "launchctl\\n" >> "$CALL_LOG"; exit 99')
        self.script("ipconfig", 'printf "192.0.2.44\\n"')
        self.script("dscacheutil", 'printf "ip_address: 203.0.113.20\\n"')
        self.script("netstat", '''[ "${NETSTAT_FAIL:-no}" != yes ] || exit 1
[ "$VPN_MODE" != none ] || exit 0
printf 'Routing tables\nInternet:\nDestination Gateway Flags Netif Expire\n0/1 10.8.0.1 UGSc utun7\n'
if [ "$VPN_MODE" = mismatch ]; then printf '128.0/1 10.9.0.1 UGSc utun8\n'; else printf '128.0/1 10.8.0.1 UGSc utun7\n'; fi''')
        self.script("ifconfig", "printf 'utun7: flags=8051<UP,POINTOPOINT,RUNNING>\\n    inet 10.8.0.2 --> 10.8.0.1 netmask 0xffffffff\\n'")
        self.script("route", '''if [ "$1 $2" = '-n get' ]; then printf 'interface: en0\n'; else printf 'unexpected route mutation\n' >> "$CALL_LOG"; exit 99; fi''')
        self.script("scutil", '''printf '%s\n' "$*" >> "$CALL_LOG"
[ "$1 $2" != '--nc status' ] || printf 'Disconnected\n' ''')
        self.script("curl", '''case "$CURL_MODE" in
 probe) printf 'ip=203.0.113.7\nVS_REMOTE 198.51.100.8 0.025\n';;
 httpfail) printf '10000000 1.0 198.51.100.8 503';;
 *) exit 7;; esac''')

    def script(self, name, body):
        path = self.bin / name
        path.write_text("#!/bin/sh\n" + body + "\n")
        path.chmod(0o755)
        return path

    def installer(self, verb, *args):
        return [str(CLI), verb, *args]

    def run_cli(self, *args, ok=True):
        result = subprocess.run([str(CLI), *args], env=self.env, capture_output=True, text=True, timeout=15, check=False)
        if ok:
            self.assertEqual(result.returncode, 0, result.stderr)
        else:
            self.assertNotEqual(result.returncode, 0)
        return result

    def transfer_dialog(self, content="new.example\n", reply="confirm"):
        source = self.base / "transfer with 'quotes.txt"
        source.write_text(content)
        self.env.update(TRANSFER_PATH=str(source), TRANSFER_REPLY=reply)
        self.env.pop("SWIFTBAR", None)
        self.script("osascript", '''case "$*" in
 *'choose file'*)
  [ "$TRANSFER_REPLY" != cancel-file ] || { printf 'cancelled-transfer\\n'; exit 0; }
  printf 'selected-transfer:%s\\n' "$TRANSFER_PATH";;
 *'confirmed-transfer'*)
  [ "$TRANSFER_REPLY" != cancel-confirm ] || { printf 'cancelled-transfer\\n'; exit 0; }
  [ "$TRANSFER_REPLY" != empty-confirm ] || exit 0
  [ "$TRANSFER_REPLY" != changed ] || printf 'concurrent.example\\n' > "$VPN_SPLIT_CONF_DIR/hosts.txt"
  printf 'confirmed-transfer\\n';;
 *) exit 1;;
esac''')
        return source

    def test_ui_import_previews_and_merges_without_terminal_output(self):
        (self.conf / "hosts.txt").write_text("# retained\nexisting.example\n")
        self.transfer_dialog("HTTPS://EXISTING.EXAMPLE/path\nnew.example\nnew.example\n")
        res = self.run_cli("ui", "import")
        self.assertEqual((res.stdout, res.stderr), ("", ""))
        self.assertEqual((self.conf / "hosts.txt").read_text(), "# retained\nexisting.example\nnew.example\n")
        rendered = self.run_cli("ui", "render").stdout
        self.assertIn("新增 1", rendered)
        self.assertIn("重複 2", rendered)
        self.assertNotIn("已套用", rendered)

    def test_ui_import_cancel_at_either_dialog_preserves_data_and_result(self):
        self.run_cli("ui", "add", "existing.example")
        before = (self.conf / "hosts.txt").read_bytes()
        result = (self.conf / ".ui/result").read_bytes()
        for reply in ("cancel-file", "cancel-confirm"):
            with self.subTest(reply=reply):
                self.transfer_dialog(reply=reply)
                self.run_cli("ui", "import")
                self.assertEqual((self.conf / "hosts.txt").read_bytes(), before)
                self.assertEqual((self.conf / ".ui/result").read_bytes(), result)

    def test_ui_import_invalid_stale_or_empty_confirmation_never_writes(self):
        for content, reply, reason in (("new.example\nbad!\n", "confirm", "第 2 行"),
                                        ("new.example\n", "changed", "清單已變更"),
                                        ("new.example\n", "empty-confirm", "確認")):
            with self.subTest(reply=reply):
                (self.conf / "hosts.txt").write_text("existing.example\n")
                self.transfer_dialog(content, reply)
                self.run_cli("ui", "import")
                self.assertNotIn("new.example", (self.conf / "hosts.txt").read_text())
                self.assertIn(reason, self.run_cli("ui", "render").stdout)

    def test_ui_export_overwrite_requires_explicit_confirmation(self):
        self.run_cli("add", "example.org", "*.example.com", "192.0.2.0/24")
        dest = self.transfer_dialog("existing backup", "cancel-confirm")
        self.run_cli("ui", "export")
        self.assertEqual(dest.read_text(), "existing backup")
        self.env["TRANSFER_REPLY"] = "confirm"
        self.run_cli("ui", "export")
        self.assertEqual(dest.read_text(), "example.org\n*.example.com\n192.0.2.0/24\n")
        self.assertIn("匯出 3", self.run_cli("ui", "render").stdout)

    def test_ui_import_external_mode_is_readonly_even_when_called_directly(self):
        self.observed_warp_fixtures()
        self.transfer_dialog()
        self.run_cli("ui", "import")
        self.assertFalse((self.conf / "hosts.txt").exists())
        self.assertIn("唯讀", self.run_cli("ui", "render").stdout)

    def test_menu_transfer_actions_obey_readonly_policy(self):
        normal = self.menu()
        for label, action in (("匯入清單…", "import"), ("匯出清單…", "export")):
            line = next(s for s in normal.splitlines() if s.startswith(label))
            self.assertIn(f'param1="{action}"', line)
            self.assertIn("terminal=false", line)
        external = self.menu(routing_kind="external")
        line = next(s for s in external.splitlines() if s.startswith("匯入清單"))
        self.assertIn("disabled=true", line)
        self.assertNotIn("bash=", line)
        self.assertIn('param1="export"', external)

    def test_release_archive_excludes_appledouble_and_extended_metadata(self):
        import tarfile
        package = self.base / "package with 'quotes"
        package.mkdir()
        binary = package / "vpn-split"
        binary.write_bytes(b"release binary fixture")
        subprocess.run(["/usr/bin/xattr", "-w", "local.vpn-split.test", "metadata", str(binary)], check=True)
        result = subprocess.run(["make", "archive", f"ARCHIVE_DIR={package}"], cwd=ROOT,
                                capture_output=True, text=True, check=False)
        self.assertEqual(result.returncode, 0, result.stderr)
        with tarfile.open(package / "vpn-split-macos-universal.tar.gz") as archive:
            members = archive.getmembers()
            self.assertEqual([member.name for member in members], ["vpn-split"])
            self.assertTrue(members[0].isfile())
            self.assertEqual(members[0].pax_headers, {})
            self.assertEqual(archive.extractfile(members[0]).read(), b"release binary fixture")

    def test_update_render_is_local_and_preserves_unrelated_result(self):
        self.run_cli("ui", "add", "existing.example")
        before = (self.conf / ".ui/result").read_bytes()
        out = self.run_cli("update", "render").stdout
        self.assertIn("尚未檢查更新", out)
        self.assertEqual((self.conf / ".ui/result").read_bytes(), before)
        self.assertFalse((self.base / "calls").exists())

    def test_update_busy_and_interrupted_states_are_truthful(self):
        directory = self.conf / ".update"
        directory.mkdir(mode=0o700)
        import json
        state = {"checked_at": 123, "status": "running", "message": "", "selection": None}
        (directory / "state.json").write_text(json.dumps(state))
        with (directory / "lock").open("w") as lock:
            fcntl.flock(lock, fcntl.LOCK_EX)
            self.assertIn("更新操作進行中", self.run_cli("update", "render").stdout)
            self.run_cli("__update-worker", "check")
            self.assertEqual(json.loads((directory / "state.json").read_text()), state)
        out = self.run_cli("update", "render").stdout
        self.assertIn("中斷", out)
        self.assertIn("123", out)
        self.assertFalse((self.base / "calls").exists())

    def test_update_cancel_pins_exact_version_and_preserves_install_and_selection(self):
        import json
        self.run_cli("ui", "add", "existing.example")
        before = (self.conf / ".ui/result").read_bytes()
        directory = self.conf / ".update"
        directory.mkdir(mode=0o700)
        version = "0.6.0"
        names = ["vpn-split-macos-universal.tar.gz", "vpn-split-macos-universal.tar.gz.sha256"]
        assets = [{"id": i + 7, "name": name, "size": 123,
                   "browser_download_url": f"https://github.com/dennisyang101/vpn-split/releases/download/v{version}/{name}"}
                  for i, name in enumerate(names)]
        selection = {"version": version, "release_id": 42, "archive": assets[0], "checksum": assets[1]}
        state = {"checked_at": 123, "status": "new", "message": "new", "selection": selection}
        (directory / "state.json").write_text(json.dumps(state))
        self.script("osascript", 'printf "%s\\n" "$@" > "$CALL_LOG"; exit 1')
        self.run_cli("__update-worker", "install")
        dialog = (self.base / "calls").read_text()
        self.assertIn("安裝 vpn-split 0.6.0", dialog)
        self.assertIn("vpn-split 更新", dialog)
        self.assertEqual(dialog.splitlines()[-1], "安裝")
        self.assertIn("各要求一次管理員授權", dialog)
        self.assertNotIn("administrator privileges", dialog)
        after = json.loads((directory / "state.json").read_text())
        self.assertEqual(after["selection"], selection)
        self.assertEqual(after["checked_at"], 123)
        self.assertEqual(after["status"], "cancelled")
        self.assertIn("已取消", self.run_cli("update", "render").stdout)
        self.assertEqual((self.conf / ".ui/result").read_bytes(), before)

    def test_recovery_cancel_uses_recovery_dialog_and_preserves_installation(self):
        import json
        self.run_cli("ui", "add", "existing.example")
        hosts = (self.conf / "hosts.txt").read_bytes()
        result = (self.conf / ".ui/result").read_bytes()
        binary = CLI.read_bytes()
        self.script("osascript", 'printf "%s\\n" "$@" > "$CALL_LOG"; exit 1')
        self.run_cli("__update-worker", "recover")
        dialog = (self.base / "calls").read_text()
        self.assertIn("vpn-split 復原更新", dialog)
        self.assertIn("還原原版本", dialog)
        self.assertIn("既有設定將保留", dialog)
        self.assertIn("不會下載新版", dialog)
        self.assertIn("復原", dialog.splitlines()[-1])
        self.assertNotIn("安裝 vpn-split", dialog)
        self.assertNotIn("administrator privileges", dialog)
        state = json.loads((self.conf / ".update/state.json").read_text())
        self.assertEqual(state["status"], "cancelled")
        self.assertEqual(state["message"], "已取消復原，未變更安裝")
        self.assertEqual((self.conf / "hosts.txt").read_bytes(), hosts)
        self.assertEqual((self.conf / ".ui/result").read_bytes(), result)
        self.assertEqual(CLI.read_bytes(), binary)

    def test_update_internal_privileged_commands_refuse_unprivileged_callers(self):
        self.run_cli("__update-root", "{}", "{}", "install", ok=False)
        self.run_cli("__update-recover", ok=False)
        self.run_cli("__update-finalize", "0" * 64, ok=False)
        self.assertFalse((self.base / "calls").exists())

    def test_update_render_and_check_discover_other_config_installation_journal(self):
        install_dir = self.base / "installed-bin"
        install_dir.mkdir()
        txn = install_dir / ".vpn-split-update"
        txn.mkdir(mode=0o700)
        (txn / "journal.json").write_text("{}")
        (txn / "journal.json").chmod(0o600)
        self.env["VPN_SPLIT_BIN_DIR"] = str(install_dir)
        self.assertIn("安裝尚待復原", self.run_cli("update", "render").stdout)
        self.run_cli("__update-worker", "check")
        self.assertIn("未查詢網路", (self.conf / ".update/state.json").read_text())
        self.assertTrue((txn / "journal.json").exists())

    def test_update_install_without_selection_never_downloads_or_authorizes(self):
        self.run_cli("__update-worker", "install")
        self.assertIn("先檢查更新", self.run_cli("update", "render").stdout)
        self.assertFalse((self.base / "calls").exists())

    def update_children(self, out):
        lines = out.splitlines()
        self.assertEqual(lines.count("版本與更新"), 1, out)
        index = lines.index("版本與更新")
        self.assertEqual(lines[index - 1], "---")
        children = lines[index + 1:]
        self.assertTrue(children)
        for line in children:
            self.assertTrue(line.startswith("--"), line)
        return [line[2:] for line in children]

    def test_menu_update_submenu_preserves_render_and_action_attributes(self):
        menu = self.base / 'menu with \'single\' and "double" quotes'
        menu.write_bytes((ROOT / "menu/vpn-split.1m.sh").read_bytes())
        menu.chmod(0o755)
        rendered = ('更新狀態 | disabled=true\n上次檢查：Unix 123 | disabled=true\n'
                    '官方版本與手動下載 | href=https://github.com/dennisyang101/vpn-split/releases\n'
                    '--既有子項 | disabled=true')
        for failed in (False, True):
            with self.subTest(partial_failure=failed):
                fake = self.script('cli with \'single\' and "double" quotes', '''case "$*" in
--version) printf 'vpn-split 1.2.3-rc.1+build.7\\n';;
'ui menu-info') printf 'routing_kind=unverified\\n';;
'ui render') exit 0;;
'update render') printf '%s' ''' + shlex.quote(rendered + "\n") + f'''; exit {int(failed)};;
*) printf 'unexpected command\\n' >> "$CALL_LOG"; exit 99;; esac''')
                result = subprocess.run([str(menu)], env=dict(self.env, VPN_SPLIT_BIN=str(fake)),
                                        capture_output=True, text=True, check=True)
                children = self.update_children(result.stdout)
                expected = ["vpn-split 1.2.3-rc.1+build.7 | disabled=true", *rendered.splitlines()]
                if failed:
                    expected.append("更新狀態未知 | disabled=true")
                # Compare the complete payload, not just parsed/selected attributes.
                quoted = '"' + str(menu).replace('\\', '\\\\').replace('"', '\\"') + '"'
                for label, verb in (("檢查更新…", "check"), ("安裝已選取的更新…", "install"),
                                    ("復原中斷的更新…", "recover")):
                    expected.append(f"{label} | bash={quoted} param1=update param2={verb} terminal=false refresh=true")
                self.assertEqual(children, expected)
                self.assertIn("診斷", result.stdout.splitlines())
                self.assertFalse((self.base / "calls").exists())

    def test_menu_update_submenu_real_local_states(self):
        import json
        directory = self.conf / ".update"
        directory.mkdir(mode=0o700)
        state = {"checked_at": 123, "status": "running", "message": "", "selection": None}
        (directory / "state.json").write_text(json.dumps(state))
        env = dict(self.env, VPN_SPLIT_BIN=str(CLI))

        def render():
            result = subprocess.run([str(ROOT / "menu/vpn-split.1m.sh")], env=env,
                                    capture_output=True, text=True, timeout=15, check=True)
            children = self.update_children(result.stdout)
            self.assertTrue(any(line.startswith("上次檢查：Unix 123") for line in children))
            self.assertIn("官方版本與手動下載 | href=https://github.com/dennisyang101/vpn-split/releases", children)
            return "\n".join(children)

        # Prevent unrelated network-state workers: the menu exits on invalid config.
        (self.conf / "provider.conf").write_text("invalid config\n")
        with (directory / "lock").open("w") as lock:
            fcntl.flock(lock, fcntl.LOCK_EX)
            self.assertIn("更新操作進行中", render())
        self.assertIn("上次更新操作中斷", render())
        state["recovery_required"] = True
        (directory / "state.json").write_text(json.dumps(state))
        self.assertIn("安裝尚待復原", render())
        self.assertFalse((self.base / "calls").exists())

    def test_menu_version_footer_survives_state_errors_and_never_checks_releases(self):
        fake = self.script("version-cli", '''case "$*" in
--version) printf 'vpn-split 0.5.0\\n';;
'update render') printf '尚未檢查更新 | disabled=true\\n';;
'ui render') exit 0;;
*) exit 1;; esac''')
        env = dict(self.env, VPN_SPLIT_BIN=str(fake))
        out = subprocess.run([str(ROOT / "menu/vpn-split.1m.sh")], env=env,
                             capture_output=True, text=True, check=True).stdout
        children = self.update_children(out)
        self.assertEqual(children[0], "vpn-split 0.5.0 | disabled=true")
        self.assertIn("尚未檢查更新 | disabled=true", children)
        self.assertIn("檢查更新", out)
        self.assertIn("param1=update", out)
        self.assertFalse((self.base / "calls").exists())

    def test_menu_known_version_survives_unrepresentable_config_and_self(self):
        fake = self.script("safe-version-cli", "printf 'vpn-split 0.5.0\\n'")
        for suffix in ("|injection", "\ninjection", "\rinjection", "|", "\n"):
            for field in ("config", "self", "directory", "bin"):
                menu = ROOT / "menu/vpn-split.1m.sh"
                env = dict(self.env, VPN_SPLIT_BIN=str(fake))
                if field == "bin":
                    unsafe_bin = self.script("cli" + suffix, "printf 'vpn-split 0.5.0\\n'")
                    env["VPN_SPLIT_BIN"] = str(unsafe_bin)
                elif field == "config":
                    env["VPN_SPLIT_CONF_DIR"] = str(self.base / ("config" + suffix))
                else:
                    if field == "directory":
                        directory = self.base / ("directory" + suffix)
                        directory.mkdir()
                        menu = directory / "menu"
                    else:
                        menu = self.base / ("menu" + suffix)
                    menu.write_bytes((ROOT / "menu/vpn-split.1m.sh").read_bytes())
                    menu.chmod(0o755)
                result = subprocess.run([str(menu)], env=env, capture_output=True, text=True, check=False)
                self.assertEqual(result.returncode, 1)
                self.assertEqual(self.update_children(result.stdout), ["vpn-split 0.5.0 | disabled=true"])
                self.assertNotIn("bash=", result.stdout)
                self.assertNotIn("injection", result.stdout)

    def test_menu_version_unknown_when_cli_missing_or_malformed(self):
        for value in (None, "not a version", "vpn-split 1.2.3 | bash=evil", "vpn-split 01.2.3", "vpn-split 1.2.3-01", "vpn-split 1.2.3+dev..test"):
            fake = self.bin / "missing-cli"
            if value is not None:
                fake = self.script("bad-version-cli", f"printf '%s\\n' {shlex.quote(value)}")
            env = dict(self.env, VPN_SPLIT_BIN=str(fake))
            out = subprocess.run([str(ROOT / "menu/vpn-split.1m.sh")], env=env,
                                 capture_output=True, text=True, check=True).stdout
            self.assertEqual(self.update_children(out), ["版本未知 | disabled=true"])
            self.assertNotIn("bash=evil", out)

    def test_daemon_refuses_non_root_caller(self):
        self.run_cli("daemon", ok=False)
        self.assertFalse((self.base / "calls").exists())

    def test_restore_refuses_non_root_caller(self):
        self.run_cli("restore", ok=False)
        self.assertFalse((self.base / "calls").exists())

    def test_info_renders_scutil_state_with_failed_probe(self):
        self.run_cli("config", "scutil", "Office VPN (work)")
        self.script("scutil", "printf 'Not Connected\\n'")
        info = self.run_cli("info").stdout
        self.assertIn("connected=unknown\n", info)
        self.assertIn("current_ip=\n", info)
        self.assertIn("  目前路徑：取得失敗\n", self.run_cli("status").stdout)

    def test_info_preserves_text_protocol_and_domain_order(self):
        self.script("dscacheutil", '''case "$*" in
*unresolved.example*) exit 1;;
*) printf 'ip_address: 203.0.113.20\\n';;
esac''')
        self.run_cli("add", "example.org", "*.stg.example", "192.0.2.5", "unresolved.example")
        self.assertEqual(self.run_cli("info").stdout, (
            "routing_supported=no\nrouting_kind=unverified\nprovider=manual\nconnected=no\n"
            "iface=\nmode=split\napplied_mode=none\ndaemon=stopped\n"
            "lan_if=en0\nlan_ip=192.0.2.44\ncurrent_ip=\ncurrent_iface=\ncurrent_ms=\nvpn_ip=\n"
            "domain=example.org direct 203.0.113.20\ndomain=*.stg.example wildcard 0\n"
            "domain=192.0.2.5 direct 192.0.2.5\ndomain=unresolved.example unknown -\n"
        ))

    def test_hooks_are_explicit_and_status_does_not_connect(self):
        start = self.script("start hook", 'printf "start\\n" >> "$CALL_LOG"')
        stop = self.script("stop hook", 'printf "stop\\n" >> "$CALL_LOG"')
        self.run_cli("config", "hooks", str(start), str(stop))
        self.run_cli("status")
        self.assertFalse((self.base / "calls").exists())
        self.run_cli("connect")
        self.run_cli("disconnect")
        self.assertEqual((self.base / "calls").read_text(), "start\nstop\n")

    def test_scutil_connect_passes_exact_service_name(self):
        self.run_cli("config", "scutil", "Office VPN (work)")
        self.run_cli("connect")
        self.run_cli("disconnect")
        self.assertEqual((self.base / "calls").read_text(),
                         "--nc start Office VPN (work)\n--nc stop Office VPN (work)\n")

    def test_manual_provider_refuses_connect(self):
        result = self.run_cli("connect", ok=False)
        self.assertIn("請在 VPN 客戶端操作連線", result.stderr)

    def test_config_failure_is_atomic(self):
        self.run_cli("config", "manual")
        before = (self.conf / "provider.conf").read_bytes()
        self.run_cli("config", "hooks", "/missing/start", "/missing/stop", ok=False)
        self.assertEqual((self.conf / "provider.conf").read_bytes(), before)
        self.run_cli("config", "scutil", "first\nkind=hooks", ok=False)
        self.assertEqual((self.conf / "provider.conf").read_bytes(), before)

    def test_no_vpn_menu_and_quoted_actions(self):
        self.run_cli("add", "example.org", "192.0.2.0/24")
        self.wait_network()
        self.env["VPN_SPLIT_BIN"] = str(CLI)
        result = subprocess.run([str(ROOT / "menu/vpn-split.1m.sh")], env=self.env,
                                capture_output=True, text=True, timeout=15, check=False)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("VPN：未連線", result.stdout)
        self.assertIn("目前出口 IP：取得失敗", result.stdout)
        for label in ("手動模式，請至 VPN App 連線", "新增網域或 IP", "編輯清單", "直連測速（最高 250 MB）", "測試清單目標的 HTTPS 連線", "192.0.2.0/24"):
            self.assertIn(label, result.stdout)
        edit = next(line for line in result.stdout.splitlines() if line.startswith("編輯清單"))
        attrs = dict(token.split("=", 1) for token in shlex.split(edit.split("|", 1)[1]))
        self.assertEqual(attrs["param2"], str(self.conf / "hosts.txt"))
        remove = next(line for line in result.stdout.splitlines() if "param1=remove" in line)
        attrs = dict(token.split("=", 1) for token in shlex.split(remove.split("|", 1)[1]))
        self.assertEqual(attrs["bash"], str(ROOT / "menu/vpn-split.1m.sh"))
        self.assertIn(attrs["param2"], ("example.org", "192.0.2.0/24"))

    def menu(self, targets="", **fields):
        info = {"connected": "no", "iface": "", "routing_kind": "unverified", "mode": "split", "applied_mode": "none", "daemon": "stopped",
                "provider": "manual", "lan_ip": "192.0.2.44", "current_ip": "203.0.113.7", "current_iface": "en0"}
        info.update(fields)
        text = "".join(f"{k}={v}\n" for k, v in info.items()) + targets
        fake = self.script("menu cli", "printf '%s' " + shlex.quote(text))
        env = dict(self.env, VPN_SPLIT_BIN=str(fake))
        result = subprocess.run([str(ROOT / "menu/vpn-split.1m.sh")], env=env,
                                capture_output=True, text=True, timeout=15, check=False)
        self.assertEqual(result.returncode, 0, result.stderr)
        return result.stdout

    def test_menu_disconnected_is_concise_and_manual_is_not_an_action(self):
        out = self.menu()
        self.assertEqual(out.count("VPN：未連線"), 1)
        self.assertIn("分流：未啟用\n", out)
        self.assertIn("直連出口 IP：203.0.113.7\n", out)
        self.assertIn("尚未新增網域或 IP | disabled=true", out)
        self.assertIn("手動模式，請至 VPN App 連線 | disabled=true", out)
        for unwanted in ('param1="connect"', 'param1="disconnect"', "背景服務", "想要", "對方看到", "VPN 出口 IP"):
            self.assertNotIn(unwanted, out)
        self.assertIn("目前出口 IP：取得失敗", self.menu(current_ip=""))
        self.assertIn("（路徑未確認）", self.menu(current_iface="utun99"))

    def test_menu_modes_use_actual_applied_state(self):
        base = {"connected": "yes", "iface": "utun7", "routing_kind": "managed", "daemon": "running", "vpn_ip": "198.51.100.99"}
        for mode, label, next_mode in (("split", "僅清單目標走 VPN", "full"), ("full", "全部走 VPN", "split")):
            with self.subTest(mode=mode):
                out = self.menu(**base, mode=mode, applied_mode=mode)
                self.assertIn(f"路由模式：{label}\n", out)
                self.assertIn(f"param2={next_mode}", out)
                self.assertIn("手動模式，請至 VPN App 中斷 | disabled=true", out)
                self.assertNotIn('param1="disconnect"', out)
        out = self.menu(**base, mode="full", applied_mode="split")
        self.assertIn("路由模式：僅清單目標走 VPN（待切換）", out)
        self.assertIn("分流：未啟用", self.menu(**base, applied_mode="none"))
        self.assertIn("分流：未啟用", self.menu(connected="yes", applied_mode="split", daemon="stopped"))
        out = self.menu(**base, current_iface="utun7", current_ip="198.51.100.99")
        self.assertEqual(out.count("VPN 出口 IP：198.51.100.99"), 1)
        self.assertNotIn("直連出口 IP", out)
        self.assertIn("VPN 出口 IP：未測得", self.menu(connected="yes", iface="utun7"))

    def test_menu_configured_providers_keep_connection_actions(self):
        for provider in ("scutil", "hooks"):
            for connected, command in (("yes", "disconnect"), ("no", "connect")):
                with self.subTest(provider=provider, connected=connected):
                    out = self.menu(provider=provider, connected=connected)
                    line = next(line for line in out.splitlines() if f'param1="{command}"' in line)
                    attrs = dict(token.split("=", 1) for token in shlex.split(line.split("|", 1)[1]))
                    self.assertEqual(attrs["param1"], command)
                    self.assertEqual(attrs["terminal"], "false")

    def test_menu_diagnostics_are_submenu_actions(self):
        out = self.menu(targets="domain=example.org direct 192.0.2.80\n")
        lines = out.splitlines()
        index = lines.index("診斷")
        expected = (("status", ""), ("health", ""), ("speedtest", "direct"), ("speedtest", "vpn"), ("doctor", ""))
        for line, (command, mode) in zip(lines[index + 1:index + 6], expected):
            self.assertTrue(line.startswith("--"), line)
            attrs = dict(token.split("=", 1) for token in shlex.split(line.split("|", 1)[1]))
            if mode == "vpn":
                self.assertEqual(line, "--VPN 測速（最高 250 MB） | disabled=true")
                continue
            self.assertEqual(attrs["param1"], command)
            if mode:
                self.assertEqual(attrs["param2"], mode)
            self.assertEqual(attrs["terminal"], "false")
        self.assertIn("重新整理 | refresh=true", lines[index + 6:])
        self.assertIn("走 VPN 的網域與 IP", out)
        self.assertIn("✗ example.org\n--目前直連", out)
        self.assertNotIn("尚未新增網域或 IP", out)

    def test_menu_enables_vpn_speedtest_only_for_live_tunnel(self):
        out = self.menu(connected="yes", iface="utun7")
        line = next(line for line in out.splitlines() if line.startswith("--VPN 測速"))
        self.assertIn("param1=speedtest param2=vpn", line)

    def test_menu_keeps_normal_and_disconnected_controls_enabled(self):
        for state in (
            {"connected": "yes", "iface": "utun7", "routing_kind": "managed"},
            {"connected": "no", "iface": "", "routing_kind": "unverified"},
        ):
            with self.subTest(state=state):
                out = self.menu(targets="domain=example.org direct 192.0.2.80\n", **state)
                for prefix in ("設定為", "新增網域或 IP…", "編輯清單", "--從清單移除", "--直連測速"):
                    line = next(row for row in out.splitlines() if row.startswith(prefix))
                    attrs = dict(token.split("=", 1) for token in shlex.split(line.split("|", 1)[1]))
                    self.assertNotEqual(attrs.get("disabled"), "true", line)
                    self.assertIn("bash", attrs, line)
                    self.assertIn("param1", attrs, line)
                self.assertNotIn("清單目前唯讀", out)

    def test_external_menu_disables_actions_without_command_payloads(self):
        out = self.menu(targets="domain=example.org vpn 192.0.2.80\n", connected="yes",
                        iface="utun12", routing_kind="external", daemon="running", applied_mode="split")
        self.assertNotIn("路由模式：", out)
        for prefix in ("路由由 VPN App 管理，", "新增網域或 IP…", "編輯清單", "--無法移除", "--直連測速"):
            line = next(row for row in out.splitlines() if row.startswith(prefix))
            attrs = dict(token.split("=", 1) for token in shlex.split(line.split("|", 1)[1]))
            self.assertEqual(attrs, {"disabled": "true"}, line)
        self.assertIn("--目前走 VPN", out)
        self.assertIn("--伺服器 IP：192.0.2.80", out)
        self.assertIn("param1=speedtest param2=vpn", out)

    def test_menu_requires_cli_with_routing_classification(self):
        out = self.menu(connected="yes", iface="utun12", routing_kind="", routing_supported="no")
        self.assertIn("請一併更新 CLI 與選單", out)
        self.assertNotIn("bash=", out)

    def test_ui_add_result_is_persistent_and_has_no_cli_output(self):
        self.run_cli("ui", "add", "https://example.org/path")
        self.assertEqual(self.run_cli("list").stdout, "example.org\n")
        out = self.run_cli("ui", "render").stdout
        self.assertIn("已新增", out)
        self.assertIn("前", out)
        self.assertNotIn("add:", out)
        self.assertNotIn("https://", out)
        self.assertEqual(out, self.run_cli("ui", "render").stdout)

    def test_ui_invalid_input_is_friendly_and_does_not_corrupt_list(self):
        self.run_cli("add", "example.org")
        self.run_cli("ui", "add", "not a valid domain")
        out = self.run_cli("ui", "render").stdout
        self.assertIn("未能新增", out)
        self.assertIn("請", out)
        self.assertNotIn("vpn-split:", out)
        self.assertEqual(self.run_cli("list").stdout, "example.org\n")

    def test_ui_status_does_not_claim_disconnected_vpn_is_healthy(self):
        self.run_cli("ui", "status")
        out = self.run_cli("ui", "render").stdout
        self.assertIn("VPN 未連線", out)
        self.assertNotIn("connected=", out)
        self.assertNotIn("utun", out)

    def test_ui_speedtest_shows_average_without_interface_details(self):
        self.speed_fixtures()
        self.run_cli("ui", "speedtest", "direct")
        out = self.run_cli("ui", "render").stdout
        self.assertIn("40.0 Mbps", out)
        self.assertIn("持續下載估計", out)
        self.assertIn("speed.cloudflare.com", out)
        self.assertIn("40 MB", out)
        self.assertIn("6.000 s", out)
        self.assertIn("直連", out)
        self.assertNotIn("en0", out)
        self.assertNotIn("bytes", out)

    def test_ui_speedtest_labels_cap_limited_sample_as_short(self):
        self.speed_fixtures()
        self.env["SPEED_OUTPUT"] = "10000000 0.2 198.51.100.8 200 192.0.2.44 0 0 0 0 0"
        self.run_cli("ui", "speedtest", "direct")
        out = self.run_cli("ui", "render").stdout
        self.assertIn("短下載平均", out)
        self.assertNotIn("持續下載估計", out)
        self.assertIn("流量上限", out)

    def test_ui_health_empty_list_is_not_a_successful_website_test(self):
        self.run_cli("ui", "health")
        out = self.run_cli("ui", "render").stdout
        self.assertIn("沒有可測試", out)

    def test_ui_mode_reports_saved_not_applied(self):
        self.run_cli("ui", "mode", "full")
        self.assertEqual(self.run_cli("mode").stdout, "full\n")
        out = self.run_cli("ui", "render").stdout
        self.assertIn("等待", out)
        self.assertNotIn("已套用", out)

    def test_ui_unknown_action_cannot_execute_other_cli_commands(self):
        self.run_cli("ui", "install", "--routing", ok=False)
        self.assertFalse((self.base / "calls").exists())

    def test_ui_health_does_not_show_raw_protocol_or_menu_injection(self):
        self.run_cli("add", "example.org")
        self.script("curl", "printf '203.0.113.20 503 0.2'")
        self.run_cli("ui", "health")
        out = self.run_cli("ui", "render").stdout
        self.assertIn("example.org", out)
        self.assertIn("異常", out)
        self.assertNotIn("HTTPS=", out)
        self.assertNotIn("interface=", out)

    def test_menu_all_normal_actions_avoid_terminal(self):
        out = self.menu(connected="yes", iface="utun7", provider="scutil")
        self.assertNotIn("terminal=true", out)

    def test_ui_failed_health_keeps_per_site_results(self):
        self.run_cli("add", "example.org")
        self.run_cli("ui", "health")
        out = self.run_cli("ui", "render").stdout
        self.assertIn("example.org", out)
        self.assertIn("失敗", out)

    def test_ui_busy_action_does_not_modify_list_or_previous_result(self):
        self.run_cli("ui", "add", "example.org")
        result = self.conf / ".ui/result"
        before = result.read_bytes()
        with (self.conf / ".ui/lock").open("r+") as lockfile:
            fcntl.flock(lockfile, fcntl.LOCK_EX | fcntl.LOCK_NB)
            self.assertIn("進行中", self.run_cli("ui", "render").stdout)
            self.run_cli("ui", "add", "second.example")
            self.assertEqual(result.read_bytes(), before)
        self.assertEqual(self.run_cli("list").stdout, "example.org\n")

    def test_ui_stale_and_interrupted_results_are_not_current_success(self):
        self.run_cli("ui", "add", "example.org")
        result = self.conf / ".ui/result"
        result.write_text(f"{int(time.time()) - 600}\ndone\n上次成功\n")
        self.assertIn("非即時", self.run_cli("ui", "render").stdout)
        result.write_text("1\nrunning\n")
        self.assertIn("中斷", self.run_cli("ui", "render").stdout)
        self.run_cli("ui", "add", "second.example")
        self.assertIn("second.example", self.run_cli("list").stdout)

    def test_ui_technical_text_cannot_inject_menu_attributes(self):
        self.run_cli("ui", "add", "example.org")
        (self.conf / ".ui/result").write_text("1\ndone\nsite | bash=/bad terminal=true\n")
        out = self.run_cli("ui", "render").stdout
        line = next(row for row in out.splitlines() if row.startswith("site"))
        self.assertEqual(line.count("|"), 1)
        self.assertEqual(line.split("|", 1)[1].strip(), "disabled=true")

    def test_ui_remove_cancel_does_not_change_list_or_last_result(self):
        self.run_cli("ui", "add", "example.org")
        before = (self.conf / ".ui/result").read_bytes()
        self.script("osascript", "exit 1")
        self.run_cli("ui", "remove", "example.org")
        self.assertEqual(self.run_cli("list").stdout, "example.org\n")
        self.assertEqual((self.conf / ".ui/result").read_bytes(), before)

    def test_ui_remove_confirmed_updates_list(self):
        self.run_cli("add", "example.org")
        self.script("osascript", "printf 'confirmed-remove\\n'")
        self.run_cli("ui", "remove", "example.org")
        self.assertEqual(self.run_cli("list").stdout, "")
        out = self.run_cli("ui", "render").stdout
        self.assertIn("已從清單移除", out)
        self.assertIn("連線狀態", out)
        self.assertNotIn("儲存", out)
        self.assertNotIn("路由", out)

    def test_ui_remove_requires_explicit_confirmation_not_only_success_exit(self):
        self.run_cli("ui", "add", "example.org")
        self.script("osascript", "exit 0")
        self.run_cli("ui", "remove", "example.org")
        self.assertEqual(self.run_cli("list").stdout, "example.org\n")

    def test_ui_doctor_still_checks_routing_support(self):
        self.run_cli("ui", "doctor")
        out = self.run_cli("ui", "render").stdout
        self.assertIn("無法確認", out)
        self.assertIn("請", out)
        self.assertIn("未偵測到", (self.conf / ".ui/output").read_text())

    def test_ui_interrupted_caller_keeps_supervision_and_duplicate_lock(self):
        started = self.base / "hook-started"
        hook = self.script("slow hook", f"touch {shlex.quote(str(started))}; sleep 1")
        self.run_cli("config", "hooks", str(hook), str(hook))
        caller = subprocess.Popen([str(CLI), "ui", "connect"], env=self.env,
                                  stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        try:
            deadline = time.monotonic() + 5
            while not started.exists() and time.monotonic() < deadline:
                time.sleep(0.02)
            self.assertTrue(started.exists(), "provider hook did not start")
            caller.kill()
            caller.wait(timeout=2)
            self.run_cli("ui", "add", "second.example")
            self.assertEqual(self.run_cli("list").stdout, "")
            deadline = time.monotonic() + 5
            while "進行中" in self.run_cli("ui", "render").stdout and time.monotonic() < deadline:
                time.sleep(0.02)
            self.assertIn("已送出 VPN 連線要求", self.run_cli("ui", "render").stdout)
            self.run_cli("ui", "add", "second.example")
            self.assertEqual(self.run_cli("list").stdout, "second.example\n")
        finally:
            if caller.poll() is None:
                caller.kill()
            caller.wait(timeout=2)

    def test_ui_cache_corruption_is_not_silently_hidden(self):
        self.run_cli("ui", "add", "example.org")
        (self.conf / ".ui/result").write_bytes(b"\xff\xfe")
        self.run_cli("ui", "render", ok=False)
        self.env["VPN_SPLIT_BIN"] = str(CLI)
        out = subprocess.run([str(ROOT / "menu/vpn-split.1m.sh")], env=self.env,
                             capture_output=True, text=True, timeout=15, check=True).stdout
        self.assertIn("無法讀取上次結果", out)

    def test_ui_health_missing_site_result_is_reported_as_incomplete(self):
        self.run_cli("add", "example.org", "second.example")
        self.script("curl", '''case "$*" in
*second.example*) printf 'invalid';;
*) printf '203.0.113.20 200 0.2';;
esac''')
        self.run_cli("ui", "health")
        out = self.run_cli("ui", "render").stdout
        self.assertIn("example.org", out)
        self.assertIn("部分", out)
        self.assertIn("未取得", out)

    def test_ui_completion_dialog_shows_readable_result_without_terminal(self):
        self.speed_fixtures()
        self.env["SWIFTBAR"] = "1"
        self.script("osascript", 'printf "%s\\n" "$@" > "$CALL_LOG"')
        self.run_cli("ui", "speedtest", "direct")
        self.assertTrue((self.base / "calls").exists(), "completion did not present a result")
        dialog = (self.base / "calls").read_text()
        self.assertIn("40.0 Mbps", dialog)
        self.assertNotIn("en0", dialog)

    def test_ui_list_success_does_not_present_completion_dialog(self):
        self.env["SWIFTBAR"] = "1"
        self.env["SWIFTBAR_PLUGIN_PATH"] = "/nonexistent/den-9-test.1m.sh"
        self.script("osascript", '''printf '%s\\n' "$*" >> "$CALL_LOG"
case "$*" in *confirmed-remove*) printf 'confirmed-remove\\n';; esac''')
        self.run_cli("ui", "add", "example.org")
        self.assertFalse((self.base / "calls").exists(), "successful add opened a dialog")
        self.run_cli("ui", "remove", "example.org")
        calls = (self.base / "calls").read_text()
        self.assertIn("confirmed-remove", calls)
        self.assertNotIn("操作結果", calls)
        self.assertEqual(self.run_cli("list").stdout, "")

    def test_ui_list_failure_still_presents_actionable_result(self):
        self.env["SWIFTBAR"] = "1"
        self.env["SWIFTBAR_PLUGIN_PATH"] = "/nonexistent/den-9-test.1m.sh"
        self.script("osascript", 'printf "%s\\n" "$@" > "$CALL_LOG"')
        self.run_cli("ui", "add", "not a domain")
        self.assertIn("未能新增", (self.base / "calls").read_text())
        self.assertEqual(self.run_cli("list").stdout, "")

    def test_ui_duplicate_add_is_not_reported_as_new_item(self):
        self.run_cli("ui", "add", "example.org")
        self.run_cli("ui", "add", "https://example.org/path")
        result = self.run_cli("ui", "render").stdout
        self.assertIn("已在清單中", result)
        self.assertNotIn("已新增", result)

    def menu_candidate(self):
        env = dict(self.env, VPN_SPLIT_BIN=str(CLI))
        return subprocess.run([str(ROOT / "menu/vpn-split.1m.sh")], env=env,
                              capture_output=True, text=True, timeout=2, check=True).stdout

    def wait_network(self):
        deadline = time.monotonic() + 20
        while time.monotonic() < deadline:
            result = self.run_cli("ui", "menu-info").stdout
            if "network_state=updating\n" not in result:
                return result
            time.sleep(0.05)
        self.fail("network worker did not finish")

    def test_menu_list_and_result_do_not_wait_for_network(self):
        self.run_cli("ui", "add", "example.org")
        self.script("curl", 'sleep 5; exit 7')
        self.script("dscacheutil", 'sleep 3; exit 1')
        start = time.monotonic()
        try:
            out = self.menu_candidate()
        except subprocess.TimeoutExpired:
            self.fail("menu waited for network probes instead of rendering the list")
        elapsed = time.monotonic() - start
        self.assertLess(elapsed, 1.5)
        self.assertIn("example.org", out)
        self.assertIn("已新增", out)
        self.assertIn("背景更新中", out)
        # Also wait for the bounded task before the fixture directory is removed.
        self.wait_network()

    def test_menu_network_cache_is_deduplicated_and_tracks_current_list(self):
        self.run_cli("add", "example.org")
        self.script("curl", '''printf 'probe\\n' >> "$CALL_LOG"
sleep 1
printf 'ip=203.0.113.7\\nVS_REMOTE 198.51.100.8 0.025\\n' ''')
        first = self.run_cli("ui", "menu-info").stdout
        self.assertIn("domain=example.org unknown -", first)
        for _ in range(3):
            self.run_cli("ui", "menu-info")
        ready = self.wait_network()
        self.assertIn("network_state=ready\n", ready)
        self.assertIn("current_ip=203.0.113.7", ready)
        self.assertEqual((self.base / "calls").read_text().splitlines(), ["probe"])
        self.run_cli("remove", "example.org")
        self.run_cli("add", "second.example")
        changed = self.run_cli("ui", "menu-info").stdout
        self.assertNotIn("domain=example.org", changed)
        self.assertIn("domain=second.example unknown -", changed)
        self.assertIn("current_ip=\n", changed)
        self.wait_network()

    def test_menu_cold_start_does_not_assume_routing_is_writable(self):
        self.run_cli("add", "example.org")
        self.script("curl", "sleep 1; exit 7")
        out = self.menu_candidate()
        line = next(row for row in out.splitlines() if row.startswith("新增網域或 IP"))
        self.assertIn("disabled=true", line)
        self.assertNotIn("bash=", line)
        self.wait_network()

    def test_menu_unknown_wildcard_count_is_not_zero(self):
        self.run_cli("add", "*.example.org")
        self.script("curl", "sleep 1; exit 7")
        out = self.menu_candidate()
        self.assertNotIn("已學到 0 個 IP", out)
        self.assertIn("數量待查詢", out)
        self.wait_network()

    def test_menu_external_readonly_survives_list_cache_invalidation(self):
        self.observed_warp_fixtures()
        self.run_cli("ui", "menu-info")
        self.wait_network()
        self.run_cli("add", "example.org")
        self.script("curl", "sleep 1; exit 7")
        out = self.menu_candidate()
        line = next(row for row in out.splitlines() if row.startswith("新增網域或 IP"))
        self.assertIn("disabled=true", line)
        self.assertNotIn("bash=", line)
        self.wait_network()

    def test_menu_expired_snapshot_cannot_claim_current_routes(self):
        self.run_cli("add", "example.org")
        self.env["CURL_MODE"] = "probe"
        self.wait_network()
        snapshot = self.conf / ".ui/network/snapshot"
        _, key, raw = snapshot.read_text().split("\n", 2)
        snapshot.write_text(f"{int(time.time()) - 600}\n{key}\n{raw}")
        info = self.run_cli("ui", "menu-info").stdout
        self.assertIn("network_state=failed\n", info)
        self.assertIn("current_ip=\n", info)
        self.assertNotIn("current_ip=203.0.113.7", info)
        self.assertIn("domain=example.org unknown -", info)

    def test_menu_discards_snapshot_if_configuration_changes_mid_probe(self):
        self.run_cli("add", "example.org")
        self.script("curl", '''printf 'probe\\n' >> "$CALL_LOG"
sleep 1
exit 7''')
        self.run_cli("ui", "menu-info")
        deadline = time.monotonic() + 3
        while not (self.base / "calls").exists() and time.monotonic() < deadline:
            time.sleep(0.02)
        self.assertTrue((self.base / "calls").exists())
        self.run_cli("remove", "example.org")
        self.run_cli("add", "second.example")
        ready = self.wait_network()
        self.assertNotIn("domain=example.org", ready)
        self.assertIn("domain=second.example", ready)
        self.assertEqual((self.base / "calls").read_text().splitlines(), ["probe", "probe"])

    def test_menu_network_timeout_is_visible_and_releases_the_lock(self):
        self.script("curl", '''printf '%s\\n' $$ >> "$CALL_LOG"
sleep 30
exit 7''')
        start = time.monotonic()
        self.run_cli("ui", "menu-info")
        info = self.wait_network()
        self.assertLess(time.monotonic() - start, 18)
        self.assertIn("network_state=failed\n", info)
        self.assertEqual(len((self.base / "calls").read_text().splitlines()), 1)
        out = self.menu_candidate()
        self.assertIn("更新失敗或逾時", out)
        with (self.conf / ".ui/network/lock").open("r+") as guard:
            fcntl.flock(guard, fcntl.LOCK_EX | fcntl.LOCK_NB)

    def test_menu_recent_result_is_collapsed_after_current_state_and_actions(self):
        self.run_cli("ui", "add", "example.org")
        self.wait_network()
        out = self.menu_candidate()
        rows = out.splitlines()
        self.assertIn("上次操作結果", rows)
        entry = rows.index("上次操作結果")
        self.assertLess(rows.index("VPN：未連線"), entry)
        self.assertLess(out.index('param1="doctor"'), out.index("上次操作結果"))
        self.assertRegex(rows[entry + 1],
                         r"^--上次操作：[0-9]+ 秒前（僅代表當時狀態） \| disabled=true$")
        self.assertEqual(rows[entry + 2:entry + 4], [
            "--已新增至清單；既有項目不會重複新增 | disabled=true",
            "--請重新整理確認實際路徑，儲存不代表路由已套用 | disabled=true",
        ])
        self.assertIn("--查看上次操作的技術輸出… | bash=", out)
        self.assertIn("param1=ui param2=details terminal=false", out)
        self.assertNotIn("最近操作", rows)
        self.assertNotIn("---\n---", out)

    def test_menu_without_history_has_no_empty_result_section(self):
        self.wait_network()
        out = self.menu_candidate()
        self.assertNotIn("上次操作結果", out)
        self.assertNotIn("最近操作", out)
        self.assertNotIn("---\n---", out)
        self.assertIn("VPN：未連線", out)
        self.assertIn("重新整理 | refresh=true", out)

    def test_menu_result_read_failure_is_collapsed_and_keeps_diagnostics(self):
        self.run_cli("ui", "add", "example.org")
        self.wait_network()
        (self.conf / ".ui/result").write_bytes(b"\xff\xfe")
        out = self.menu_candidate()
        self.assertIn("上次操作結果\n--無法讀取上次結果，請重新檢查 | disabled=true", out)
        self.assertLess(out.index("VPN：未連線"), out.index("上次操作結果"))
        self.assertIn('param1="doctor"', out)
        self.assertIn("param1=ui param2=details terminal=false", out)

    def test_menu_state_failure_preserves_collapsed_result_and_recovery(self):
        for history in ("absent", "present", "unreadable"):
            with self.subTest(history=history):
                if history != "absent":
                    self.run_cli("ui", "add", "example.org")
                if history == "unreadable":
                    (self.conf / ".ui/result").write_bytes(b"\xff\xfe")
                (self.conf / ".ui").mkdir(exist_ok=True)
                (self.conf / ".ui/network").write_text("not a directory\n")
                try:
                    self.run_cli("ui", "menu-info", ok=False)
                    out = self.menu_candidate()
                finally:
                    (self.conf / ".ui/network").unlink()
                self.assertIn("無法讀取狀態，請檢查設定", out)
                self.assertIn("param1=doctor terminal=false refresh=true", out)
                self.assertIn("進階資訊\n--查看上次操作的技術輸出…", out)
                self.assertIn("param1=ui param2=details terminal=false", out)
                self.assertIn("重新整理 | refresh=true", out)
                self.assertNotIn("---\n---", out)
                if history == "absent":
                    self.assertNotIn("上次操作結果", out)
                else:
                    self.assertLess(out.index("無法讀取狀態"), out.index("上次操作結果"))
                    expected = "--已新增" if history == "present" else "--無法讀取上次結果"
                    self.assertIn(expected, out)

    def test_ui_failed_diagnostic_still_presents_immediate_result(self):
        self.speed_fixtures()
        self.env.update(SWIFTBAR="1", SPEED_CURL_EXIT="7")
        self.script("osascript", 'printf "%s\\n" "$@" > "$CALL_LOG"')
        self.run_cli("ui", "speedtest", "direct")
        dialog = (self.base / "calls").read_text()
        self.assertIn("操作結果", dialog)
        self.assertIn("測速未完成", dialog)
        self.assertIn("測速未完成", self.run_cli("ui", "render").stdout)

    def test_info_reports_provider_for_menu(self):
        self.assertIn("provider=manual\n", self.run_cli("info").stdout)
        self.run_cli("config", "scutil", "Test VPN")
        self.assertIn("provider=scutil\n", self.run_cli("info").stdout)
        start = self.script("start hook", "exit 0")
        stop = self.script("stop hook", "exit 0")
        self.run_cli("config", "hooks", str(start), str(stop))
        self.assertIn("provider=hooks\n", self.run_cli("info").stdout)

    def speed_fixtures(self):
        self.script("dscacheutil", 'printf "ip_address: 198.51.100.8\\n"')
        self.env.update(SPEED_OUTPUT="10000000 2.000 198.51.100.8 200 192.0.2.44",
                        SPEED_CURL_EXIT="0", SPEED_ROUTE_IFACE="en0", SPEED_ROUTE_EXIT="0",
                        SPEED_IFCONFIG_EXIT="0", SPEED_DEFAULT="en0", SPEED_CHANGE="no",
                        SPEED_MARK=str(self.base / "speed-done"))
        self.script("netstat", '''printf 'Routing tables\nInternet:\nDestination Gateway Flags Netif Expire\n'
if [ "$SPEED_CHANGE" = yes ] && [ -f "$SPEED_MARK" ]; then exit 0; fi
case "$SPEED_DEFAULT" in
 none) ;;
 multiple) printf 'default 192.0.2.1 UGSc en0\ndefault 192.0.2.2 UGSc en1\n';;
 *) gateway=192.0.2.1
    if [ "${SPEED_GATEWAY_CHANGE:-no}" = yes ] && [ -f "$SPEED_MARK" ]; then gateway=192.0.2.2; fi
    printf 'default %s UGSc %s\n' "$gateway" "$SPEED_DEFAULT";;
esac
if [ "$VPN_MODE" = supported ]; then printf '0/1 10.8.0.1 UGSc utun7\n128.0/1 10.8.0.1 UGSc utun7\n'; fi''')
        self.script("ifconfig", '''if [ "$1" = en0 ]; then
 printf 'en0: flags=8863<UP>\n    inet 192.0.2.44 netmask 0xffffff00\n    inet 192.0.2.45 netmask 0xffffff00\n'
else
 printf 'utun7: flags=8051<UP,POINTOPOINT,RUNNING>\n    inet 10.8.0.2 --> 10.8.0.1 netmask 0xffffffff\n'
fi
exit "$SPEED_IFCONFIG_EXIT"''')
        self.script("curl", '''if [ "$1 $2" = '-q --version' ]; then
 printf 'curl %s (test-host) libcurl/test\n' "${SPEED_CURL_VERSION:-8.7.1}"; exit 0
fi
printf 'curl\n' >> "$CALL_LOG"
printf '%s\n' "$@" > "$SPEED_MARK"
for key in http_proxy https_proxy all_proxy HTTP_PROXY HTTPS_PROXY ALL_PROXY; do
 eval 'value=${'"$key"'-}'
 [ -z "$value" ] || exit 91
done
index=0
for arg do
 case "$arg" in https://speed.cloudflare.com/__down*)
  index=$((index + 1))
  set -- $SPEED_OUTPUT
  if [ "$#" = 5 ]; then
   connects=0; [ "$index" != 1 ] || connects=1
   printf '%s 0 0 0 0 %s\n' "$SPEED_OUTPUT" "$connects"
  else printf '%s\n' "$SPEED_OUTPUT"; fi;;
 esac
done
exit "$SPEED_CURL_EXIT"''')
        self.script("route", '''[ "$1 $2 $3" = '-n get -ifscope' ] || exit 99
printf 'scope:%s:%s\n' "$4" "$5" >> "$CALL_LOG"
printf 'interface: %s\n' "$SPEED_ROUTE_IFACE"
exit "$SPEED_ROUTE_EXIT"''')

    def test_speedtest_binds_each_path_and_checks_full_download(self):
        self.speed_fixtures()
        for kind, iface, local, label in (("direct", "en0", "192.0.2.44", "直連"),
                                           ("vpn", "utun7", "10.8.0.2", "VPN")):
            with self.subTest(kind=kind):
                self.env.update(VPN_MODE="supported", SPEED_ROUTE_IFACE=iface,
                                SPEED_OUTPUT=f"10000000 2.000 198.51.100.8 200 {local}")
                out = self.run_cli("speedtest", kind).stdout
                self.assertIn(f"{label} 測速：介面 {iface}，持續下載估計，平均 40.0 Mbps\n", out)
                self.assertIn("effective_bytes=30000000\n", out)
                self.assertIn("downloaded_bytes=40000000\n", out)
                args = (self.base / "speed-done").read_text().splitlines()
                self.assertEqual(args[0], "-q")
                self.assertEqual(args[args.index("--interface") + 1], "if!" + iface)
                self.assertEqual(args[args.index("--noproxy") + 1], "*")
                self.assertIn("https://speed.cloudflare.com/__down?bytes=10000000", args)
                self.assertIn(f"scope:{iface}:198.51.100.8", (self.base / "calls").read_text())
        self.assertNotIn("sudo", (self.base / "calls").read_text())
        self.assertNotIn("launchctl", (self.base / "calls").read_text())
        self.assertFalse(self.conf.joinpath("hosts.txt").exists())
        self.assertFalse(self.conf.joinpath("mode").exists())

    def test_speedtest_excludes_warmup_and_reports_sampling_definition(self):
        self.speed_fixtures()
        self.env["SPEED_OUTPUT"] = "10000000 2.000 198.51.100.8 200 192.0.2.44 0.500 0.010 0.100 0.200 0"
        out = self.run_cli("speedtest", "direct").stdout
        self.assertIn("measurement=sustained", out)
        self.assertIn("effective_bytes=60000000", out)
        self.assertIn("transfer_seconds=9.000000", out)
        self.assertIn("warmup_bytes=20000000", out)
        self.assertIn("mbps=53.3", out)

    def test_speedtest_insufficient_duration_is_not_a_speed(self):
        self.speed_fixtures()
        self.env["SPEED_OUTPUT"] = "10000000 0.020 198.51.100.8 200 192.0.2.44 0.010 0.001 0.002 0.003 0"
        result = self.run_cli("speedtest", "direct", ok=False)
        self.assertNotIn("Mbps", result.stdout)
        self.assertIn("取樣不足", result.stderr)

    def test_speedtest_caps_all_downloads_including_each_batch_warmup(self):
        self.speed_fixtures()
        self.env["SPEED_OUTPUT"] = "10000000 0.2 198.51.100.8 200 192.0.2.44 0 0 0 0 0"
        out = self.run_cli("speedtest", "direct").stdout
        fields = dict(line.split("=", 1) for line in out.splitlines()[1:] if not line.startswith("sample="))
        self.assertEqual(fields["measurement"], "short")
        self.assertEqual(fields["downloaded_bytes"], "240000000")
        self.assertEqual(fields["effective_bytes"], "180000000")
        self.assertEqual(fields["warmup_bytes"], "60000000")
        self.assertEqual(fields["transfer_seconds"], "3.600000")
        samples = [line for line in out.splitlines() if line.startswith("sample=")]
        self.assertEqual(len(samples), 24)
        self.assertEqual(sum("warmup=true" in line for line in samples), 6)

    def test_speedtest_does_not_count_reconnections_as_warmed_samples(self):
        self.speed_fixtures()
        self.env["SPEED_OUTPUT"] = "10000000 2 198.51.100.8 200 192.0.2.44 0.5 0.01 0.1 0.2 1"
        result = self.run_cli("speedtest", "direct", ok=False)
        self.assertIn("取樣不足", result.stderr)
        self.assertNotIn("Mbps", result.stdout)

    def test_speedtest_detects_gateway_change_without_interface_change(self):
        self.speed_fixtures()
        self.env["SPEED_GATEWAY_CHANGE"] = "yes"
        result = self.run_cli("speedtest", "direct", ok=False)
        self.assertIn("路由已變更", result.stderr)
        self.assertNotIn("Mbps", result.stdout)

    def test_speedtest_reports_http_rate_limit_without_a_speed(self):
        self.speed_fixtures()
        self.env.update(SPEED_CURL_EXIT="22", SPEED_OUTPUT="0 0.1 198.51.100.8 429 192.0.2.44 0.1 0 0 0 1")
        result = self.run_cli("speedtest", "direct", ok=False)
        self.assertIn("HTTP 429", result.stderr)
        self.assertNotIn("Mbps", result.stdout)

    def test_speedtest_rejects_curl_without_unknown_length_size_limit(self):
        self.speed_fixtures()
        for version in ("7.64.1", "8.3.0", "unparseable"):
            with self.subTest(version=version):
                self.env["SPEED_CURL_VERSION"] = version
                result = self.run_cli("speedtest", "direct", ok=False)
                self.assertIn("curl 8.4.0", result.stderr)
                self.assertNotIn("Mbps", result.stdout)
                self.assertFalse((self.base / "speed-done").exists())

    def test_speedtest_accepts_size_limit_version_boundary_and_future_major(self):
        self.speed_fixtures()
        for version in ("8.4.0", "9.0.0", "10.0.0"):
            with self.subTest(version=version):
                self.env["SPEED_CURL_VERSION"] = version
                self.assertIn("40.0 Mbps", self.run_cli("speedtest", "direct").stdout)

    def test_system_curl_enforces_unknown_length_body_limit(self):
        version = subprocess.run(["/usr/bin/curl", "-q", "--version"], capture_output=True,
                                 text=True, check=True).stdout.split()[1]
        if tuple(map(int, version.split("."))) < (8, 4, 0):
            self.skipTest("System curl predates unknown-length size enforcement; CLI rejects it")

        class Oversized(http.server.BaseHTTPRequestHandler):
            def log_message(self, *_args):
                pass

            def do_GET(self):
                self.send_response(200)
                self.send_header("Connection", "close")
                self.end_headers()
                try:
                    for _ in range(256):
                        self.wfile.write(b"x" * 4096)
                except (BrokenPipeError, ConnectionResetError):
                    pass

        with http.server.ThreadingHTTPServer(("127.0.0.1", 0), Oversized) as server:
            thread = threading.Thread(target=server.serve_forever, daemon=True)
            thread.start()
            try:
                result = subprocess.run(["/usr/bin/curl", "-q", "--noproxy", "*", "--max-time", "5",
                                         "--max-filesize", "1024", "-sS", "-o", "/dev/null",
                                         "-w", "%{size_download}", f"http://127.0.0.1:{server.server_port}/"],
                                        capture_output=True, text=True, timeout=8, check=False)
                self.assertEqual(result.returncode, 63, result.stderr)
                self.assertLessEqual(int(result.stdout), 1024)
            finally:
                server.shutdown()
                thread.join(timeout=2)

    def test_speedtest_detects_external_tunnel_peer_change_on_same_interface(self):
        self.speed_fixtures()
        self.env.update(SPEED_ROUTE_IFACE="utun12", SPEED_OUTPUT="10000000 2 198.51.100.8 200 10.8.0.2")
        self.script("ifconfig", '''peer=10.8.0.1
[ ! -e "$SPEED_MARK" ] || peer=10.8.0.9
printf 'utun12: flags=8051<UP,POINTOPOINT,RUNNING>\n inet 10.8.0.2 --> %s netmask 0xffffffff\n' "$peer"''')
        self.script("route", '''printf 'interface: utun12\ngateway: link#22\n' ''')
        result = self.run_cli("speedtest", "vpn", ok=False)
        self.assertNotIn("Mbps", result.stdout)

    def test_speedtest_final_route_check_obeys_absolute_deadline(self):
        self.speed_fixtures()
        self.script("route", '''printf 'interface: %s\n' "$SPEED_ROUTE_IFACE"
[ ! -e "$SPEED_MARK" ] || exec /bin/sleep 46''')
        start = time.monotonic()
        result = subprocess.run([str(CLI), "speedtest", "direct"], env=self.env,
                                capture_output=True, text=True, timeout=48, check=False)
        self.assertNotEqual(result.returncode, 0)
        self.assertNotIn("Mbps", result.stdout)
        self.assertLess(time.monotonic() - start, 47)

    def test_speedtest_rejects_unavailable_paths_before_downloading(self):
        self.speed_fixtures()
        for args, default in ((("vpn",), "en0"), (("direct",), "none"),
                              (("direct",), "multiple"), (("direct",), "utun99"),
                              (("unknown",), "en0"), (("direct", "extra"), "en0")):
            with self.subTest(args=args, default=default):
                self.env["SPEED_DEFAULT"] = default
                result = self.run_cli("speedtest", *args, ok=False)
                self.assertNotIn("Mbps", result.stdout)
                self.assertFalse((self.base / "speed-done").exists())

    def test_vpn_speedtest_requires_tunnel_route_to_speed_host(self):
        self.speed_fixtures()
        for overrides in ({"SPEED_ROUTE_IFACE": "", "SPEED_ROUTE_EXIT": "1"}, {"SPEED_ROUTE_IFACE": "en0"}):
            with self.subTest(overrides=overrides):
                self.env.update(VPN_MODE="supported", SPEED_ROUTE_IFACE="utun7", SPEED_ROUTE_EXIT="0")
                self.env.update(overrides)
                (self.base / "speed-done").unlink(missing_ok=True)
                result = self.run_cli("speedtest", "vpn", ok=False)
                self.assertIn("vpn-split add speed.cloudflare.com", result.stderr)
                self.assertFalse((self.base / "speed-done").exists())

    def test_speedtest_rejects_invalid_transfers_without_fallback(self):
        self.speed_fixtures()
        for output, exit_code in (("10000000 2 198.51.100.8 503 192.0.2.44", "0"),
                                  ("10000000 2 198.51.100.8 429 192.0.2.44", "0"),
                                  ("999 2 198.51.100.8 200 192.0.2.44", "0"),
                                  ("10000000 0 198.51.100.8 200 192.0.2.44", "0"),
                                  ("10000000 bad 198.51.100.8 200 192.0.2.44", "0"),
                                  ("10000000 2 invalid 200 192.0.2.44", "0"),
                                  ("10000000 2 198.51.100.8 200 invalid", "0"),
                                  ("", "7")):
            with self.subTest(output=output, exit_code=exit_code):
                self.env.update(SPEED_OUTPUT=output, SPEED_CURL_EXIT=exit_code)
                result = self.run_cli("speedtest", "direct", ok=False)
                self.assertNotIn("Mbps", result.stdout)
        self.assertEqual((self.base / "calls").read_text().splitlines().count("curl"), 8)

    def test_speedtest_rejects_unverified_or_changed_interface(self):
        self.speed_fixtures()
        cases = ({"SPEED_OUTPUT": "10000000 2 198.51.100.8 200 10.8.0.2"},
                 {"SPEED_ROUTE_IFACE": "utun99"}, {"SPEED_ROUTE_IFACE": ""},
                 {"SPEED_ROUTE_EXIT": "1"}, {"SPEED_IFCONFIG_EXIT": "1"},
                 {"SPEED_CHANGE": "yes"})
        for overrides in cases:
            with self.subTest(overrides=overrides):
                self.env.update(SPEED_OUTPUT="10000000 2 198.51.100.8 200 192.0.2.44",
                                SPEED_ROUTE_IFACE="en0", SPEED_ROUTE_EXIT="0",
                                SPEED_IFCONFIG_EXIT="0", SPEED_CHANGE="no")
                self.env.update(overrides)
                (self.base / "speed-done").unlink(missing_ok=True)
                result = self.run_cli("speedtest", "direct", ok=False)
                self.assertNotIn("Mbps", result.stdout)
        self.env.update(SPEED_CHANGE="yes", VPN_MODE="supported",
                        SPEED_OUTPUT="10000000 2 198.51.100.8 200 10.8.0.2", SPEED_ROUTE_IFACE="utun7")
        (self.base / "speed-done").unlink()
        self.run_cli("speedtest", "vpn", ok=False)

    def test_speedtest_suppresses_proxy_environment(self):
        self.speed_fixtures()
        for key in ("http_proxy", "https_proxy", "all_proxy", "HTTP_PROXY", "HTTPS_PROXY", "ALL_PROXY"):
            self.env[key] = "http://127.0.0.1:9"
        self.assertIn("直連 測速", self.run_cli("speedtest").stdout)

    def test_current_probe_is_not_falsely_labeled_vpn(self):
        self.env["CURL_MODE"] = "probe"
        info = self.run_cli("info").stdout
        self.assertIn("current_ip=203.0.113.7", info)
        self.assertIn("current_ms=25", info)
        self.assertIn("current_iface=en0", info)
        self.assertIn("vpn_ip=\n", info)
        self.env["CURL_MODE"] = "httpfail"
        self.run_cli("speedtest", ok=False)

    def observed_warp_fixtures(self, **overrides):
        self.env.update({"VPN_MODE": "none", "WARP_DNS": "198.51.100.21", "WARP_ROUTE_IFACE": "utun12",
                         "WARP_ROUTE_EXIT": "0", "WARP_IFCONFIG": "up", "CURL_MODE": "probe", **overrides})
        self.script("dscacheutil", '''printf '%s\\n' "$WARP_DNS" | tr ',' '\\n' | while read ip; do
 [ -n "$ip" ] && printf 'ip_address: %s\\n' "$ip"
done''')
        self.script("route", '''[ "$1 $2" = '-n get' ] || exit 99
iface=$WARP_ROUTE_IFACE
case "$3" in 198.51.100.22) iface=utun13;; esac
printf 'interface: %s\\n' "$iface"
exit "$WARP_ROUTE_EXIT"''')
        self.script("ifconfig", '''case "$WARP_IFCONFIG" in
 missing) exit 1;;
 down) printf '%s: flags=8010<POINTOPOINT>\\n    inet 192.0.2.22 --> 192.0.2.1\\n' "$1";;
 ipv6) printf '%s: flags=8051<UP,POINTOPOINT,RUNNING>\\n    inet6 fe80::1\\n' "$1";;
 *) printf '%s: flags=8051<UP,POINTOPOINT,RUNNING>\\n    inet 192.0.2.22 --> 192.0.2.1\\n' "$1";; esac''')

    def test_info_uses_consistent_warp_state_when_route_changes(self):
        self.observed_warp_fixtures()
        self.env["ROUTE_CHANGED"] = str(self.base / "route-changed")
        self.script("route", '''[ "$1 $2" = '-n get' ] || exit 99
if [ "$3" = "$WARP_DNS" ] && [ ! -e "$ROUTE_CHANGED" ]; then
    printf 'interface: utun12\\n'
    : > "$ROUTE_CHANGED"
else
    printf 'interface: en0\\n'
fi''')
        info = self.run_cli("info").stdout.splitlines()
        self.assertIn("routing_supported=no", info)
        self.assertIn("iface=utun12", info)
        self.assertIn("connected=yes", info)

    def test_observed_warp_is_diagnostic_only_and_vpn_speedtest_binds_utun(self):
        self.observed_warp_fixtures()
        self.run_cli("add", "speed.cloudflare.com")
        self.env.update(SPEED_OUTPUT="10000000 2.000 198.51.100.8 200 192.0.2.22",
                        SPEED_CURL_EXIT="0", SPEED_ROUTE_IFACE="utun12", SPEED_ROUTE_EXIT="0",
                        SPEED_IFCONFIG_EXIT="0", SPEED_DEFAULT="en0", SPEED_CHANGE="no",
                        SPEED_MARK=str(self.base / "speed-done"))
        # speed_fixtures supplies the downloader and binding assertions without live networking.
        self.speed_fixtures()
        self.env.update(VPN_MODE="none", WARP_DNS="198.51.100.21", WARP_ROUTE_IFACE="utun12",
                        WARP_ROUTE_EXIT="0", WARP_IFCONFIG="up", SPEED_ROUTE_IFACE="utun12",
                        SPEED_OUTPUT="10000000 2.000 198.51.100.8 200 10.8.0.2")
        # Use the WARP interface address as the mocked transfer's local address.
        self.script("ifconfig", '''case "$1" in utun12) printf 'utun12: flags=8051<UP,POINTOPOINT,RUNNING>\\n inet 10.8.0.2 --> 10.8.0.1\\n';;
 *) printf 'utun12: flags=8051<UP,POINTOPOINT,RUNNING>\\n inet 10.8.0.2 --> 10.8.0.1\\n';; esac''')
        self.script("route", '''[ "$1 $2" = '-n get' ] || exit 99
if [ "$3" = -ifscope ]; then iface=$SPEED_ROUTE_IFACE; exitcode=$SPEED_ROUTE_EXIT
else iface=$WARP_ROUTE_IFACE; exitcode=$WARP_ROUTE_EXIT; fi
printf 'interface: %s\\n' "$iface"
exit "$exitcode"''')
        info = self.run_cli("info").stdout
        for field in ("routing_kind=external", "routing_supported=no", "connected=yes", "iface=utun12"):
            self.assertIn(field + "\n", info)
        status = self.run_cli("status").stdout
        self.assertIn("路由由 VPN App 管理", status)
        self.assertNotIn("已套用（VPN", status)
        self.wait_network()
        self.env["VPN_SPLIT_BIN"] = str(CLI)
        menu = subprocess.run([str(ROOT / "menu/vpn-split.1m.sh")], env=self.env,
                              capture_output=True, text=True, timeout=15, check=False)
        self.assertEqual(menu.returncode, 0, menu.stderr)
        self.assertIn("VPN：已連線", menu.stdout)
        lines = menu.stdout.splitlines()
        for prefix in ("路由由 VPN App 管理，", "新增網域或 IP…", "編輯清單", "--無法移除", "--直連測速"):
            line = next(line for line in lines if line.startswith(prefix))
            self.assertIn("disabled=true", line)
            self.assertNotIn("bash=", line)
            self.assertNotIn("param1=", line)
        self.assertIn("清單目前唯讀", menu.stdout)
        self.assertNotIn("分流：未啟用", menu.stdout)
        for label in ("--查看連線", "--測試清單", "--VPN 測速", "--檢查設定", "重新整理"):
            line = next(line for line in lines if line.startswith(label))
            self.assertNotIn("disabled=true", line)
        self.assertIn("param1=speedtest param2=vpn", menu.stdout)
        self.assertIn("✓ speed.cloudflare.com", menu.stdout)
        out = self.run_cli("speedtest", "vpn").stdout
        self.assertIn("VPN 測速：介面 utun12", out)
        args = (self.base / "speed-done").read_text().splitlines()
        self.assertEqual(args[args.index("--interface") + 1], "if!utun12")
        self.assertNotIn("sudo", (self.base / "calls").read_text() if (self.base / "calls").exists() else "")
        calls = (self.base / "calls").read_text() if (self.base / "calls").exists() else ""
        self.assertNotRegex(calls, r"(?m)^(sudo|launchctl)\b")
        self.run_cli("connect", ok=False)
        self.assertNotIn("sudo", (self.base / "calls").read_text() if (self.base / "calls").exists() else "")
        self.assertFalse(self.conf.joinpath("mode").exists())

    def test_observed_warp_rejects_ambiguous_and_unverifiable_paths(self):
        cases = (
            {"WARP_ROUTE_IFACE": "en0"},
            {"WARP_DNS": "198.51.100.21,198.51.100.22", "WARP_ROUTE_IFACE": "utun12"},
            {"WARP_IFCONFIG": "down"}, {"WARP_IFCONFIG": "missing"},
            {"WARP_IFCONFIG": "ipv6"}, {"WARP_ROUTE_EXIT": "1"},
            {"WARP_DNS": ""},
        )
        for overrides in cases:
            with self.subTest(overrides=overrides):
                self.observed_warp_fixtures(**overrides)
                info = self.run_cli("info").stdout
                self.assertIn("routing_kind=unverified\n", info)
                self.assertIn("routing_supported=no\n", info)
                self.assertIn("connected=no\n", info)
                self.assertIn("iface=\n", info)

    def test_stale_split_routes_block_observed_fallback(self):
        self.observed_warp_fixtures()
        # The legacy parser rejects mismatched /1 halves, but those stale routes still
        # mean the observed tunnel cannot safely be treated as the current connection.
        for route_shape in ("mismatch", "supported"):
            with self.subTest(route_shape=route_shape):
                self.env["VPN_MODE"] = route_shape
                info = self.run_cli("info").stdout
                self.assertIn("routing_kind=unverified\n", info)
                self.assertIn("routing_supported=no\n", info)
                self.assertIn("connected=no\n", info)
                self.assertIn("iface=\n", info)

    def test_legacy_managed_tunnel_still_advertises_routing_support(self):
        self.env["VPN_MODE"] = "supported"
        info = self.run_cli("info").stdout
        self.assertIn("routing_kind=managed\n", info)
        self.assertIn("routing_supported=yes\n", info)
        self.assertIn("iface=utun7\n", info)

    def test_vpn_exit_ip_comes_from_listed_echo_host_through_tunnel(self):
        self.env.update(VPN_MODE="supported", ECHO_IFACE="utun7")
        self.script("curl", '''case "$*" in
 *api.ipify.org*) printf 'echo\\n' >> "$CALL_LOG"; printf '198.51.100.99\\nVS_REMOTE 192.0.2.80\\n';;
 *) printf 'ip=203.0.113.7\\nVS_REMOTE 198.51.100.8 0.025\\n';; esac''')
        self.script("route", '''[ "$1 $2" = '-n get' ] || exit 99
if [ "$3" = 192.0.2.80 ]; then printf 'interface: %s\\n' "$ECHO_IFACE"; else printf 'interface: en0\\n'; fi''')
        self.assertIn("vpn_ip=\n", self.run_cli("info").stdout)
        self.assertFalse((self.base / "calls").exists(), "echo host must not be contacted unless listed")
        self.run_cli("add", "api.ipify.org")
        self.assertIn("vpn_ip=198.51.100.99\n", self.run_cli("info").stdout)
        self.env["ECHO_IFACE"] = "en0"
        self.assertIn("vpn_ip=\n", self.run_cli("info").stdout)

    def test_wildcard_entries_show_learned_count(self):
        out = self.menu("domain=*.stg.example wildcard 3\n")
        self.assertIn("* *.stg.example\n--萬用網域，解析時自動加入 | disabled=true\n--已學到 3 個 IP | disabled=true", out)
        self.assertIn('param1=remove param2="*.stg.example"', out)

    def test_routing_plan_reports_tunnel_and_targets(self):
        self.run_cli("add", "192.0.2.0/24", "*.corp.example")
        self.env["VPN_MODE"] = "supported"
        out = self.run_cli("routing-plan").stdout
        self.assertEqual(out, "tunnel=10.8.0.1 utun7\nmode=split\n192.0.2.0/24\n")
        self.env["VPN_MODE"] = "mismatch"
        self.assertIn("未偵測到支援的互補", self.run_cli("routing-plan", ok=False).stderr)

    def test_routing_plan_preserves_order_learned_targets_and_error_semantics(self):
        self.run_cli("add", "example.org", "192.0.2.0/24", "*.corp.example")
        self.run_cli("mode", "full")
        run_dir = self.base / "run"
        run_dir.mkdir(parents=True, exist_ok=True)
        (run_dir / "learned").write_text(
            "a.corp.example 198.51.100.1\n"
            "other.example 198.51.100.2\n"
            "b.corp.example 198.51.100.3\n"
        )
        self.env["VPN_MODE"] = "supported"
        res = self.run_cli("routing-plan")
        self.assertEqual(res.stderr, "")
        self.assertEqual(
            res.stdout,
            "tunnel=10.8.0.1 utun7\n"
            "mode=full\n"
            "203.0.113.20/32\n"
            "192.0.2.0/24\n"
            "198.51.100.1/32\n"
            "198.51.100.3/32\n",
        )

        self.env["VPN_MODE"] = "none"
        res = self.run_cli("routing-plan", ok=False)
        self.assertEqual(res.returncode, 1)
        self.assertEqual(res.stdout, "")
        self.assertEqual(res.stderr, "vpn-split: 未偵測到支援的互補 /1 point-to-point utun VPN\n")

        self.env["VPN_MODE"] = "supported"
        self.script("dscacheutil", "exit 0")
        res = self.run_cli("routing-plan", ok=False)
        self.assertEqual(res.returncode, 1)
        self.assertEqual(res.stdout, "tunnel=10.8.0.1 utun7\nmode=full\n")
        self.assertEqual(res.stderr, "vpn-split: 網域解析失敗：example.org，保留 VPN 原路由\n")

        (self.conf / "hosts.txt").write_text("not valid host!\n")
        res = self.run_cli("routing-plan", ok=False)
        self.assertEqual(res.returncode, 1)
        self.assertEqual(res.stdout, "tunnel=10.8.0.1 utun7\nmode=full\n")
        self.assertEqual(res.stderr, "vpn-split: 清單包含無效項目，請檢查 hosts.txt\n")

    def test_doctor_reuses_routing_plan_and_preserves_output_and_errors(self):
        self.run_cli("add", "example.org", "192.0.2.0/24", "*.corp.example")
        run_dir = self.base / "run"
        run_dir.mkdir(parents=True, exist_ok=True)
        (run_dir / "state").write_text("gw=10.8.0.1\niface=utun7\napplied=split\n")
        (run_dir / "learned").write_text("a.corp.example 198.51.100.1\n")

        self.env["VPN_MODE"] = "supported"
        res = self.run_cli("doctor")
        self.assertEqual(res.stderr, "")
        self.assertEqual(
            res.stdout,
            "provider=manual\n"
            "connected=yes\n"
            "daemon=stopped\n"
            "applied_mode=split\n"
            "tunnel=10.8.0.1 utun7\n"
            "mode=split\n"
            "203.0.113.20/32\n"
            "192.0.2.0/24\n"
            "198.51.100.1/32\n",
        )

        (run_dir / "state").unlink()
        self.env["VPN_MODE"] = "none"
        res = self.run_cli("doctor", ok=False)
        self.assertEqual(res.returncode, 1)
        self.assertEqual(
            res.stdout,
            "provider=manual\nconnected=no\ndaemon=stopped\napplied_mode=\n",
        )
        self.assertEqual(res.stderr, "vpn-split: 未偵測到支援的互補 /1 point-to-point utun VPN\n")

        self.env["VPN_MODE"] = "supported"
        self.script("dscacheutil", "exit 0")
        res = self.run_cli("doctor", ok=False)
        self.assertEqual(res.returncode, 1)
        self.assertEqual(
            res.stdout,
            "provider=manual\n"
            "connected=yes\n"
            "daemon=stopped\n"
            "applied_mode=\n"
            "tunnel=10.8.0.1 utun7\n"
            "mode=split\n",
        )
        self.assertEqual(res.stderr, "vpn-split: 網域解析失敗：example.org，保留 VPN 原路由\n")

        (self.conf / "hosts.txt").write_text("not valid host!\n")
        res = self.run_cli("doctor", ok=False)
        self.assertEqual(res.returncode, 1)
        self.assertEqual(res.stdout, "")
        self.assertEqual(res.stderr, "vpn-split: 清單包含無效項目，請檢查 hosts.txt\n")

        (self.conf / "hosts.txt").write_text("192.0.2.0/24\n")
        (self.conf / "provider.conf").write_text("kind=bogus\n")
        res = self.run_cli("doctor", ok=False)
        self.assertEqual(res.returncode, 1)
        self.assertEqual(res.stdout, "")
        self.assertEqual(res.stderr, "vpn-split: Provider 必須為 manual、scutil 或 hooks\n")

    def test_launchd_queries_stay_quiet(self):
        self.run_cli("add", "example.org")
        self.script("launchctl", '[ "$1" = print ] || exit 0; echo SERVICE-DUMP; echo NOT-FOUND >&2; exit 113')
        self.script("plutil", "exit 0")
        self.script("sudo", "exit 0")
        env = dict(self.env, VPN_SPLIT_BIN_DIR=str(self.base / "bin"))
        for verb in ("install", "uninstall"):
            result = subprocess.run(self.installer(verb, "--routing"), env=env, capture_output=True, text=True, timeout=15, check=False)
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertNotIn("SERVICE-DUMP", result.stdout + result.stderr)
            self.assertNotIn("NOT-FOUND", result.stdout + result.stderr)

    def test_routing_flags_reach_service_helpers(self):
        self.run_cli("add", "example.org")
        self.script("launchctl", 'printf "launchctl %s\\n" "$*" >> "$CALL_LOG"; [ "$1" = print ] && exit 113; exit 0')
        self.script("plutil", "exit 0")
        self.script("sudo", 'printf "sudo %s\\n" "$*" >> "$CALL_LOG"')
        env = dict(self.env, VPN_SPLIT_BIN_DIR=str(self.base / "bin"))
        result = subprocess.run(self.installer("install", "--routing"), env=env, capture_output=True, text=True, timeout=15, check=False)
        self.assertEqual(result.returncode, 0, result.stderr)
        calls = (self.base / "calls").read_text()
        self.assertIn("/Library/PrivilegedHelperTools/local.vpn-split-dns", calls)
        self.assertIn("sudo launchctl bootstrap system /Library/LaunchDaemons/local.vpn-split.plist", calls)
        (self.base / "calls").unlink()
        result = subprocess.run(self.installer("uninstall", "--routing"), env=env, capture_output=True, text=True, timeout=15, check=False)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("sudo rm -f /Library/LaunchDaemons/local.vpn-split.plist", (self.base / "calls").read_text())

    def test_daemon_identity_via_info_cli(self):
        self.script("ps", 'printf "%s %s\\n" "$MOCK_UID" "$MOCK_PROCESS"')
        lock = self.base / "run/lock"
        lock.mkdir(parents=True)
        (lock / "pid").write_text("12345\n")
        self.env.update(MOCK_UID="0",
                        MOCK_PROCESS="/bin/bash /Library/PrivilegedHelperTools/local.vpn-split daemon")
        self.assertIn("daemon=running\n", self.run_cli("info").stdout)
        for uid, command in (("501", self.env["MOCK_PROCESS"]), ("0", "/sbin/launchd")):
            self.env.update(MOCK_UID=uid, MOCK_PROCESS=command)
            self.assertIn("daemon=stopped\n", self.run_cli("info").stdout)

    def test_installer_seeds_defaults_only_when_hosts_file_is_absent(self):
        expected = b"speed.cloudflare.com\napi.ipify.org\n"
        cases = {
            "fresh": None,
            "custom": b"custom.example\n# retained comment\n",
            "comments": b"# intentionally empty\n# no defaults\n",
            "empty": b"",
        }
        for name, initial in cases.items():
            with self.subTest(name=name):
                conf = self.base / name / "config"
                conf.mkdir(parents=True)
                hosts = conf / "hosts.txt"
                if initial is not None:
                    hosts.write_bytes(initial)
                env = dict(self.env, VPN_SPLIT_CONF_DIR=str(conf),
                           VPN_SPLIT_BIN_DIR=str(self.base / name / "bin"))
                command = self.installer("install")
                result = subprocess.run(command, env=env, capture_output=True,
                                        text=True, timeout=15, check=False)
                self.assertEqual(result.returncode, 0, result.stderr)
                seeded = hosts.read_bytes()
                self.assertEqual(seeded, expected if initial is None else initial)
                result = subprocess.run(command, env=env, capture_output=True,
                                        text=True, timeout=15, check=False)
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertEqual(hosts.read_bytes(), seeded)
        self.assertFalse((self.base / "calls").exists(),
                         "installer invoked privilege or host networking")

    def test_sandbox_install_upgrade_uninstall(self):
        self.run_cli("add", "example.org")
        (self.conf / "mode").write_text("full\n")
        before = (self.conf / "hosts.txt").read_bytes()
        for _ in range(2):
            result = subprocess.run(self.installer("install"), env=self.env,
                                    capture_output=True, text=True, timeout=15, check=False)
            self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual((self.conf / "hosts.txt").read_bytes(), before)
        self.assertEqual((self.conf / "mode").read_text(), "full\n")
        self.assertEqual((self.home / ".local/bin/vpn-split").read_bytes(), CLI.read_bytes())
        self.assertFalse((self.home / ".local/bin/vpn-split-dns").exists())
        self.assertTrue((self.plugin / "vpn-split.1m.sh").is_file())
        result = subprocess.run(self.installer("uninstall"), env=self.env,
                                capture_output=True, text=True, timeout=15, check=False)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertFalse((self.home / ".local/bin/vpn-split").exists())
        self.assertFalse((self.home / ".local/bin/vpn-split-dns").exists())
        self.assertFalse((self.plugin / "vpn-split.1m.sh").exists())
        self.assertEqual((self.conf / "hosts.txt").read_bytes(), before)
        self.assertFalse((self.base / "calls").exists(), "installer invoked privilege or host networking")


if __name__ == "__main__":
    if os.getuid() == 0:
        raise SystemExit("Tests must run as a non-root user")
    unittest.main(verbosity=2)
