# Writing a chip

A chip is a directory with an `ohm.toml`. What ohm generates from it goes in
`target/`, and the driver's headers in `driver/gen/`; commit neither.

## `ohm.toml`

`[chip.pcie]` is what the chip presents on PCI Express:

```toml
[package]
name = "mychip"
version = "0.1.0"

[chip.pcie]
vendor-id = 0x1234
device-id = 0x0001
class-code = 0xff0000
bar0 = 0x4000
bar2 = 0x200000                                       # optional, as are these
msix = { vectors = 4, table-offset = 0x2000 }
sriov = { total-vfs = 2, vf-device-id = 0x0002 }
ats = true
```

A chip without RTL, a model or one in Rust, can have 64-bit BARs where a GPU
has them, `bar1` and `bar3`, in place of `bar2`. It gets their accesses as
`Bar::Bar1` and `Bar::Bar3`, in bursts.

The PCI Express capability is at 0x40 in configuration space, MSI-X at 0x80, and
the chip's own, as virtio's, from 0x90 to 0x100. A driver finds them by the list
that links them, but one written for a chip already made may have the address of
its PCI Express capability. `pcie-cap` is that address, and the others stay as
far after it, which leaves less room for the chip's own:

```toml
[chip.pcie]
pcie-cap = 0x60                                       # MSI-X 0xa0, its own 0xb0
```

### Parameters

Constants in `[chip.params]` reach the RTL as the package
`mychip_params_pkg`, the tests as the module `params`, and a
[check](lab.md#checks) as `{NAME}`.

A `[chip.config.NAME]` gives some of them other values. The chip can then be
small to simulate and full size to synthesize:

```toml
[chip.params]
QSIZE = 128

[chip.config.full.params]
QSIZE = 1024
```

```sh
ohm --config full synth
```

## Logic

The logic is a module with the AXI ports of an AWS F2 custom logic. ohm puts
it behind a model of AMD's PCIe hard IP and a shell that turns PCIe into AXI.
The module names the port groups it uses, and the shell ties off the rest:

```systemverilog
module mychip (
    input logic clk,
    input logic rst_n,
    `PCIE_BAR0,  // BAR0, on AXI4-Lite: F2's OCL
    `PCIE_DMA,   // DMA, a 512-bit AXI4 master: F2's PCIM
    `PCIE_MSIX   // MSI-X: F2's apppf_irq
);
```

[`pcie_core.svh`](../ip/axi/rtl/pcie_core.svh) lists every group. The shell
runs in Rust, for speed; [`pcie_axi_bridge`](../ip/pcie_axi_bridge) is the
same shell in RTL, and passes the same tests.

`ohm new mychip --template rust` writes the logic in Rust instead, in
`src/lib.rs`.

## Model

A chip can have a model in Rust, in `model/lib.rs`: a type named after it,
which implements [`ohm_sim::model::Model`](../crates/ohm-sim/src/model.rs).
It is at transaction level, what SystemC calls TLM: it sees whole reads and
writes and has no clock, so a DMA simulates many times faster.

Write one before the RTL, to try a design and start on its driver, or beside
it. `--model` builds the chip from it, and the same tests and driver run:

```sh
ohm test --model
ohm up --model
```

[`accel0`](../examples/accel0/model/lib.rs) has an untimed one, and
[`gemm0`](../examples/gemm0/model/lib.rs) a timed one.

A model of a chip with `ethernet = true` sets `const ETH: bool = true`. It
takes each frame from its Ethernet port whole, in `receive`, and sends those
that `transmit` gives. It always takes a frame, so one it has no room for is
its own to drop.

A model that answers at once is untimed. To estimate how long the chip takes,
have it put its answers in `Events` at the time each is due. PCI Express
takes its own time, the same cycles as for RTL, and a test reads the time
with `RootComplex::time`. `gemm0`'s estimate is within 1% of its RTL's cycles,
and stays so with other numbers of multipliers and other memory latencies.
Under Linux the guest's clock is not the
simulation's, so measure in tests.

`--model` on a chip written in Rust runs its `src/lib.rs` at transaction
level.

## Driver

A chip that no driver in Linux binds keeps its own in `driver/`, as a
`Kbuild` and C sources. `ohm build` builds it, and `ohm up` loads it.
[`accel0`](../examples/accel0) has one.

## Dependencies

```sh
ohm add spram                                   # from the standard IP
ohm add common_cells --git https://github.com/pulp-platform/common_cells
ohm add mylib --path ../mylib
```

The [standard IP](../ip) has AXI blocks, virtio's PCI transport, RAMs, a FIFO
and an arbiter. A dependency can also be a Bender package or a FuseSoC core.
`ohm.lock` pins each git dependency until `ohm update`.
