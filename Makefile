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
TAP     ?= pcie-tap0
BOOT    := $(if $(shell grep -l eth_rx_valid $(CHIP_DIR)/rtl/$(CHIP)_top.sv),--tap $(TAP))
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
	uv run peakrdl regblock $(RDL_INC) $(RDL) --cpuif passthrough -o $(CHIP_DIR)/rtl/gen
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
	PATH=$(CURDIR)/build/bin:$$PATH $(FUSESOC) run --no-export --build-root build/fusesoc/lint-$(CHIP) --target lint pcie:chip:$(CHIP)
	PATH=$(CURDIR)/build/bin:$$PATH $(FUSESOC) run --no-export --build-root build/fusesoc/lint-pcie_ep --target lint pcie:ip:pcie_ep
	cargo fmt --check
	cargo clippy --all-targets -- -D warnings

synth: fetch-cad ## Synthesize to generic gates; fail on latches or unsynthesizable RTL
	uv run --quiet tools/synth.py pcie:chip:$(CHIP) --yosys $(YOSYS) \
		--build-root build/fusesoc/synth-$(CHIP) --out $(OUT)

test: fetch-cad venv ## RTL and bridge tests (no VM)
	cargo test

sim: fetch-cad venv ## Build the chip's vfio-user device server
	cargo build --release -p $(CHIP)

wave: ## Open the waveform from the last `tools/boot --trace`
	$(WAVE_VIEWER) $(OUT)/trace.vcd

fetch:
	tools/fetch.sh vm

fetch-cad:
	tools/fetch.sh cad

venv:
	uv sync --quiet

driver: fetch ## Build the chip's out-of-tree kernel modules, if any
	$(foreach d,$(DRIVERS),$(MAKE) -C $(d) &&) true

compile-commands: fetch ## compile_commands.json for clangd in the chip's drivers
	$(foreach d,$(DRIVERS),$(MAKE) -C $(d) compile_commands.json &&) true

initramfs: driver
	tools/mkinitramfs.sh $(CHIP) $(OUT)/initramfs.cpio

e2e: ## Boot a guest and run the chip's tests/e2e.sh; Ethernet on TAP=pcie-tap0
	tools/boot $(CHIP) --e2e $(BOOT)

dist: fetch-cad venv ## Static release binary build/dist/vfio-user-<chip>-x86_64-linux (needs Docker)
	tools/dist/build.sh $(CHIP)

dist-e2e: dist ## `e2e` with the release binary
	tools/boot $(CHIP) --sim build/dist/vfio-user-$(CHIP)-x86_64-linux --e2e $(BOOT)

check: lint check-regs synth test e2e ## Lint, generated-file check, synthesis, tests, e2e

check-all: ## `check` for every chip
	$(foreach c,$(CHIPS),$(MAKE) CHIP=$(c) check &&) true

dist-e2e-all: ## `dist-e2e` for every chip
	$(foreach c,$(CHIPS),$(MAKE) CHIP=$(c) dist-e2e &&) true

clean: ## Remove build outputs (keeps downloads)
	cargo clean
	$(foreach d,$(DRIVERS),$(MAKE) -C $(d) clean &&) true
	rm -rf build/fusesoc $(OUT)

distclean: clean ## Also remove build/ and .venv; keeps the download cache
	rm -rf build .venv

.PHONY: help regs check-regs docs lint synth test sim wave fetch fetch-cad driver compile-commands \
	initramfs venv e2e dist dist-e2e check check-all dist-e2e-all clean distclean
