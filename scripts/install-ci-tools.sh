#!/bin/bash
# Pinned upstream macOS Intel binaries avoid Homebrew source builds on CI.
set -euo pipefail
cd "${RUNNER_TEMP:?}"
mkdir -p vpn-split-ci-tools
curl --fail --silent --show-error --location --retry 3 \
  https://github.com/koalaman/shellcheck/releases/download/v0.12.0/shellcheck-v0.12.0.darwin.x86_64.tar.gz \
  -o shellcheck.tar.gz
curl --fail --silent --show-error --location --retry 3 \
  https://github.com/rhysd/actionlint/releases/download/v1.7.12/actionlint_1.7.12_darwin_amd64.tar.gz \
  -o actionlint.tar.gz
printf '%s\n' \
  '5d7d970bb3b1f4bbc085bb832931732628969873df9e13678cd0204ab540fc65  shellcheck.tar.gz' \
  '5b44c3bc2255115c9b69e30efc0fecdf498fdb63c5d58e17084fd5f16324c644  actionlint.tar.gz' \
  | shasum -a 256 -c -
tar -xzf shellcheck.tar.gz -C vpn-split-ci-tools --strip-components=1 shellcheck-v0.12.0/shellcheck
tar -xzf actionlint.tar.gz -C vpn-split-ci-tools actionlint
printf '%s\n' "$PWD/vpn-split-ci-tools" >> "${GITHUB_PATH:?}"
vpn-split-ci-tools/shellcheck --version
vpn-split-ci-tools/actionlint --version
