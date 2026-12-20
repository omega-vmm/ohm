CHIPS := $(patsubst chips/%/chip.toml,%,$(wildcard chips/*/chip.toml))
WORKSPACES := Cargo.toml omega-vmm/Cargo.toml

export UV_LOCKED := 1
FUSESOC := uv run --quiet fusesoc --config fusesoc.conf
export OBJCACHE ?= $(shell command -v ccache)

.DEFAULT_GOAL := help

help: ## List targets; `cargo chip help` for a chip's
	@echo "usage: make <target>   chips: $(CHIPS)"
	@grep -hE '^[a-z0-9-]+:.*## ' $(MAKEFILE_LIST) | awk -F':.*## ' '{printf "  %-17s %s\n", $$1, $$2}'

lint: fetch-cad venv ## Verilator -Wall on every chip and the RTL bridge, rustfmt and clippy
	$(foreach c,$(CHIPS),cargo chip lint $(c) &&) true
	PATH=$(CURDIR)/build/bin:$$PATH $(FUSESOC) run --no-export --build-root build/fusesoc/lint-pcie_axi_bridge --target lint omega:ip:pcie_axi_bridge
	$(foreach w,$(WORKSPACES),cargo fmt --all --check --manifest-path $(w) &&) true
	$(foreach w,$(WORKSPACES),cargo clippy --all-targets --manifest-path $(w) -- -D warnings &&) true

test: fetch-cad venv ## RTL, simulator, conformance and VMM tests (no VM)
	$(foreach w,$(WORKSPACES),cargo test --manifest-path $(w) &&) true

all: fetch-cad venv guest ## Build omega-vmm, omega-remote, the e2e runner, every chip's server and the guest image
	$(foreach w,$(WORKSPACES),cargo build --release --manifest-path $(w) &&) true

vmm: ## Build omega-vmm, omega-remote and the e2e runner
	cargo build --release --manifest-path omega-vmm/Cargo.toml -p omega-vmm -p vmm-api -p e2e-runner

fetch:
	tools/fetch.sh vm

fetch-cad:
	tools/fetch.sh cad

fetch-ubuntu:
	tools/fetch.sh ubuntu

venv:
	uv sync --quiet

compile-commands: fetch ## compile_commands.json for clangd in drivers/
	$(foreach d,$(wildcard drivers/*),$(MAKE) -C $(d) compile_commands.json &&) true

guest: fetch venv ## The guest image build/guest.cpio, with drivers/ and the e2e tests
	$(foreach d,$(wildcard drivers/*),$(MAKE) -C $(d) &&) true
	tools/mkinitramfs.sh build/guest.cpio

vmm-e2e: vmm guest ## Test SR-IOV, hot-plug and P2P DMA behind switches, CPU topology and NUMA, and the VMM's virtio devices
	cargo build --release -p accel0 -p nvme0
	target/release/e2e fabric
	target/release/e2e p2p
	target/release/e2e topology
	target/release/e2e virtio

ubuntu: vmm fetch-ubuntu ## Boot Ubuntu's cloud image from virtio-blk and give its console (examples/ubuntu.sh)
	examples/ubuntu.sh

ubuntu-e2e: vmm fetch-ubuntu ## Boot Ubuntu's cloud image from virtio-blk; cloud-init checks its root and kernel
	target/release/e2e ubuntu

nvidia: fetch ## NVIDIA's driver for the guest, build/nvidia.cpio, to load after the guest image
	tools/fetch.sh nvidia
	tools/mknvidia.sh build/nvidia.cpio

vfio-e2e: vmm guest nvidia ## Test the host GPU at DEVICE, bound by tools/vfio-bind.sh, through NVIDIA's driver
	$(if $(DEVICE),,$(error DEVICE=DOMAIN:BUS:DEVICE.FUNCTION is required))
	target/release/e2e vfio $(DEVICE)

dist: fetch-cad venv ## Static release binaries build/dist/omega-<chip>-x86_64-linux (needs Docker)
	$(foreach c,$(CHIPS),tools/dist/build.sh $(c) &&) true

dist-e2e: dist vmm guest ## `cargo chip e2e` with each release binary
	$(foreach c,$(CHIPS),cargo chip e2e $(c) --bin build/dist/omega-$(c)-x86_64-linux &&) true

check: lint test ## Lint and test; synthesize and boot every chip; `vmm-e2e`
	$(foreach c,$(CHIPS),cargo chip synth $(c) && cargo chip e2e $(c) &&) true
	$(MAKE) vmm-e2e

clean: ## Remove build outputs (keeps downloads)
	cargo clean
	$(foreach d,$(wildcard drivers/*),$(MAKE) -C $(d) clean &&) true
	rm -rf build/fusesoc

distclean: clean ## Also remove build/ and .venv; keeps the download cache
	rm -rf build .venv

.PHONY: help lint test all vmm fetch fetch-cad fetch-ubuntu venv compile-commands guest vmm-e2e \
	ubuntu ubuntu-e2e nvidia vfio-e2e dist dist-e2e check clean distclean
