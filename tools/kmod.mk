# A driver's module, built against the guest's kernel, with gen/$(REGS).h,
# PeakRDL's C header of $(RDL), the registers it drives.
top := $(abspath $(CURDIR)/../..)
OMEGA_VMM ?= $(top)/build/omega-vmm
KVER := $(shell . $(OMEGA_VMM)/versions.env && echo $$KVER)

KDIR ?= $(OMEGA_VMM)/build/kernel/$(KVER)/build
CC := x86_64-linux-gnu-gcc-13

modules compile_commands.json: gen/$(REGS).h
	$(MAKE) -C $(KDIR) M=$(CURDIR) CC=$(CC) $@

gen/$(REGS).h: $(top)/$(RDL) $(wildcard $(top)/ip/*/*.rdl)
	mkdir -p gen
	uv run --project $(top) --quiet peakrdl c-header --linux-kernel \
		$(addprefix -I ,$(wildcard $(top)/ip/*/)) $< -o $@

clean:
	$(MAKE) -C $(KDIR) M=$(CURDIR) CC=$(CC) $@
	rm -rf gen

.PHONY: modules clean compile_commands.json
