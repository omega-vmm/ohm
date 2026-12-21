# ohm

ohm builds PCI Express devices. You write a chip in SystemVerilog or Rust,
test it against a simulated root complex, and boot it in a Linux guest under
[omega-vmm](https://github.com/omega-vmm/omega-vmm), where Linux drives it
with its own drivers. `ohm dev` rebuilds the chip on every save and swaps it
into the running guest, as if you had pulled the card and put in a new one.

```sh
cargo install --git https://github.com/omega-vmm/ohm ohm

ohm new mychip && cd mychip
ohm test     # on a simulated root complex; no VM
ohm dev      # in a Linux guest; every save swaps in a new build
```

ohm needs Linux on x86-64, Rust and a C++ compiler. Booting a guest also
needs `/dev/kvm`. The first time they are needed, ohm installs pinned
versions of Verilator, Yosys and PeakRDL into `~/.cache/ohm`.

## A chip

`ohm new mychip` makes a chip with three registers, where `SUM` reads as
`OP_A` plus `OP_B`:

```
mychip/
├── ohm.toml       what it is on PCI Express
├── regs.rdl       its registers
├── rtl/mychip.sv  its logic
└── tests/sum.rs   its tests
```

`ohm.toml` gives its IDs and BARs, and can add MSI-X, SR-IOV and ATS:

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

`regs.rdl` describes the registers in SystemRDL. ohm generates the register
block for the RTL, constants for the tests, and C headers for a driver:

```
reg { field { sw = rw; hw = r; } value[31:0] = 0; } OP_A @ 0x00;
reg { field { sw = rw; hw = r; } value[31:0] = 0; } OP_B @ 0x04;
reg { field { sw = r; hw = w; } value[31:0]; } SUM @ 0x08;
```

Constants that the RTL, the tests and the guest's check share go in
`[chip.params]`; ohm gives them to the RTL as `<chip>_params_pkg`, to the
tests as `params`, and to the check's arguments as `{NAME}`.

The top module is named after the chip. The tests are Rust, and run the
chip from reset:

```rust
#[test]
fn sums() {
    let mut rc = ohm_test::endpoint::<Top>();
    rc.mem_write(BAR0 + OP_A, 0xf, 40);
    rc.mem_write(BAR0 + OP_B, 0xf, 2);
    assert_eq!(rc.mem_read(BAR0 + SUM, 0xf), 42);
}
```

`ohm new mychip --template rust` writes the logic in `src/lib.rs` instead of
`rtl/`. A chip with no standard class driver keeps its own in `driver/`, as
a `Kbuild` and C sources.

ohm writes what it generates into the chip's `target/`, except the driver's
headers, which go in `driver/gen/`.

## What the logic sees

```
Linux driver ── root port ── PCIe link ── hard IP   a model of AMD PG213's user interface
                                          shell     bridges the hard IP to AXI
                                          core      your logic
```

The core sees only AXI, in the port groups of
[`pcie_core.svh`](ip/axi/rtl/pcie_core.svh). It declares the groups it
uses, and the shell ties off the rest:

| Group | Ports | |
| --- | --- | --- |
| `PCIE_BAR0` | `s_axil_*` | BAR0, AXI4-Lite |
| `PCIE_BAR2` | `s_axi_*` | BAR2, 512-bit AXI4 |
| `PCIE_DMA` | `m_axi_*` | DMA, 512-bit AXI4 with IDs |
| `PCIE_MSIX` | `irq_*` | MSI-X |

These are the same interfaces an AWS F2 custom logic has: OCL, PCIS, PCIM
and `apppf_irq`. The shell is written in Rust by default.
[`pcie_axi_bridge`](ip/pcie_axi_bridge) is the same shell in RTL: it passes
the same tests and synthesizes. A chip with its own datapath can write its
own shell on the hard IP's streams.

## Commands

| | |
| --- | --- |
| `ohm new <path>` | Create a chip from a template: `blank`, `rust`, or any of the examples |
| `ohm check` | Lint the RTL with Verilator and the Rust with Clippy |
| `ohm test` | Run the chip's tests, and the conformance tests every chip passes |
| `ohm build` | Build the chip's server, and its driver |
| `ohm dev` | Boot a guest with the chip and swap in each new build. Ctrl-A `r` rebuilds, `t` tests, `q` quits |
| `ohm e2e` | Boot a guest and run the chip's end-to-end check through its driver |
| `ohm synth` | Synthesize to generic gates; fail on latches; report cells, flip-flops and logic depth |
| `ohm docs` | Write HTML documentation of the registers |
| `ohm dist` | Build a static release binary of the chip's server, in Docker |
| `ohm add`, `remove`, `tree`, `update` | Manage dependencies |
| `ohm toolchain install`, `list`, `which` | Manage the tools ohm uses |

Each command acts on the chip in the current directory, or in the one that
`-C <dir>` names.

## Dependencies

```sh
ohm add spram                                   # from the standard IP
ohm add common_cells --git https://github.com/pulp-platform/common_cells
ohm add mylib --path ../mylib
```

A version alone, such as `spram = "0.2"`, names a package of the standard
IP in [`ip/`](ip): AXI blocks, virtio's PCI transport, RAMs, a FIFO and an
arbiter. A git dependency resolves to the newest tag its version allows,
and `ohm.lock` keeps that commit until `ohm update`. A dependency can
also be a Bender package (`Bender.yml`) or a FuseSoC core (`*.core`).
Packages don't list their files: ohm compiles each SystemVerilog
`package` before the files that use it.

## Examples

| | |
| --- | --- |
| [`nvme0`](examples/nvme0) | NVMe 1.2 controller, with 2 VFs, ATS and a 2 MiB controller memory buffer |
| [`virtio_net0`](examples/virtio_net0) | virtio-net on a host tap |
| [`virtio_blk0`](examples/virtio_blk0) | virtio-blk on on-chip RAM |
| [`accel0`](examples/accel0) | SR-IOV accelerator with an out-of-tree driver |
| [`dpu0`](examples/dpu0) | A DPU: virtio-net functions for the host, and on a second link an eSwitch manager whose driver offloads tc flower rules, and with them Open vSwitch's flows |

`ohm new mydev --template nvme0` starts from any of them.

## Repository

| | |
| --- | --- |
| [`crates/ohm`](crates/ohm) | The `ohm` command, and the templates `ohm new` uses |
| [`crates/ohm-package`](crates/ohm-package) | Packages of RTL: manifests, dependencies, compile order |
| [`crates/ohm-toolchain`](crates/ohm-toolchain) | The pinned tools of [`toolchain.toml`](toolchain.toml), in ohm's cache |
| [`crates/ohm-build`](crates/ohm-build) | A chip's directory to a model: registers, port wiring, its Rust crate |
| [`crates/ohm-verilator`](crates/ohm-verilator) | SystemVerilog to a model that Rust clocks |
| [`crates/ohm-sim`](crates/ohm-sim) | A simulated chip: its hard IP and AXI shell |
| [`crates/ohm-test`](crates/ohm-test) | The simulated root complex, and the conformance tests every chip passes |
| [`crates/ohm-server`](crates/ohm-server) | Serves a chip to omega-vmm on its PCI Express links |
| [`crates/ohm-e2e`](crates/ohm-e2e), [`ohm-guest`](crates/ohm-guest) | Guests with chips behind switches, and the guest's side of each check |
| [`ip`](ip) | The standard IP |
| [`examples`](examples) | The example chips |

[CONTRIBUTING.md](CONTRIBUTING.md) covers working on ohm itself.

## License

[MIT](LICENSE).
