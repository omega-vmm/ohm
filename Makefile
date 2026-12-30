# This repository's own checks. Working on a chip needs only `ohm`.

CHIPS := $(patsubst %/ohm.toml,%,$(wildcard examples/*/ohm.toml))
MODELED := $(patsubst %/model/lib.rs,%,$(wildcard examples/*/model/lib.rs))
GRADED := $(patsubst %/ohm.toml,%,$(shell grep -l '^\[grade\]' examples/*/ohm.toml))
OHM := cargo ohm
MUSL := $(subst arm64,aarch64,$(shell uname -m))-unknown-linux-musl
ifeq ($(shell uname),Darwin)
# Its cc links no ELF; the toolchain's own linker does.
export CARGO_TARGET_AARCH64_UNKNOWN_LINUX_MUSL_LINKER := rust-lld
endif
DIST := $(CURDIR)/target/dist

.DEFAULT_GOAL := help

help: ## List targets
	@grep -hE '^[a-z0-9-]+:.*## ' $(MAKEFILE_LIST) | awk -F':.*## ' '{printf "  %-13s %s\n", $$1, $$2}'

toolchain: ## Install Verilator, Yosys and PeakRDL into ohm's cache
	$(OHM) toolchain install

lint: toolchain ## rustfmt, Clippy, and `ohm check` on every chip
	cargo fmt --all --check
	cargo clippy --all-targets -- -D warnings
	cargo clippy -p ohm --test grade -- -D warnings
	$(foreach c,$(CHIPS),$(OHM) -C $(c) check &&) true

test: toolchain templates ## Unit, simulator and conformance tests, and every chip's (no VM)
	cargo test
	$(foreach c,$(CHIPS),$(OHM) -C $(c) test --sim &&) true
	$(OHM) --config 400g -C examples/virtio_net0 test --sim
	$(foreach c,$(MODELED),$(OHM) -C $(c) test --sim --model &&) true

templates: toolchain ## Make each of `ohm new`'s templates, and test it
	rm -rf target/templates
	$(foreach t,blank rust,$(OHM) new target/templates/$(t)_chip --template $(t) >/dev/null && \
		$(OHM) -C target/templates/$(t)_chip test &&) true
	$(OHM) -C target/templates/rust_chip test --model

e2e: toolchain ## SR-IOV, hot-plug, AER and P2P of chips behind switches
	$(OHM) toolchain install vm
	$(OHM) -C examples/accel0 build
	$(OHM) -C examples/nvme0 build
	cargo build --release -p ohm-e2e
	cargo build --release -p ohm-guest --target $(MUSL)
	target/release/ohm-e2e --module examples/accel0/driver/accel.ko fabric
	target/release/ohm-e2e p2p

check: lint test chips test-grade grade e2e ## All of it

chips: toolchain ## Synthesize every chip, and check it in a lab
	$(foreach c,$(CHIPS),$(OHM) -C $(c) synth && $(OHM) -C $(c) ci &&) true

test-grade: toolchain ## `ohm grade` on candidates that cheat
	cargo test -p ohm --test grade

grade: toolchain ## Score every chip with a [grade] as it is, its lab too
	$(foreach c,$(GRADED),$(OHM) -C $(c) grade --lab &&) true

harbor-image: ## ohm and its toolchain in an image, for Harbor's tasks (needs Docker)
	docker build -t ohm-harbor -f harbor/Dockerfile .

harbor: harbor-image ## Harbor's tasks, solved and left as they are (needs Harbor)
	harbor run -p harbor/tasks -a oracle -o target/harbor -y -q
	harbor run -p harbor/tasks -a nop -o target/harbor -y -q

dist: ## Static release binaries of every chip, in target/dist (needs Docker)
	$(foreach c,$(CHIPS),$(OHM) -C $(c) dist &&) true

dist-ci: dist ## `ohm ci` with each release binary
	$(foreach c,$(CHIPS),$(OHM) -C $(c) ci --bin target/dist/omega-$(notdir $(c))-x86_64-linux &&) true

release: ## A static `ohm`, as a release has it, in target/dist (needs Docker)
	docker build -q -t ohm-dist -f crates/ohm/Dockerfile . >/dev/null
	mkdir -p $(DIST)
	docker run --rm --user $$(id -u):$$(id -g) -v $(CURDIR):$(CURDIR) -w $(CURDIR) \
		-e HOME=/tmp -e CARGO_HOME=$(DIST)/cargo -e CARGO_TARGET_DIR=$(DIST)/target \
		-e OHM_COMMIT=$$(git rev-parse HEAD) ohm-dist \
		sh -c 'cargo build --release --locked --quiet -p ohm && strip -o $(DIST)/ohm $(DIST)/target/release/ohm'
	tar -C $(DIST) --owner=0 --group=0 -czf $(DIST)/ohm-x86_64-linux.tar.gz ohm

test-release: release ## Install that `ohm` on a clean Ubuntu, and test a new chip with it
	tools/test-install

clean: ## Remove what was built; keeps ohm's cache
	cargo clean
	rm -rf $(addsuffix /target,$(CHIPS))

.PHONY: help toolchain lint test templates e2e check chips test-grade grade harbor-image harbor dist dist-ci release test-release clean
