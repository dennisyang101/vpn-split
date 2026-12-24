#!/bin/bash
# Embedded, fixed native-authorization entry point. No user-writable code runs as root.
set -euo pipefail
umask 077
root=/Library/PrivilegedHelperTools/.vpn-split-update
asset=vpn-split-macos-universal.tar.gz
version=$1 expected=$2 selection=$3 plan=$4 action=$5
metadata_script=@@METADATA_SCRIPT@@
[[ $version =~ ^[0-9]+\.[0-9]+\.[0-9]+$ && $expected =~ ^[a-f0-9]{64}$ ]]
for parent in /Library /Library/PrivilegedHelperTools; do
  [[ ! -L $parent && -d $parent && $(/usr/bin/stat -f '%u:%Lp' "$parent") == 0:755 ]]
done
if [[ ! -e $root && ! -L $root ]]; then /bin/mkdir -m 700 "$root"; fi
[[ ! -L $root && -d $root && $(/usr/bin/stat -f '%u:%Lp' "$root") == 0:700 ]]
stage=$(/usr/bin/mktemp -d "$root/stage.XXXXXXXX")
trap '/bin/rm -rf "$stage"' EXIT
cd "$stage"
# RLIMIT_FSIZE bounds even chunked responses on the system curl shipped with macOS 11.
ulimit -f 131072
ulimit -t 60
fetch() {
  local url=$1 output=$2 code location attempt
  for ((attempt=0; attempt<4; attempt++)); do
    case $url in
      "https://github.com/dennisyang101/vpn-split/releases/download/v$version/"*|https://release-assets.githubusercontent.com/github-production-release-asset/*|"https://api.github.com/repos/dennisyang101/vpn-split/releases/$release_id") ;;
      *) return 1;;
    esac
    code=$(/usr/bin/curl -q --silent --show-error --proto '=https' --connect-timeout 10 --max-time 30 --max-filesize 67108864 --dump-header headers --output "$output" --write-out '%{http_code}' --url "$url")
    [[ $(/usr/bin/stat -f '%z' headers) -le 65536 ]]
    case $code in
      200) return 0;;
      301|302|303|307|308)
        location=$(/usr/bin/awk 'tolower($1)=="location:" {sub(/^[^:]*:[[:space:]]*/, ""); sub(/\r$/, ""); print}' headers)
        [[ -n $location && $location != *$'\n'* && $location != *$'\r'* ]]
        url=$location;;
      *) return 1;;
    esac
  done
  return 1
}
release_id=$(/usr/bin/osascript -l JavaScript -e "$metadata_script" "$selection" "$version" id)
[[ $release_id =~ ^[0-9]+$ ]]
fetch "https://api.github.com/repos/dennisyang101/vpn-split/releases/$release_id" release.json
[[ $(/usr/bin/stat -f '%z' release.json) -le 1048576 ]]
[[ $(/usr/bin/osascript -l JavaScript -e "$metadata_script" "$selection" "$version" verify "$stage/release.json") == verified-release ]]
fetch "https://github.com/dennisyang101/vpn-split/releases/download/v$version/$asset.sha256" checksum
[[ $(/usr/bin/stat -f '%z' checksum) -le 1024 ]]
printf '%s  %s\n' "$expected" "$asset" > expected
/usr/bin/cmp -s checksum expected
fetch "https://github.com/dennisyang101/vpn-split/releases/download/v$version/$asset" "$asset"
/usr/bin/shasum -a 256 "$asset" > actual
/usr/bin/cmp -s actual expected
[[ $(/usr/bin/tar -itzf "$asset") == vpn-split ]]
listing=$(/usr/bin/tar -itvzf "$asset")
[[ $listing == -* && $listing != *$'\n'* ]]
/usr/bin/tar -ixzOf "$asset" vpn-split > verified-binary
/bin/mv verified-binary vpn-split
/bin/chmod 500 vpn-split
/bin/chmod 500 "$stage"
# This executable is independently fetched, verified and root-owned, not the caller's stage_path.
./vpn-split __update-root "$selection" "$plan" "$action"
