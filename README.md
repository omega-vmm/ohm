# ohm

A place to build PCI Express devices, in SystemVerilog or Rust, which Linux
drives with its own drivers, under [omega-vmm](https://github.com/omega-vmm/omega-vmm). A device is a
chip on omega-vmm's fabric: a model of the PCIe hard IP, a shell, and the
chip's own logic, its core.

```
guest driver ── root port ── PCIe link ── hard IP   Rust, AMD PG213's user interface
                                          shell     AXI bridge, in Rust or RTL
                                          core      RTL, or a Rust Device
```

- **Cores** have only AXI ports, as an AWS F2 custom logic does: BAR0 on
  AXI4-Lite, BAR2 and DMA on 512-bit AXI4 with IDs, and MSI-X. A core
  declares the groups of [`pcie_core.svh`](ip/axi/rtl/pcie_core.svh) it
  uses; the shell ties off the rest.
- **The shell** bridges them to the hard IP with many requests in flight
  each way, sized by Device Control. The one in Rust is the default;
  `pcie_axi_bridge`, in RTL, passes the same tests and synthesizes. A
  design with a datapath of its own writes its own shell on the hard IP's
  streams, in either language.
- **Rust devices** implement `Device` at the same AXI-level boundary,
  without Verilator.

| AWS F2 | Core |
| --- | --- |
| OCL, AXI4-Lite | `s_axil_*`: BAR0 |
| PCIS, 512-bit AXI4 | `s_axi_*`: BAR2 |
| PCIM, 512-bit AXI4 | `m_axi_*`: DMA |
| `apppf_irq` | `irq_*`: MSI-X |

| Chip | |
| --- | --- |
| `nvme0` | NVMe 1.2 controller, 2 VFs, ATS, a 2 MiB CMB |
| `virtio_net0` | virtio-net on a host tap |
| `virtio_blk0` | virtio-blk on on-chip RAM |
| `accel0` | SR-IOV accelerator, [out-of-tree driver](examples/accel0/driver) |
| `dpu0` | DPU: virtio-net functions for the host; on a second link, to the DPU's own OS (Ubuntu), the eSwitch manager, [whose driver](examples/dpu0/driver) represents each vport and offloads tc flower rules, and so Open vSwitch's flows, to its flow table |

## Designing a chip

A chip is a directory, in [`examples/`](examples) or a repository of its own:

| | |
| --- | --- |
| `ohm.toml` | Its package: its name, the IP it depends on, and `[chip]`, what it presents on PCI Express: IDs, BARs, MSI-X, SR-IOV, ATS |
| `regs.rdl` | Its registers, in SystemRDL |
| `<link>.rdl` | Those of another link, a `[chip.link.<link>]`, to a guest of its own |
| `rtl/` | Its logic; the top module is named after the chip |
| `src/lib.rs` | Or its logic in Rust, in place of `rtl/`: a device on the AXI bridge, its type named after the chip in `CamelCase` |
| `tests/` | Its tests, in Rust, on a simulated root complex |
| `driver/` | Its Linux driver, if no standard class has one: a kernel module, its `Kbuild` and a `Makefile` that includes the kit's `tools/kmod.mk`, which generates the registers' C header |

Its register block and Rust constants are generated, and its RTL
Verilated, as it builds; `[chip]` and the ports its RTL declares are
checked against each other. A chip in Rust is not Verilated: its device,
`pcie_sim::bridge::Device`, takes the bridge's AXI accesses and makes
its bursts, and uses the same generated `regs` and `IDENTITY`. Nothing
else is written by hand: `ohm` keeps the chip's Rust crate in `.ohm/`.

`ohm dev` boots a guest with the chip in root port rp0 and gives its
shell. Each time a source of the chip changes, it rebuilds the chip in
the background and, if it builds, plugs it in place of the last, as if
the card were swapped: the guest removes the old device and its driver
binds to the new, in a few seconds and with the guest still up. A chip's
`driver/` is watched too: each build of its module is loaded in the
guest in place of the last, in about a second. A build
that fails leaves the last one in. The terminal is the guest's console,
but for Ctrl-A and a key, as in QEMU: `r` rebuilds and plugs in now, `t`
runs the chip's tests, `q` quits.

```sh
cargo install --path cli       # ohm; or `cargo ohm` in this checkout
ohm new ../mynic               # a chip, from a template: blank, rust or an example
ohm new ../mynic --template rust
ohm test mynic                 # its tests, and those every chip passes
ohm dev mynic                  # a guest with it; each save plugs in a new build
ohm build mynic                # Verilator -Wall, clippy, then its server
ohm build mynic --target synth # generic gates; also docs, and dist
ohm preview nvme0              # boot a guest and run its [chip]'s check
```

## Packages

A chip, and each block of [`ip/`](ip), is an ohm package: a directory with
an `ohm.toml`. Its SystemVerilog is in `rtl/`, its testbenches in `tb/`,
and Verilator's configuration files, `*.vlt`, beside `ohm.toml`. No
package lists its files: ohm compiles each SystemVerilog `package` before
the files that use it.

```toml
[package]
name = "virtio_pci"
version = "0.1.0"

[dependencies]
axi = { path = "../axi" }
spram = { git = "https://github.com/omega-vmm/ohm-ip", version = "0.1" }
```

A git dependency is the newest tag of a version it matches (`v0.1.3` or
`0.1.3`), or a commit it names with `rev`. `ohm` fetches it into
`~/.cache/ohm` and records its commit in `ohm.lock`, beside the chip's
`ohm.toml`, which keeps it until the lock is removed or no longer matches.
A design has one package of a name.

A dependency may be another tool's package, which ohm converts as it
opens it and whose files are as it lists them:

- A Bender package, `Bender.yml`: the files of the targets ohm builds
  for, `ohm`, `rtl`, `simulation` and `verilator`, and of `test` for its
  testbenches; its git and path dependencies; its version, its tag's.
- A FuseSoC core, `*.core`: the files of its `default` target, with
  `tool_verilator` set. The cores it depends on it names but does not
  locate, so each must be a dependency of the chip's too.

```toml
common_cells = { git = "https://github.com/pulp-platform/common_cells", version = "1.37" }
```

## Build

```sh
sudo apt install $(cat apt-requirements.txt)    # and rustup, uv
make all
```

omega-vmm comes in at the commit `Cargo.lock` has of its crates, checked
out in `build/omega-vmm`. To work on both, name a checkout of your own,
`OMEGA_VMM=../omega-vmm`, and patch its crates in with
`[patch."https://github.com/omega-vmm/omega-vmm"]`.

## Tests

```sh
make test                  # RTL, both shells and conformance; no VM
cargo ohm preview nvme0    # boot Linux, test a chip through its driver
make e2e                   # SR-IOV, hot-plug, AER and P2P of chips behind switches
make check                 # all of it
```

## Layout

| | |
| --- | --- |
| [`examples/`](examples) | The chips: manifest, registers, SystemVerilog, tests |
| [`ip/`](ip) | Packages chips share: AXI blocks and the core's ports, the RTL shell, virtio transport, RAM |
| [`package/`](package) | ohm's packages: manifests, dependencies, the order sources compile in |
| [`sim/`](sim) | The hard IP, Rust shell and root complex a chip is tested in; Verilator bindings; a chip's build |
| [`servers/`](servers) | a chip, served on a PCIe link or over vfio-user |
| [`e2e/`](e2e) | the guest's checks of those chips, and of chips behind switches; their runner |
| [`cli/`](cli) | `ohm`: new, dev, test, build, preview |
| [`tools/`](tools) | the scripts the Makefile runs |

## License

[MIT](LICENSE).
