# This repository's own checks. Working on a chip needs only `ohm`.

CHIPS := $(patsubst %/ohm.toml,%,$(wildcard examples/*/ohm.toml))
OHM := cargo ohm
MUSL := x86_64-unknown-linux-musl

.DEFAULT_GOAL := help

help: ## List targets
	@grep -hE '^[a-z0-9-]+:.*## ' $(MAKEFILE_LIST) | awk -F':.*## ' '{printf "  %-10s %s\n", $$1, $$2}'

toolchain: ## Install Verilator, Yosys and PeakRDL into ohm's cache
	$(OHM) toolchain install

lint: toolchain ## rustfmt, Clippy, and `ohm check` on every chip
	cargo fmt --all --check
	cargo clippy --all-targets -- -D warnings
	$(foreach c,$(CHIPS),$(OHM) -C $(c) check &&) true

test: toolchain templates ## Unit, simulator and conformance tests, and every chip's (no VM)
	cargo test
	$(foreach c,$(CHIPS),$(OHM) -C $(c) test --sim &&) true
	$(OHM) --config 400g -C examples/virtio_net0 test --sim

templates: toolchain ## Make each of `ohm new`'s templates, and test it
	rm -rf target/templates
	$(foreach t,blank rust,$(OHM) new target/templates/$(t)_chip --template $(t) >/dev/null && \
		$(OHM) -C target/templates/$(t)_chip test &&) true

e2e: toolchain ## SR-IOV, hot-plug, AER and P2P of chips behind switches
	$(OHM) toolchain install vm
	$(OHM) -C examples/accel0 build
	$(OHM) -C examples/nvme0 build
	cargo build --release -p ohm-e2e
	cargo build --release -p ohm-guest --target $(MUSL)
	target/release/ohm-e2e --module examples/accel0/driver/accel.ko fabric
	target/release/ohm-e2e p2p

check: lint test ## All of it: lint, test, synthesize every chip, check it in a lab, and e2e
	$(foreach c,$(CHIPS),$(OHM) -C $(c) synth && $(OHM) -C $(c) ci &&) true
	$(MAKE) e2e

dist: ## Static release binaries of every chip, in target/dist (needs Docker)
	$(foreach c,$(CHIPS),$(OHM) -C $(c) dist &&) true

dist-ci: dist ## `ohm ci` with each release binary
	$(foreach c,$(CHIPS),$(OHM) -C $(c) ci --bin target/dist/omega-$(notdir $(c))-x86_64-linux &&) true

clean: ## Remove what was built; keeps ohm's cache
	cargo clean
	rm -rf $(addsuffix /target,$(CHIPS))

.PHONY: help toolchain lint test templates e2e check dist dist-ci clean
