#!/bin/bash
# <swiftbar.title>vpn-split</swiftbar.title>
# <swiftbar.hideRunInTerminal>true</swiftbar.hideRunInTerminal>
set -uo pipefail
BIN=${VPN_SPLIT_BIN:-"$HOME/.local/bin/vpn-split"}
SCRIPT_DIR=${0%/*}
[[ $SCRIPT_DIR != "$0" ]] || SCRIPT_DIR=.
# End the substitution with / so trailing newlines in directory names survive.
SELF=$(cd "$SCRIPT_DIR" && printf '%s/' "$PWD")${0##*/}
CONF_DIR=${VPN_SPLIT_CONF_DIR:-"$HOME/.config/vpn-split"}

quote() {
  local value=$1
  value=${value//\\/\\\\}; value=${value//\"/\\\"}
  printf '"%s"' "$value"
}
paths_supported=true
render_update() {
  local version='版本未知' raw core='(0|[1-9][0-9]*)' ident='[0-9A-Za-z-]+' pre part valid
  local -a identifiers
  if [[ -x $BIN ]]; then
    raw=$("$BIN" --version 2>/dev/null) || raw=''
    if [[ $raw =~ ^vpn-split\ $core\.$core\.$core(-$ident(\.$ident)*)?(\+$ident(\.$ident)*)?$ ]]; then
      valid=true
      pre=${raw#vpn-split }; pre=${pre%%+*}
      if [[ $pre == *-* ]]; then
        pre=${pre#*-}; IFS=. read -r -a identifiers <<< "$pre"
        for part in "${identifiers[@]}"; do
          if [[ $part =~ ^[0-9]+$ && $part == 0?* ]]; then valid=false; fi
        done
      fi
      if [[ $valid == true ]]; then version=$raw; fi
    fi
  fi
  printf '%s\n' "$version | disabled=true"
  if [[ $paths_supported == true && -x $BIN && $version != '版本未知' ]]; then
    "$BIN" update render 2>/dev/null || printf '更新狀態未知 | disabled=true\n'
    printf '檢查更新… | bash=%s param1=update param2=check terminal=false refresh=true\n' "$(quote "$SELF")"
    printf '安裝已選取的更新… | bash=%s param1=update param2=install terminal=false refresh=true\n' "$(quote "$SELF")"
    printf '復原中斷的更新… | bash=%s param1=update param2=recover terminal=false refresh=true\n' "$(quote "$SELF")"
  fi
}
show_update() {
  local line
  printf '%s\n' '---' '版本與更新'
  # Nest the entire payload, including output emitted before render fails.
  render_update | while IFS= read -r line || [[ -n $line ]]; do printf -- '--%s\n' "$line"; done
}
trap show_update EXIT
# Version probing emits only validated semver, never path attributes on this exit.
for path in "$BIN" "$SELF" "$CONF_DIR"; do
  if [[ $path == *'|'* || $path == *$'\n'* || $path == *$'\r'* ]]; then
    paths_supported=false
    printf 'VPN ?\n---\n路徑含不支援字元\n'; exit 1
  fi
done
[[ -x $BIN ]] || { printf 'VPN ? | sfimage=questionmark.circle\n---\n找不到 CLI\n'; exit 0; }
if [[ ${1:-} == add ]]; then
  input=$(/usr/bin/osascript -e 'text returned of (display dialog "分流模式下走 VPN 的網域（可用 *.example.com）、網址、IPv4 或網段：" default answer "" with title "vpn-split")' 2>/dev/null) || exit 0
  [[ -n $input ]] || exit 0
  "$BIN" ui add "$input" >/dev/null 2>&1
  exit 0
fi
case ${1:-} in
  update) trap - EXIT; shift; exec "$BIN" update "$@";;
  status|health|speedtest|doctor|connect|disconnect|mode|remove|import|export)
    exec "$BIN" ui "$@";;
esac
feedback=$("$BIN" ui render 2>/dev/null) || feedback='無法讀取上次結果，請重新檢查 | disabled=true'
show_feedback() {
  if [[ -n $feedback ]]; then
    printf '%s\n' '---' '上次操作結果'
    while IFS= read -r line; do printf -- '--%s\n' "$line"; done <<< "$feedback"
  fi
}
show_advanced() {
  printf '%s\n' '---' '進階資訊'
  printf -- '--查看上次操作的技術輸出… | bash=%s param1=ui param2=details terminal=false\n' "$(quote "$BIN")"
  printf '重新整理 | refresh=true\n'
}
if ! info=$("$BIN" ui menu-info 2>/dev/null); then
  printf 'VPN ? | sfimage=exclamationmark.triangle\n---\n無法讀取狀態，請檢查設定\n'
  printf '檢查設定 | bash=%s param1=doctor terminal=false refresh=true\n' "$(quote "$SELF")"
  show_feedback
  show_advanced
  exit 0
fi
get() { awk -F= -v k="$1" '$1==k {sub(/^[^=]*=/, ""); print; exit}' <<< "$info"; }
action() {
  local title=$1 command=$2
  printf '%s | bash=%s param1=%s terminal=false refresh=true\n' "$title" "$(quote "$SELF")" "$(quote "$command")"
}
connected=$(get connected); desired=$(get mode); applied=$(get applied_mode)
provider=$(get provider); iface=$(get iface); daemon=$(get daemon)
routing_kind=$(get routing_kind)
case $routing_kind in
  managed|external|unverified|pending) ;;
  *) printf 'VPN ? | sfimage=exclamationmark.triangle\n---\n無法辨識路由狀態，請一併更新 CLI 與選單\n'; exit 0;;
