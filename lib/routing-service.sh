#!/bin/bash
# Installer-only helpers for the root launchd service, sourced by install.command and uninstall.command.
REPO=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
# shellcheck source=../vpn-split
source "$REPO/vpn-split"
PLIST=/Library/LaunchDaemons/local.vpn-split.plist
# bootout returns before launchd finishes teardown; bootstrapping the same label meanwhile fails with EIO.
wait_service_unloaded() {
  local i status
  for ((i = 0; i < 50; i++)); do
    if launchctl print system/local.vpn-split >/dev/null 2>&1; then
      sleep 0.2
    else
      status=$?
      ((status == 113)) && return 0
      fail "無法確認 launchd 狀態（exit ${status}），保留既有安裝"; return 1
    fi
  done
  fail 'launchd 尚未停止舊服務，請稍後重試'
}
stop_routing_service() {
  local status
  if launchctl print system/local.vpn-split >/dev/null 2>&1; then
    sudo launchctl bootout system/local.vpn-split || return
    wait_service_unloaded
  else
    status=$?
    ((status == 113)) && return 0
    fail "無法查詢 launchd 服務（exit ${status}），保留既有安裝"; return 1
  fi
}
install_routing() {
  local src stage uid conf
  ((EUID != 0)) || { fail '請以一般使用者執行，由 sudo 授權系統安裝'; return 1; }
  [[ $(uname) == Darwin ]] || return 1
  validate_config && entries >/dev/null || return
  src=$REPO/vpn-split
  uid=$(id -u); conf=$CONF_DIR
  [[ $conf == /* && $conf != *$'\n'* && $conf != *'<'* && $conf != *'&'* && $conf != *'>'* ]] || { fail '設定路徑含不支援字元'; return 1; }
  VPN_SPLIT_UID="$uid" secure_config || return
    stage=$(mktemp -d "${TMPDIR:-/tmp}/vpn-split-install.XXXXXX") || return
  # No daemon has started yet. All root-executed source is copied, not linked to user files.
  /bin/cat > "$stage/service.plist" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
<key>Label</key><string>local.vpn-split</string>
<key>ProgramArguments</key><array><string>$ROOT_BIN</string><string>daemon</string></array>
<key>EnvironmentVariables</key><dict><key>VPN_SPLIT_CONF_DIR</key><string>$conf</string><key>VPN_SPLIT_UID</key><string>$uid</string><key>PATH</key><string>/usr/bin:/bin:/usr/sbin:/sbin</string></dict>
<key>RunAtLoad</key><true/><key>KeepAlive</key><true/>
<key>StandardErrorPath</key><string>/var/log/vpn-split.log</string>
</dict></plist>
EOF
  plutil -lint "$stage/service.plist" >/dev/null || { rm -rf "$stage"; return 1; }
  printf '即將安裝系統路由服務，VPN 支援時會調整 IPv4 路由。請先確保有獨立復原連線。\n'
  if ! stop_routing_service; then rm -rf "$stage"; return 1; fi
  sudo install -d -m 755 -o root -g wheel /Library/PrivilegedHelperTools &&
    sudo install -S -m 755 -o root -g wheel "$src" "$ROOT_BIN" &&
    sudo install -S -m 755 -o root -g wheel "$REPO/vpn-split-dns" "$DNS_BIN" &&
    sudo install -m 644 -o root -g wheel "$stage/service.plist" "$PLIST" &&
    sudo launchctl bootstrap system "$PLIST"
  local result=$?
  rm -rf "$stage"
  ((result == 0)) && printf '路由服務已安裝。UID %s，設定 %s。請執行 doctor 檢查實際套用狀態。\n' "$uid" "$conf"
  return "$result"
}
uninstall_routing() {
  ((EUID != 0)) || { fail '請以一般使用者執行'; return 1; }
  if [[ -f $STATE && ! -x $ROOT_BIN ]]; then fail '缺少系統 helper，無法安全復原既有路由'; return 1; fi
  stop_routing_service || return
  # Explicit recovery handles stale journals left after a forced termination.
  if [[ -x $ROOT_BIN ]]; then sudo "$ROOT_BIN" restore || return; fi
  sudo rm -f "$PLIST" "$ROOT_BIN" "$DNS_BIN"
}
