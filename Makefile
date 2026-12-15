CHIP ?= accel0
CHIPS := $(notdir $(wildcard chips/*))
CHIP_DIR := chips/$(CHIP)
ifeq ($(wildcard $(CHIP_DIR)),)
$(error no chip $(CHIP); chips: $(CHIPS))
endif

export UV_LOCKED := 1
FUSESOC := uv run --quiet fusesoc --config fusesoc.conf
YOSYS   := build/oss-cad-suite/bin/yosys
RDL     := $(CHIP_DIR)/$(CHIP).rdl
RDL_INC := $(addprefix -I ,$(wildcard ip/*))
DRIVERS := $(wildcard $(addprefix drivers/,$(file <$(CHIP_DIR)/kernel-modules)))
TAP     ?= omega-tap0
SIM_ARGS := $(if $(shell grep -l eth_rx_valid $(CHIP_DIR)/rtl/$(CHIP).sv),--tap $(TAP))
OUT     := build/$(CHIP)
WAVE_VIEWER ?= surfer
export OBJCACHE ?= $(shell command -v ccache)

REGS_GEN := $(CHIP_DIR)/rtl/gen $(CHIP_DIR)/src/regs.rs \
	$(foreach d,$(DRIVERS),$(d)/gen/$(CHIP)_regs.h $(d)/gen/$(CHIP)_id.h)

.DEFAULT_GOAL := help

help: ## List targets
	@echo "usage: make <target> [CHIP=$(CHIP)]   chips: $(CHIPS)"
	@grep -hE '^[a-z0-9-]+:.*## ' $(MAKEFILE_LIST) | awk -F':.*## ' '{printf "  %-17s %s\n", $$1, $$2}'

regs: ## Regenerate register RTL, C headers and Rust constants from SystemRDL
	uv run peakrdl regblock $(RDL_INC) $(RDL) --cpuif axi4-lite-flat -o $(CHIP_DIR)/rtl/gen
	$(foreach d,$(DRIVERS),uv run peakrdl c-header $(RDL_INC) --linux-kernel $(RDL) -o $(d)/gen/$(CHIP)_regs.h &&) true
	uv run tools/rdlgen.py $(RDL_INC) $(RDL) \
		--rust $(CHIP_DIR)/src/regs.rs \
		--sv $(CHIP_DIR)/rtl/gen/$(CHIP)_id_pkg.sv \
		$(foreach d,$(DRIVERS),--c $(d)/gen/$(CHIP)_id.h)
	rustfmt --edition 2024 $(CHIP_DIR)/src/regs.rs

check-regs: regs ## Fail if checked-in generated register files are stale
	git diff --exit-code -- $(REGS_GEN)
	@untracked=$$(git ls-files --others --exclude-standard -- $(REGS_GEN)); \
		test -z "$$untracked" || { echo "untracked generated files: $$untracked"; exit 1; }

docs: ## HTML register documentation
	uv run peakrdl html $(RDL_INC) $(RDL) -o $(OUT)/docs
	@echo "open $(OUT)/docs/index.html"

lint: fetch-cad venv ## Verilator -Wall (via FuseSoC), rustfmt and clippy
	PATH=$(CURDIR)/build/bin:$$PATH $(FUSESOC) run --no-export --build-root build/fusesoc/lint-$(CHIP) --target lint omega:chip:$(CHIP)
	PATH=$(CURDIR)/build/bin:$$PATH $(FUSESOC) run --no-export --build-root build/fusesoc/lint-pcie_axi_bridge --target lint omega:ip:pcie_axi_bridge
	cargo fmt --check
	cargo clippy --all-targets -- -D warnings

synth: fetch-cad ## Synthesize to generic gates; fail on latches or unsynthesizable RTL
	uv run --quiet tools/synth.py omega:chip:$(CHIP) --yosys $(YOSYS) \
		--build-root build/fusesoc/synth-$(CHIP) --out $(OUT)

test: fetch-cad venv ## RTL, simulator, conformance and VMM tests (no VM)
	cargo test

all: fetch-cad venv guest ## Build omega-vmm, omega-remote, the e2e runner, every chip's server and the guest image
	cargo build --release

sim: fetch-cad venv ## Build the chip's device server, omega-<chip>
	cargo build --release -p $(CHIP)

vmm: ## Build omega-vmm, omega-remote and the e2e runner
	cargo build --release -p omega-vmm -p vmm-api -p e2e-runner

run: vmm sim guest ## Boot a guest with the chip and give its shell (examples/boot.sh)
	examples/boot.sh $(CHIP) $(SIM_ARGS)

wave: ## Open the chip's waveform, as `examples/boot.sh CHIP --trace build/CHIP/trace.vcd` records it
	$(WAVE_VIEWER) $(OUT)/trace.vcd

fetch:
	tools/fetch.sh vm

fetch-cad:
	tools/fetch.sh cad

fetch-ubuntu:
	tools/fetch.sh ubuntu

venv:
	uv sync --quiet

driver: fetch ## Build the chip's out-of-tree kernel modules, if any
	$(foreach d,$(DRIVERS),$(MAKE) -C $(d) &&) true

compile-commands: fetch ## compile_commands.json for clangd in the chip's drivers
	$(foreach d,$(DRIVERS),$(MAKE) -C $(d) compile_commands.json &&) true

guest: fetch ## The guest image build/guest.cpio, with every chip's drivers and tests
	$(foreach d,$(wildcard drivers/*),$(MAKE) -C $(d) &&) true
	tools/mkinitramfs.sh build/guest.cpio

e2e: vmm sim guest ## Boot a guest and run the chip's guest test; Ethernet on TAP=omega-tap0
	target/release/e2e chip $(CHIP) $(SIM_ARGS)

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

dist: fetch-cad venv ## Static release binary build/dist/omega-<chip>-x86_64-linux (needs Docker)
	tools/dist/build.sh $(CHIP)

dist-e2e: dist vmm guest ## `e2e` with the release binary
	SIM=build/dist/omega-$(CHIP)-x86_64-linux target/release/e2e chip $(CHIP) $(SIM_ARGS)

check: lint check-regs synth test e2e ## Lint, generated-file check, synthesis, tests, e2e

check-all: ## `check` for every chip, and `vmm-e2e`
	$(foreach c,$(CHIPS),$(MAKE) CHIP=$(c) check &&) true
	$(MAKE) vmm-e2e

dist-e2e-all: ## `dist-e2e` for every chip
	$(foreach c,$(CHIPS),$(MAKE) CHIP=$(c) dist-e2e &&) true

clean: ## Remove build outputs (keeps downloads)
	cargo clean
	$(foreach d,$(DRIVERS),$(MAKE) -C $(d) clean &&) true
	rm -rf build/fusesoc $(OUT)

distclean: clean ## Also remove build/ and .venv; keeps the download cache
	rm -rf build .venv

.PHONY: help regs check-regs docs lint synth test all sim vmm run vmm-e2e wave fetch fetch-cad fetch-ubuntu driver \
	compile-commands guest venv e2e nvidia vfio-e2e ubuntu ubuntu-e2e dist dist-e2e check check-all dist-e2e-all clean distclean
