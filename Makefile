SHELLS := menu/vpn-split.1m.sh scripts/install.sh scripts/install-ci-tools.sh
TARGETS := aarch64-apple-darwin x86_64-apple-darwin
ASSET := vpn-split-macos-universal.tar.gz
export MACOSX_DEPLOYMENT_TARGET := 11.0
.PHONY: check test lint dist clean

check: lint test

test:
	cargo test --locked --quiet
	cargo build --locked --quiet
	python3 tests/test_integration.py

lint:
	cargo fmt --check
	cargo clippy --locked --all-targets --quiet -- -D warnings
	@set -e; for f in $(SHELLS); do /bin/bash -n "$$f"; done
	shellcheck -x $(SHELLS)
	ruff check .
	actionlint .github/workflows/check.yml .github/workflows/release.yml

# Universal binary + checksum + installer, as uploaded to GitHub Releases.
dist:
	@set -e; for t in $(TARGETS); do cargo build --release --locked --target $$t; done
	rm -rf dist && mkdir dist
	lipo -create -output dist/vpn-split $(foreach t,$(TARGETS),target/$(t)/release/vpn-split)
	tar -czf dist/$(ASSET) -C dist vpn-split
	cd dist && shasum -a 256 $(ASSET) > $(ASSET).sha256
	cp scripts/install.sh dist/install.sh
	rm dist/vpn-split

clean:
	rm -rf dist target
