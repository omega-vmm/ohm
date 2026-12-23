# ohm

A fast toolchain for PCI Express devices. Write a chip in SystemVerilog or
Rust, test it in seconds, and boot it under Linux's own drivers before there
is silicon.

```sh
cargo install --git https://github.com/omega-vmm/ohm ohm

ohm new mychip && cd mychip
ohm test     # on a simulated root complex
ohm up       # in a Linux guest, with every save swapped in
```

`ohm up` boots a guest under [omega-vmm](https://github.com/omega-vmm/omega-vmm)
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
- **Kubernetes in the guest.** The guest is a k3s node, and a chip's
  software runs in pods of images built on your machine, installed by the
  chip's Helm chart.
- **Registers written once.** `regs.rdl` becomes the register block, the
  tests' constants and the driver's C headers.
- **Nothing else to install.** ohm fetches pinned Verilator, Yosys and
  PeakRDL into `~/.cache/ohm` the first time it needs them.

ohm needs Linux on x86-64, Rust and a C++ compiler. A lab also needs
`/dev/kvm`, and Docker for its registry.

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
`[chip.config.NAME]` gives some of them other values, and `ohm --config NAME`
builds, tests or synthesizes the chip with those: small to simulate, say, and
its full size to make.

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

`ohm timing` maps the chip to ASAP7, a predictive 7 nm library, and has
[OpenSTA](https://github.com/parallaxsw/OpenSTA) find its longest paths. It
finds logic too deep for the clock; it signs nothing off. `[chip.timing]` has
the clock, and the instances to time each by itself, which is faster:

```toml
[chip.timing]
clock-ps = 1000                   # the default
margin-ps = 100                   # kept back for what layout adds
blocks = ["u_core", "u_core.u_table"]
```

It says which blocks are late, and of each the RTL that makes it so:

```
1.00 GHz leaves a path 900 ps

  fail   u_core          1330 ps   -430   287 endpoints, was 1602
  pass   u_core.u_table   620 ps   +280

u_core is 430 ps too slow

  u_come.mem_q -> u_come.rd_q   1330 ps, 19 levels of logic

    fifo.sv:21    T mem_q[DEPTH];                come
    core.sv:223   come.len + 11'(BEAT - 1)       tx_beats
    core.sv:225   out_n_q == tx_beats - 1'b1     tx_last

    229 ps of it is fanout: u_come.mem_q drives 3395 pins.
    11 of the 20 slow paths start at u_come.mem_q; the next is 1230 ps.
```

The same RTL comes out some 10% apart as Yosys happens to order its work, so a
block is `close` if it is in time by less than that, and `within noise` of its
last run if that is all it moved. The RTL is the likeliest route between the two registers, as gates do not say
which they were. A block is timed again only when it, or a tool, has changed.
`--json` has every path that is late, for a script or an agent.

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
so a check can run one. Nothing ohm generates is committed: it goes in `target/`, and the driver's headers in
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

## Your software runs in pods

An accelerator's software ships as container images and a Helm chart, so
ohm tests it that way. The chip's guest is a one-node Kubernetes cluster,
[k3s](https://k3s.io), with the chip's driver bound. ohm builds each image
with Docker on your machine and pushes it to its own registry there, and
the guest pulls it as `ohm.local/NAME`. If the chip has a Helm chart in
`chart/`, ohm installs it as release `NAME`:

```
mychip/
├── Dockerfile      # the image: the chip's userspace, and its device plugin
├── chart/          # its DaemonSets, Deployments and Services, and helm tests
├── guest/mychip-e2e
└── ohm.toml        # [check.e2e] run = "mychip-e2e", after = ["chart"]
```

```sh
#!/bin/sh
# guest/mychip-e2e: the chart's tests, against the release ohm installed.
exec helm test mychip --logs
```

The guest reaches the registry over vsock, so it needs no network and you
need no root. `kubectl` and `helm` are on its `PATH`, and CoreDNS answers
for Services. Its images are kept on a disk in `target/` from run to run,
so a rebuild pulls only the layers that changed.

### The lab

`ohm up` keeps the guest running: a lab, which runs until `ohm down`. A
chip with links has a guest on each, as a DPU has its own OS beside its
host's; `host`, link 0's, has Kubernetes. The lab boots from a disk ohm
bakes once from Ubuntu's cloud image, with k3s, Helm and Open vSwitch in
it, and reaches k3s in about 10 seconds; its disks stay in `target/lab/`
until `ohm lab reset`.

Each part of the chip is a resource that `ohm up` builds and makes live in
the lab, then watches and updates as you edit it: `hw`, the server, swapped
into its slot; `guest`, the files of `guest/`, on the guest's `PATH`;
`device-plugin`, ohm's Kubernetes device plugin; `driver`, loaded in place
of the last build; each image, pushed and its pods started again; and
`chart`, upgraded. A build that fails leaves the last good one live. Keys
1–9 update a resource now; `q` leaves the lab running.

The device plugin, a DaemonSet ohm builds from
[`device-plugin/`](device-plugin), offers each of the node's device nodes
that `[device-plugin]` names as one of its resource, so a pod asks for the
chip as it would for a GPU, and gets its device node. A swap of the chip or
its driver marks the devices unhealthy, deletes the pods that hold one, and
once the node offers them again lets their controllers start them again;
no pod starts on a device that is not there.

Tables in `ohm.toml` tune them. An image names the files it is built from,
and may copy changes to some of them into its running containers instead of
building, which takes about a second:

```toml
[device-plugin]                  # each /dev/mychipN is one mychip.dev/engine
resource = "mychip.dev/engine"
devices = "/dev/mychip[0-9]*"

[image.mychip]                   # ./Dockerfile, pushed as ohm.local/mychip
inputs = ["Dockerfile", "python/", "driver/mychip.h"]
live = { sync = { "python/" = "/opt/mychip/" }, run = "kill -HUP 1" }

[hw]
trigger = "manual"               # only when asked: a slow build
```

A check is a command that passes if it exits 0. `sim`, the chip's Rust
tests, is one; each `[check.NAME]` is another, run in the lab, or on the
host with `host = true`. In the lab it has `ohm-guest`, omega-vmm's
`e2e-guest` and the files of `guest/` on its `PATH`, and each `{NAME}` of
`[chip] params` is the parameter's value. A check's `links` run first on
the guests of other links, and the check once each says `step ready`; then
each is told `done`, and must pass too:

```toml
[check.e2e]
run = "mychip-e2e host"
links = { mgmt = "mychip-e2e mgmt" }
```

`ohm up` runs each check again when something it comes after goes live,
beside what it is doing, so an edit still goes live in a second while they
run. The host's checks reach the lab through `[lab]
forward`, ports of the host's that `ohm up` and `ohm forward` join to a
Service, a pod or a port of the lab's; the lab needs no network for them.

```toml
[check.serve]                    # in the lab, once the chart is live
after = ["chart"]
run = "helm test mychip --logs"

[check.http]                     # on the host, through the forward
host = true
run = "curl --fail http://127.0.0.1:8080/healthz"

[lab]
forward = ["8080=svc/mychip:80"]
```

`ohm test` runs `sim`, then, if the chip has checks, makes each resource
live in its lab and runs them, and leaves the lab running. `ohm ci` does the
same in a fresh lab of its own, powers it off after, and exits 1 if anything
failed. A check that fails keeps the lab's state as it failed in
`target/test/NAME/`: its output, the console, the pods and their logs, the
cluster's warnings and the kernel's.

```sh
ohm up                            # in one terminal
ohm exec mychip-e2e               # a command in the lab, as root; with
                                  # --guest LINK, on another link's guest
ohm kubectl get pods
ohm forward 9000=pod/mychip-0:9000
ohm logs check.serve              # a check's output; a failed resource's
                                  # errors; a pod's logs; or the console
ohm down
```

## Commands

| | |
| --- | --- |
| `ohm new <path>` | Create a chip: `blank`, `rust`, or any example |
| `ohm check` | Lint the RTL with Verilator and the Rust with Clippy |
| `ohm test` | Run the chip's tests, and the conformance tests every chip passes; then its checks in its lab |
| `ohm ci` | Run the chip's tests and checks in a fresh lab; exit 1 if one fails |
| `ohm up`, `down` | Boot the chip's lab, keep each resource live in it as you edit, or power it off |
| `ohm exec`, `kubectl`, `logs` | Run a command or kubectl in the lab, or show its logs |
| `ohm forward` | Join ports of the host's to the lab's Services, pods or ports |
| `ohm lab reset` | Power the lab off and throw its disks away |
| `ohm build` | Build the chip's server, and its driver |
| `ohm synth` | Synthesize with Yosys; fail on latches; report cells, area and logic depth |
| `ohm timing` | Estimate the timing before layout, with Yosys, ASAP7 and OpenSTA, `sta` on the `PATH` |
| `ohm grade` | Score the chip, or a changed copy of it, by its `[grade]` |
| `ohm docs` | Write HTML documentation of the registers |
| `ohm dist` | Build a static release binary of the chip's server, in Docker |
| `ohm add`, `remove`, `tree`, `update` | Manage dependencies |
| `ohm toolchain install`, `list`, `which` | Manage the pinned tools |

Each acts on the chip in the current directory, or in the one `-C <dir>`
names.

## Chips that models optimize

`ohm grade` scores a changed copy of a chip: it synthesizes the copy, runs the
chip's own tests on the netlist, times it with OpenSTA, and gives one reward
from the cycles, clock period and area it measured. It is made for candidates written to beat it, by reinforcement
learning, a swarm of agents or an evolutionary search.

```sh
ohm -C examples/gemm0 grade --from ../candidate --json score.json
```

[`harbor/`](harbor) has a [Harbor](https://docs.harborframework.com) task, and
a swarm that runs it by generations.
[docs/grading.md](docs/grading.md) says how to grade a chip of yours, and what
a score does not tell you.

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
| [`gemm0`](examples/gemm0) | Matrix multiply engine with a compiler and driver, for models to optimize |

`ohm new mydev --template nvme0` starts from any of them.

[dpu0](https://github.com/omega-vmm/dpu0), a DPU whose driver offloads Open
vSwitch's flows, is a chip in a repository of its own.

## License

[MIT](LICENSE). [CONTRIBUTING.md](CONTRIBUTING.md) covers working on ohm
itself.
