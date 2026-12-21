# ohm

A fast toolchain for PCI Express devices. Write a chip in SystemVerilog or
Rust, test it in seconds, and boot it under Linux's own drivers before there
is silicon.

```sh
cargo install --git https://github.com/omega-vmm/ohm ohm

ohm new mychip && cd mychip
ohm test     # on a simulated root complex
ohm dev      # in a Linux guest, with every save swapped in
```

`ohm dev` boots a guest under [omega-vmm](https://github.com/omega-vmm/omega-vmm)
with the chip in a PCIe slot. Linux enumerates it, binds its driver and
drives it. Each time you save, ohm rebuilds the chip and swaps it into the
running guest, as if you had pulled the card and put in a new one. A build
that fails leaves the last one in.

- **Real drivers.** The guest runs unmodified Linux. An NVMe controller is
  driven by `nvme`, a virtio-net device by `virtio_net`, and your own device
  by the driver in its `driver/`.
- **Real RTL.** Your logic sees the AXI interfaces of AWS F2 custom logic,
  behind a model of AMD's PCIe hard IP. The RTL you test is the RTL you
  synthesize.
- **The whole fabric.** Chips connect to the VMM over links that carry
  TLPs, so switches, SR-IOV, ATS and peer-to-peer DMA work as they do in a
  server.
- **Registers written once.** `regs.rdl` becomes the register block, the
  tests' constants and the driver's C headers.
- **Nothing else to install.** ohm fetches pinned Verilator, Yosys and
  PeakRDL into `~/.cache/ohm` the first time it needs them.

ohm needs Linux on x86-64, Rust and a C++ compiler. `ohm dev` and `ohm e2e`
also need `/dev/kvm`.

## A chip

```
mychip/
├── ohm.toml       what it is on PCI Express
├── regs.rdl       its registers
├── rtl/mychip.sv  its logic
└── tests/sum.rs   its tests
```

`ohm.toml` gives its IDs and BARs, and can add MSI-X, SR-IOV and ATS.
Constants in `[chip.params]` reach the RTL, the tests and the guest's check.

```toml
[package]
name = "mychip"
version = "0.1.0"

[chip.pcie]
vendor-id = 0x1234
device-id = 0x0001
class-code = 0xff0000
bar0 = 0x1000
```

`regs.rdl` describes the registers in SystemRDL:

```
reg { field { sw = rw; hw = r; } value[31:0] = 0; } OP_A @ 0x00;
reg { field { sw = rw; hw = r; } value[31:0] = 0; } OP_B @ 0x04;
reg { field { sw = r; hw = w; } value[31:0]; } SUM @ 0x08;
```

Tests are Rust, and run the chip from reset:

```rust
#[test]
fn sums() {
    let mut rc = ohm_test::endpoint::<Top>();
    rc.mem_write(BAR0 + OP_A, 0xf, 40);
    rc.mem_write(BAR0 + OP_B, 0xf, 2);
    assert_eq!(rc.mem_read(BAR0 + SUM, 0xf), 42);
}
```

`ohm new mychip --template rust` writes the logic in `src/lib.rs` instead.
A chip with no standard class driver keeps its own in `driver/`, as a
`Kbuild` and C sources. The files of `guest/` are in the guest's `PATH`,
so `e2e` in `[chip]` can name one as the guest's check of the chip, and
`os = "ubuntu"` boots that guest on Ubuntu's cloud image. Nothing ohm
generates is committed: it goes in `target/`, and the driver's headers in
`driver/gen/`.

## Your logic sees AXI

ohm puts a chip's logic behind a model of AMD's PCIe hard IP and a shell
that turns PCIe into AXI. The logic is a module with the ports of an AWS F2
custom logic, so the RTL you test is the RTL you put on an FPGA. It names
the port groups it uses, and the shell ties off the rest:

```systemverilog
module mychip (
    input logic clk,
    input logic rst_n,
    `PCIE_BAR0,  // BAR0, on AXI4-Lite: F2's OCL
    `PCIE_DMA,   // DMA, a 512-bit AXI4 master: F2's PCIM
    `PCIE_MSIX   // MSI-X: F2's apppf_irq
);
```

[`pcie_core.svh`](ip/axi/rtl/pcie_core.svh) lists every group. The shell
runs in Rust, for speed; [`pcie_axi_bridge`](ip/pcie_axi_bridge) is the
same shell in RTL, and passes the same tests.

## Commands

| | |
| --- | --- |
| `ohm new <path>` | Create a chip: `blank`, `rust`, or any example |
| `ohm check` | Lint the RTL with Verilator and the Rust with Clippy |
| `ohm test` | Run the chip's tests, and the conformance tests every chip passes |
| `ohm dev` | Boot a guest and swap in each build. Ctrl-A `r` rebuilds, `t` tests, `q` quits |
| `ohm e2e` | Boot a guest and run the chip's check through its driver |
| `ohm build` | Build the chip's server, and its driver |
| `ohm synth` | Synthesize with Yosys; fail on latches; report cells and logic depth |
| `ohm docs` | Write HTML documentation of the registers |
| `ohm dist` | Build a static release binary of the chip's server, in Docker |
| `ohm add`, `remove`, `tree`, `update` | Manage dependencies |
| `ohm toolchain install`, `list`, `which` | Manage the pinned tools |

Each acts on the chip in the current directory, or in the one `-C <dir>`
names.

## Dependencies

```sh
ohm add spram                                   # from the standard IP
ohm add common_cells --git https://github.com/pulp-platform/common_cells
ohm add mylib --path ../mylib
```

The [standard IP](ip) has AXI blocks, virtio's PCI transport, RAMs, a FIFO
and an arbiter. A dependency can also be a Bender package or a FuseSoC
core. `ohm.lock` pins each git dependency until `ohm update`.

## Examples

| | |
| --- | --- |
| [`nvme0`](examples/nvme0) | NVMe 1.2 controller with 2 VFs, ATS and a 2 MiB controller memory buffer |
| [`virtio_net0`](examples/virtio_net0) | virtio-net on a host tap |
| [`virtio_blk0`](examples/virtio_blk0) | virtio-blk on on-chip RAM |
| [`accel0`](examples/accel0) | SR-IOV accelerator with an out-of-tree driver |
| [`dpu0`](examples/dpu0) | A DPU whose driver offloads Open vSwitch's flows through tc flower |

`ohm new mydev --template nvme0` starts from any of them.

## License

[MIT](LICENSE). [CONTRIBUTING.md](CONTRIBUTING.md) covers working on ohm
itself.
