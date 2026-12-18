SHELLS := vpn-split menu/vpn-split.1m.sh install.command uninstall.command lib/routing-service.sh tests/test.sh
.PHONY: check test lint
check: test lint

test:
	cargo test --quiet
	/bin/bash tests/test.sh
	python3 tests/test_integration.py
	python3 tests/test_dns.py

lint:
	@set -e; for f in $(SHELLS); do /bin/bash -n "$$f"; done
	shellcheck -x -P SCRIPTDIR $(SHELLS)
