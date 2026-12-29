# ohm

ohm is a toolchain for PCI Express devices. Write a chip in SystemVerilog or
Rust, test it in seconds, and boot it under Linux before there is silicon.

```sh
curl -fsSL https://github.com/omega-vmm/ohm/releases/latest/download/ohm-x86_64-linux.tar.gz |
  tar xz -C ~/.cargo/bin

ohm new mychip && cd mychip
ohm test     # on a simulated root complex
ohm up       # in a Linux guest, updated on every save
```

ohm needs Linux on x86-64 or macOS on Apple silicon,
[rustup](https://rustup.rs), git, make and a C++ compiler. `ohm up` also needs
Docker, and on Linux `/dev/kvm`. ohm fetches Verilator, Yosys and PeakRDL
itself. [CHANGELOG.md](CHANGELOG.md) has what each release changes.

A release's binary is for Linux. On macOS, install ohm from its source:

```sh
cargo install --locked --git https://github.com/omega-vmm/ohm ohm
```

## A chip

`ohm new` creates a chip that adds two numbers:

```
mychip/
├── ohm.toml       its IDs, BARs and capabilities
├── regs.rdl       its registers
├── rtl/mychip.sv  its logic
└── tests/sum.rs   its tests
```

`regs.rdl` describes the registers in SystemRDL. ohm generates the register
block, the tests' constants and the driver's C headers from it:

```
reg { field { sw = rw; hw = r; } value[31:0] = 0; } OP_A @ 0x00;
reg { field { sw = rw; hw = r; } value[31:0] = 0; } OP_B @ 0x04;
reg { field { sw = r; hw = w; } value[31:0]; } SUM @ 0x08;
```

The logic connects to them:

```systemverilog
assign hwif_in.SUM.value.next = hwif_out.OP_A.value.value + hwif_out.OP_B.value.value;
```

A test drives the chip over PCI Express, from reset:

```rust
#[test]
fn sums() {
    let mut rc = ohm_test::endpoint::<Top>();
    rc.mem_write(BAR0 + OP_A, 0xf, 40);
    rc.mem_write(BAR0 + OP_B, 0xf, 2);
    assert_eq!(rc.mem_read(BAR0 + SUM, 0xf), 42);
}
```

[Writing a chip](docs/chip.md) covers DMA, interrupts, SR-IOV, drivers and
dependencies.

## From simulation to Linux

`ohm test` runs the chip's tests, and the conformance tests every chip
passes, against a simulated root complex.

`ohm up` boots a Linux guest under
[omega-vmm](https://github.com/omega-vmm/omega-vmm) with the chip in a PCIe
slot. Linux enumerates it and binds a driver: its own, such as `nvme` or
`virtio_net`, or the one in the chip's `driver/`. Each time you save, ohm
rebuilds the chip and swaps it into the running guest. A build that fails
leaves the last one in.

[The lab](docs/lab.md) covers that guest: running commands and checks in it,
and testing a chip's containers and Helm chart on its Kubernetes.

## Area, speed and score

`ohm synth` reports the chip's area and logic depth, and
[`ohm timing`](docs/timing.md) finds the RTL too slow for its clock.

[`ohm grade`](docs/grading.md) scores a changed copy of a chip by the cycles,
clock period and area it measures. It is made for candidates that models
write, by reinforcement learning, a swarm of agents or an evolutionary search.

## Examples

| | |
| --- | --- |
| [`nvme0`](examples/nvme0) | NVMe 1.2 controller with 2 VFs, ATS and a 2 MiB controller memory buffer |
| [`virtio_net0`](examples/virtio_net0) | virtio-net on a host tap, or on macOS a simulated network |
| [`virtio_blk0`](examples/virtio_blk0) | virtio-blk on on-chip RAM |
| [`accel0`](examples/accel0) | SR-IOV accelerator with an out-of-tree driver |
| [`gemm0`](examples/gemm0) | Matrix multiply engine with a compiler and driver, for models to optimize |
| [`dpu0`](https://github.com/omega-vmm/dpu0) | DPU that offloads Open vSwitch's flows, in a repository of its own |

`ohm new mydev --template nvme0` starts from any of them but `dpu0`.

## Commands

| | |
| --- | --- |
| `ohm new` | Create a chip |
| `ohm check` | Lint its RTL and Rust |
| `ohm test` | Run its tests, then its checks in the lab if it has any |
| `ohm up`, `down` | Start the lab and update it as you edit, or power it off |
| `ohm ci` | Run its tests and checks in a fresh lab |
| `ohm synth` | Synthesize it with Yosys, and report its cells, area and logic depth |
| `ohm timing` | Estimate its timing before layout, with OpenSTA |
| `ohm grade` | Score it, or a changed copy of it |
| `ohm dist` | Build a static release binary of the simulated chip |

`ohm help` lists the rest.

## Contributing

[CONTRIBUTING.md](CONTRIBUTING.md) covers working on ohm itself. ohm is
[MIT licensed](LICENSE).