esac
readonly=false; readonly_reason='VPN App 管理路由'
if [[ $routing_kind == external || $routing_kind == pending ]]; then readonly=true; fi
if [[ $routing_kind == pending ]]; then readonly_reason='等待網路管理狀態確認'; fi
case $connected in
  yes) printf 'VPN | sfimage=arrow.triangle.branch\n';;
  no) printf 'IP | sfimage=network\n';;
  *) printf 'VPN ? | sfimage=questionmark.circle\n';;
esac
printf '%s\n' '---'
network_state=$(get network_state); network_age=$(get network_age)
if [[ -n $network_state ]]; then
  if [[ $network_age =~ ^[0-9]+$ ]]; then
    printf '以下網路狀態：%s 秒前的檢查結果（非即時） | disabled=true\n' "$network_age"
  fi
  case $network_state in
    updating) printf '網路狀態背景更新中；清單已更新 | disabled=true\n';;
    stale) printf '網路狀態已過期，請重新整理 | disabled=true\n';;
    failed) printf '網路狀態更新失敗或逾時，請稍後重新整理 | disabled=true\n';;
  esac
fi
case $connected in
  yes) printf 'VPN：已連線\n';;
  no) printf 'VPN：未連線\n';;
  *) printf 'VPN：狀態不明\n';;
esac
mode_name() {
  case $1 in split) printf '僅清單目標走 VPN';; full) printf '全部走 VPN';; *) printf '未知模式';; esac
}
if [[ $routing_kind == external ]]; then
  printf '路由由 VPN App 管理（vpn-split 僅提供狀態與診斷）\n'
elif [[ $connected == yes && $daemon == running && ( $applied == split || $applied == full ) ]]; then
  printf '路由模式：%s' "$(mode_name "$applied")"
  if [[ $desired != "$applied" ]]; then printf '（待切換）'; fi
  printf '\n'
elif [[ -n $network_state && -z $network_age ]]; then
  printf '分流：等待背景檢查，尚未確認是否生效\n'
else
  printf '分流：未啟用\n'
fi
current=$(get current_ip); via=$(get current_iface); vpn=$(get vpn_ip)
if [[ -z $current ]]; then
  if [[ $network_state == updating ]]; then printf '目前出口 IP：背景更新中\n'
  else printf '目前出口 IP：取得失敗\n'; fi
elif [[ -n $iface && $via == "$iface" ]]; then
  printf 'VPN 出口 IP：%s\n' "$current"
elif [[ $via =~ ^(en|bridge|bond|vlan)[0-9]+$ ]]; then
  printf '直連出口 IP：%s\n' "$current"
else
  printf '目前出口 IP：%s（路徑未確認）\n' "$current"
fi
if [[ -n $iface && ( -z $current || $via != "$iface" ) ]]; then
  printf 'VPN 出口 IP：%s\n' "${vpn:-未測得}"
