CHIPS := $(patsubst examples/%/chip.toml,%,$(wildcard examples/*/chip.toml))
VMM := $(MAKE) -C ../omega-vmm

export UV_LOCKED := 1
FUSESOC := uv run --quiet fusesoc --config fusesoc.conf
export OBJCACHE ?= $(shell command -v ccache)

.DEFAULT_GOAL := help

help: ## List targets; `cargo chip help` for a chip's, `make -C ../omega-vmm` for the VMM's
	@echo "usage: make <target>   chips: $(CHIPS)"
	@grep -hE '^[a-z0-9-]+:.*## ' $(MAKEFILE_LIST) | awk -F':.*## ' '{printf "  %-17s %s\n", $$1, $$2}'

lint: fetch-cad venv ## Verilator -Wall on every chip and the RTL bridge, rustfmt and clippy
	$(foreach c,$(CHIPS),cargo chip lint $(c) &&) true
	PATH=$(CURDIR)/build/bin:$$PATH $(FUSESOC) run --no-export --build-root build/fusesoc/lint-pcie_axi_bridge --target lint omega:ip:pcie_axi_bridge
	cargo fmt --all --check
	cargo clippy --all-targets -- -D warnings

test: fetch-cad venv ## RTL, simulator and conformance tests (no VM)
	cargo test

all: fetch-cad venv vmm guest ## Build omega-vmm, every chip's server, the e2e runners and the guest images
	cargo build --release

vmm: ## Build omega-vmm and the e2e runners
	$(VMM) vmm
	cargo build --release -p chip-e2e

fetch-cad:
	tools/fetch.sh cad

fetch-debs:
	tools/fetch.sh debs

fetch-ubuntu: fetch-debs
	$(VMM) fetch-ubuntu

venv:
	uv sync --quiet

compile-commands: ## compile_commands.json for clangd in drivers/
	$(VMM) fetch
	$(foreach d,$(wildcard drivers/*),$(MAKE) -C $(d) compile_commands.json &&) true

guest: venv ## omega-vmm's guest image, and over it build/chips.cpio: drivers/ and chip-guest
	$(VMM) guest
	$(foreach d,$(wildcard drivers/*),$(MAKE) -C $(d) &&) true
	tools/mkchips.sh build/chips.cpio

e2e: vmm guest ## Test SR-IOV, hot-plug and P2P DMA of chips behind switches
	cargo build --release -p accel0 -p nvme0
	target/release/chip-e2e fabric
	target/release/chip-e2e p2p

dist: fetch-cad venv ## Static release binaries build/dist/omega-<chip>-x86_64-linux (needs Docker)
	$(foreach c,$(CHIPS),tools/dist/build.sh $(c) &&) true

dist-e2e: dist vmm guest ## `cargo chip e2e` with each release binary
	$(foreach c,$(CHIPS),cargo chip e2e $(c) --bin build/dist/omega-$(c)-x86_64-linux &&) true

check: lint test ## Lint and test; synthesize and boot every chip; `e2e`; omega-vmm's `check`
	$(foreach c,$(CHIPS),cargo chip synth $(c) && cargo chip e2e $(c) &&) true
	$(MAKE) e2e
	$(VMM) check

clean: ## Remove build outputs (keeps downloads)
	cargo clean
	$(foreach d,$(wildcard drivers/*),$(MAKE) -C $(d) clean &&) true
	rm -rf build/fusesoc
	$(VMM) clean

distclean: clean ## Also remove build/ and .venv; keeps the download cache
	rm -rf build .venv
	$(VMM) distclean

.PHONY: help lint test all vmm fetch-cad fetch-debs fetch-ubuntu venv compile-commands guest e2e \
	dist dist-e2e check clean distclean
