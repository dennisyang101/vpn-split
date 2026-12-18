#!/bin/bash
# Installs the latest vpn-split release:
#   curl -fsSL https://github.com/dennisyang101/vpn-split/releases/latest/download/install.sh | bash -s -- [--routing]
set -euo pipefail
ASSET=vpn-split-macos-universal.tar.gz
VERSION=${VPN_SPLIT_VERSION:-latest}
if [[ $VERSION == latest ]]; then
  default_url=https://github.com/dennisyang101/vpn-split/releases/latest/download
else
  default_url=https://github.com/dennisyang101/vpn-split/releases/download/$VERSION
fi
BASE_URL=${VPN_SPLIT_RELEASE_URL:-$default_url}

fail() { printf 'vpn-split install: %s\n' "$*" >&2; exit 1; }
[[ $(uname) == Darwin ]] || fail '只支援 macOS'
((EUID != 0)) || fail '請以一般使用者執行，需要時會以 sudo 詢問密碼'

tmp=$(mktemp -d "${TMPDIR:-/tmp}/vpn-split.XXXXXX")
trap 'rm -rf "$tmp"' EXIT
curl -fsSL -o "$tmp/$ASSET" "$BASE_URL/$ASSET" || fail "下載失敗：$BASE_URL/$ASSET"
curl -fsSL -o "$tmp/$ASSET.sha256" "$BASE_URL/$ASSET.sha256" || fail '下載 checksum 失敗'
(cd "$tmp" && shasum -a 256 -c "$ASSET.sha256" >/dev/null 2>&1) || fail 'checksum 不符，已中止'
tar -xzf "$tmp/$ASSET" -C "$tmp"
"$tmp/vpn-split" install "$@"