fi
printf '區網 IP：%s\n' "$(get lan_ip)"
printf '%s\n' '---'
case $provider in
  manual|'')
    if [[ $connected == yes ]]; then label='手動模式，請至 VPN App 中斷'; else label='手動模式，請至 VPN App 連線'; fi
    printf '%s | disabled=true\n' "$label";;
  scutil|hooks)
    if [[ $connected == yes ]]; then action '中斷 VPN' disconnect
    elif [[ $connected == no ]]; then action '連線 VPN' connect; fi;;
esac
if [[ $readonly == true ]]; then
  if [[ $routing_kind == external ]]; then printf '路由由 VPN App 管理，無法切換路由模式 | disabled=true\n'
  else printf '%s，無法切換路由模式 | disabled=true\n' "$readonly_reason"; fi
else
  if [[ $desired == full ]]; then next='split'; else next='full'; fi
  printf '設定為%s | bash=%s param1=mode param2=%s terminal=false refresh=true\n' "$(mode_name "$next")" "$(quote "$SELF")" "$next"
fi
printf '%s\n' '---' '走 VPN 的網域與 IP'
if [[ $readonly == true ]]; then printf '清單目前唯讀（%s） | disabled=true\n' "$readonly_reason"; fi
targets=0
while IFS= read -r line; do
  [[ $line == domain=* ]] || continue
  read -r name path ip <<< "${line#domain=}"
  [[ $name =~ ^(\*\.)?[a-z0-9./-]+$ ]] || continue
  targets=1
  case $path in vpn) mark='✓'; how='目前走 VPN';; direct) mark='✗'; how='目前直連';; wildcard) mark='*'; how='萬用網域，解析時自動加入';; *) mark='?'; how='路徑不明';; esac
  printf '%s %s\n' "$mark" "$name"
  printf -- '--%s | disabled=true\n' "$how"
  if [[ $path == wildcard && $ip == - ]]; then printf '%s\n' '--已學到的 IP 數量待查詢 | disabled=true'
  elif [[ $path == wildcard ]]; then printf -- '--已學到 %s 個 IP | disabled=true\n' "$ip"
  else printf -- '--伺服器 IP：%s | disabled=true\n' "$ip"; fi
  if [[ $readonly == true ]]; then printf -- '--無法移除（%s） | disabled=true\n' "$readonly_reason"
  else printf -- '--從清單移除 | bash=%s param1=remove param2=%s terminal=false refresh=true\n' "$(quote "$SELF")" "$(quote "$name")"; fi
done <<< "$info"
[[ $targets == 1 ]] || printf '尚未新增網域或 IP | disabled=true\n'
if [[ $readonly == true ]]; then
  printf '新增網域或 IP…（%s） | disabled=true\n編輯清單（%s） | disabled=true\n' "$readonly_reason" "$readonly_reason"
else
  printf '新增網域或 IP… | bash=%s param1=add terminal=false refresh=true\n' "$(quote "$SELF")"
  printf '編輯清單 | bash=/usr/bin/open param1=-t param2=%s terminal=false\n' "$(quote "$CONF_DIR/hosts.txt")"
fi
if [[ $readonly == true ]]; then
  printf '匯入清單…（清單唯讀） | disabled=true\n'
else
  action '匯入清單…' import
fi
action '匯出清單…' export
printf '%s\n' '---' '診斷'
action '--查看連線與分流狀態' status
action '--測試清單目標的 HTTPS 連線' health
if [[ $readonly == true ]]; then printf -- '--直連測速（最高 250 MB，%s） | disabled=true\n' "$readonly_reason"
else printf -- '--直連測速（最高 250 MB） | bash=%s param1=speedtest param2=direct terminal=false refresh=true\n' "$(quote "$SELF")"; fi
if [[ $connected == yes && $iface =~ ^utun[0-9]+$ ]]; then
  printf -- '--VPN 測速（最高 250 MB） | bash=%s param1=speedtest param2=vpn terminal=false refresh=true\n' "$(quote "$SELF")"
else
  printf '%s\n' '--VPN 測速（最高 250 MB） | disabled=true'
fi
action '--檢查設定與路由' doctor
show_feedback
show_advanced
