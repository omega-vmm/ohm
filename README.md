# ohm

ohm builds PCI Express devices. You write a device in SystemVerilog or Rust,
test it against a simulated root complex, and run it in a Linux guest under
[omega-vmm](https://github.com/omega-vmm/omega-vmm), where Linux drives it
with its own drivers. While the guest runs, `ohm dev` rebuilds the device on
every save and hot-swaps it in, as if you had pulled the card and put in a
new one.

```sh
cargo install --git https://github.com/omega-vmm/ohm ohm-cli

ohm new mynic && cd mynic
ohm test     # tests on a simulated root complex; no VM
ohm dev      # a Linux guest with the device; every save swaps in a new build
```

The first time it needs them, ohm installs pinned versions of Verilator,
Yosys and PeakRDL into `~/.cache/ohm`. You need Linux on x86-64, Rust and a
C++ compiler; booting a guest also needs `/dev/kvm`.

## A device

A device is a directory:

| | |
| --- | --- |
| `ohm.toml` | Its name, its dependencies, and `[chip]`: what it presents on PCI Express, such as IDs, BARs, MSI-X, SR-IOV and ATS |
| `regs.rdl` | Its registers, in SystemRDL. ohm generates the register block, Rust constants for tests, and C headers for a driver |
| `rtl/` | Its logic, in SystemVerilog. The top module is named after the chip |
| `src/lib.rs` | Or its logic in Rust, instead of `rtl/` |
| `tests/` | Its tests, in Rust |
| `driver/` | Its Linux driver, if no standard class driver fits: a `Kbuild` and C sources |

Everything ohm generates goes in the device's `target/`.

```toml
[package]
name = "mynic"
version = "0.1.0"

[dependencies]
virtio_pci = "0.1"

[chip]
e2e = "e2e-guest virtio-net"

[chip.pcie]
vendor-id = 0x1af4
device-id = 0x1041
class-code = 0x020000
bar0 = 0x4000
msix = { vectors = 3, table-offset = 0x2000 }
```

## Commands

| Command | What it does |
| --- | --- |
| `ohm new <path>` | Create a device from a template: `blank`, `rust`, or one of the examples |
| `ohm check` | Lint the RTL with Verilator and the Rust with Clippy |
| `ohm test` | Run the device's tests, plus the conformance tests every device must pass |
| `ohm build` | Build the device's server, and its driver |
| `ohm dev` | Boot a guest with the device and hot-swap each new build. Ctrl-A `r` rebuilds now, `t` runs the tests, `q` quits |
| `ohm e2e` | Boot a guest and run the device's end-to-end check through its driver |
| `ohm synth` | Synthesize to generic gates; fail on latches; report cells, flip-flops and logic depth |
| `ohm docs` | Write HTML documentation of the registers |
| `ohm dist` | Build a static release binary of the device's server, in Docker |
| `ohm add`, `remove`, `tree`, `update` | Manage dependencies |
| `ohm toolchain install`, `list`, `which` | Manage the tools ohm uses |

Commands act on the device in the current directory. `-C <dir>` picks
another one.

## Dependencies

```sh
ohm add spram                                   # from the standard IP
ohm add common_cells --git https://github.com/pulp-platform/common_cells
ohm add mylib --path ../mylib
ohm tree
```

The standard IP lives in [`ip/`](ip): AXI blocks and the core's ports,
virtio's PCI transport, and RAMs. A version alone, such as `spram = "0.1"`,
refers to it. A git dependency resolves to the newest tag its version
allows, and `ohm.lock` records the commit until you run `ohm update`. A
dependency can also be a Bender package (`Bender.yml`) or a FuseSoC core
(`*.core`); ohm reads its file list and dependencies. No package lists its
own files: ohm compiles each SystemVerilog `package` before the files that
use it.

## How a device is built

```
guest driver ── root port ── PCIe link ── hard IP   a model of AMD PG213's user interface
                                          shell     bridges the hard IP to AXI
                                          core      your logic: RTL, or a Rust Device
```

The core sees only AXI, as an AWS F2 custom logic does:

| Port | AXI | AWS F2 |
| --- | --- | --- |
| `s_axil_*` | BAR0, AXI4-Lite | OCL |
| `s_axi_*` | BAR2, 512-bit AXI4 | PCIS |
| `m_axi_*` | DMA, 512-bit AXI4 with IDs | PCIM |
| `irq_*` | MSI-X | `apppf_irq` |

A core declares the groups of [`pcie_core.svh`](ip/axi/rtl/pcie_core.svh)
it uses, and the shell ties off the rest. By default the shell is written
in Rust. [`pcie_axi_bridge`](ip/pcie_axi_bridge) is the same shell in RTL:
it passes the same tests and synthesizes. A device with its own datapath can
write its own shell on the hard IP's streams.

## Examples

| | |
| --- | --- |
| [`nvme0`](examples/nvme0) | NVMe 1.2 controller, with 2 VFs, ATS and a 2 MiB controller memory buffer |
| [`virtio_net0`](examples/virtio_net0) | virtio-net on a host tap |
| [`virtio_blk0`](examples/virtio_blk0) | virtio-blk on on-chip RAM |
| [`accel0`](examples/accel0) | SR-IOV accelerator with an out-of-tree driver |
| [`dpu0`](examples/dpu0) | A DPU. It gives the host virtio-net functions, and on a second link gives its own OS an eSwitch manager, whose driver offloads tc flower rules, and with them Open vSwitch's flows |

`ohm new mydev --template nvme0` starts from any of them.

## Working on ohm

```sh
make test    # every unit, simulator and conformance test, and every example's; no VM
make lint    # rustfmt, Clippy, and `ohm check` on every example
make e2e     # SR-IOV, hot-plug, AER and P2P of devices behind switches
make check   # all of the above, plus synthesis and a guest for every example
```

`cargo ohm` runs the `ohm` of this checkout. omega-vmm is built at the
commit that `Cargo.lock` pins. To work on both at once, set
`OMEGA_VMM=../omega-vmm` and patch its crates in with
`[patch."https://github.com/omega-vmm/omega-vmm"]`. Guests need the packages
in [`apt-requirements.txt`](apt-requirements.txt) to build drivers and
images. See [CONTRIBUTING.md](CONTRIBUTING.md).

## License

[MIT](LICENSE).
