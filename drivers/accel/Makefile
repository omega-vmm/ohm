top := $(abspath $(CURDIR)/../..)
KVER := $(shell . $(top)/versions.env && echo $$KVER)

KDIR ?= $(top)/build/kernel/$(KVER)/build
CC := x86_64-linux-gnu-gcc-13

modules compile_commands.json: gen/accel0_regs.h
	$(MAKE) -C $(KDIR) M=$(CURDIR) CC=$(CC) $@

gen/accel0_regs.h: $(top)/chips/accel0/regs.rdl
	mkdir -p gen
	uv run --project $(top) --quiet peakrdl c-header --linux-kernel $< -o $@

clean:
	$(MAKE) -C $(KDIR) M=$(CURDIR) CC=$(CC) $@
	rm -rf gen

.PHONY: modules clean compile_commands.json
