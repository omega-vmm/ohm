CHIPS := $(patsubst examples/%/ohm.toml,%,$(wildcard examples/*/ohm.toml))
DRIVERS := $(wildcard examples/*/driver)
# The omega-vmm the chips boot under: by default the commit of Cargo.lock,
# checked out in build/omega-vmm; or a checkout of your own.
OMEGA_VMM ?= build/omega-vmm
export OMEGA_VMM := $(abspath $(OMEGA_VMM))
VMM := $(MAKE) -C $(OMEGA_VMM)

export UV_LOCKED := 1
export OBJCACHE ?= $(shell command -v ccache)

.DEFAULT_GOAL := help

help: ## List targets; `cargo ohm help` for a chip's
	@echo "usage: make <target>   chips: $(CHIPS)"
	@grep -hE '^[a-z0-9-]+:.*## ' $(MAKEFILE_LIST) | awk -F':.*## ' '{printf "  %-17s %s\n", $$1, $$2}'

lint: fetch-cad venv ## rustfmt and clippy; Verilator -Wall and clippy on every chip
	cargo fmt --all --check
	cargo clippy --all-targets -- -D warnings
	$(foreach c,$(CHIPS),cargo ohm build $(c) &&) true

test: fetch-cad venv templates ## RTL, simulator and conformance tests (no VM)
	cargo test
	$(foreach c,$(CHIPS),cargo ohm test $(c) &&) true

TEMPLATES := blank rust

templates: fetch-cad venv ## Each of ohm new's own templates, made and tested
	rm -rf target/templates
	$(foreach t,$(TEMPLATES),cargo ohm new target/templates/$(t)_chip --template $(t) >/dev/null && \
		cargo ohm test target/templates/$(t)_chip &&) true

all: fetch-cad venv vmm guest ## Build omega-vmm, every chip's server, the e2e runners and the guest images
	cargo build --release
	$(foreach c,$(CHIPS),cargo ohm build $(c) &&) true

vmm: fetch-omega-vmm ## Build omega-vmm and the e2e runners
	$(VMM) vmm
	cargo build --release -p chip-e2e

fetch-cad:
	tools/fetch.sh cad

fetch-debs:
	tools/fetch.sh debs

fetch-omega-vmm:
	tools/fetch.sh omega-vmm

fetch-ubuntu: fetch-debs fetch-omega-vmm
	$(VMM) fetch-ubuntu

venv:
	uv sync --quiet

compile-commands: fetch-omega-vmm ## compile_commands.json for clangd in the chips' driver/
	$(VMM) fetch
	$(foreach d,$(DRIVERS),$(MAKE) -C $(d) compile_commands.json &&) true

guest: venv fetch-omega-vmm ## omega-vmm's guest image, and over it build/chips.cpio: the chips' drivers and chip-guest
	$(VMM) guest
	$(foreach d,$(DRIVERS),$(MAKE) -C $(d) &&) true
	tools/mkchips.sh build/chips.cpio

e2e: vmm guest ## Test SR-IOV, hot-plug and P2P DMA of chips behind switches
	cargo ohm build accel0
	cargo ohm build nvme0
	target/release/chip-e2e fabric
	target/release/chip-e2e p2p

dist: fetch-cad venv ## Static release binaries build/dist/omega-<chip>-x86_64-linux (needs Docker)
	$(foreach c,$(CHIPS),cargo ohm build $(c) --target dist &&) true

dist-e2e: dist vmm guest ## `cargo ohm preview` with each release binary
	$(foreach c,$(CHIPS),cargo ohm preview $(c) --bin build/dist/omega-$(c)-x86_64-linux &&) true

check: lint test ## Lint and test; synthesize and boot every chip; `e2e`
	$(foreach c,$(CHIPS),cargo ohm build $(c) --target synth && cargo ohm preview $(c) &&) true
	$(MAKE) e2e

clean: ## Remove build outputs (keeps downloads)
	cargo clean
	$(foreach d,$(DRIVERS),$(MAKE) -C $(d) clean &&) true
	[ ! -d $(OMEGA_VMM) ] || $(VMM) clean

distclean: clean ## Also remove build/ and .venv; keeps the download cache
	[ ! -d $(OMEGA_VMM) ] || $(VMM) distclean
	rm -rf build .venv

.PHONY: help lint test templates all vmm fetch-cad fetch-debs fetch-omega-vmm fetch-ubuntu venv compile-commands guest e2e \
	dist dist-e2e check clean distclean
