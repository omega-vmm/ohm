# Contributing

```sh
make test    # every unit, simulator and conformance test, and every example's; no VM
make lint    # rustfmt, Clippy, and `ohm check` on every example
make e2e     # SR-IOV, hot-plug, AER and P2P of chips behind switches
make grade   # a score for every example with a `[grade]`, and `make test-grade` tests the grader
make check   # all of the above, plus synthesis and a guest for every example
```

`cargo ohm` runs the `ohm` of this checkout. omega-vmm is built at the
commit that `Cargo.lock` pins. To work on both at once, set
`OMEGA_VMM=../omega-vmm` and patch its crates in with
`[patch."https://github.com/omega-vmm/omega-vmm"]`. Guests need the packages
in [`apt-requirements.txt`](apt-requirements.txt) to build drivers and
images; on macOS, Docker has them.

## Layout

| | |
| --- | --- |
| [`crates/ohm`](crates/ohm) | The `ohm` command, and the templates `ohm new` uses |
| [`crates/ohm-package`](crates/ohm-package) | Packages of RTL: manifests, dependencies, compile order |
| [`crates/ohm-cache`](crates/ohm-cache) | `~/.cache/ohm`: tools, git checkouts and kits, each filled whole or not at all |
| [`crates/ohm-toolchain`](crates/ohm-toolchain) | The pinned tools of [`toolchain.toml`](toolchain.toml), in ohm's cache |
| [`crates/ohm-build`](crates/ohm-build) | A chip's directory to a model: registers, port wiring, its Rust crate |
| [`crates/ohm-verilator`](crates/ohm-verilator) | SystemVerilog to a model that Rust clocks |
| [`crates/ohm-sim`](crates/ohm-sim) | A simulated chip: its hard IP and AXI shell |
| [`crates/ohm-test`](crates/ohm-test) | The simulated root complex, and the conformance tests every chip passes |
| [`crates/ohm-server`](crates/ohm-server) | Serves a chip to omega-vmm on its PCI Express links |
| [`crates/ohm-e2e`](crates/ohm-e2e), [`ohm-guest`](crates/ohm-guest) | Guests with chips behind switches, and the guest's side of each check |
| [`device-plugin`](device-plugin) | The Kubernetes device plugin a lab offers a chip's devices by, in Go |
| [`ip`](ip) | The standard IP |
| [`examples`](examples) | The example chips |
| [`harbor`](harbor) | `ohm grade` as a Harbor task, and a swarm and a search that use it |
| [`docs`](docs) | The guides to chips, the lab, timing and grading |

## Pull requests

1. Open an issue before starting a new chip, IP block or feature.
2. Keep each pull request to one change.
3. Run `make test`. For each example you touch, also run
   `cargo ohm -C examples/<chip> check` and `cargo ohm -C examples/<chip> ci`.
   Run `make e2e` if you touch chips behind switches. `make check` runs
   all of it.
4. Answer review by amending and force-pushing, so that every commit
   passes.

To add an example, run `cargo ohm new examples/<chip>`, then give it a
Device ID in its `ohm.toml`, and in the ID table of any driver that binds
it.

A change to an example with a `[grade]`, or to synthesis, moves its baselines:
`make test-grade` fails until they are what `ohm grade` prints for it as it is, and
`harbor/tasks/` gives them too.

It needs OpenSTA: `tools/install-opensta` builds it.

## Releases

1. Set the version in `crates/ohm/Cargo.toml`, and give it a section in
   [`CHANGELOG.md`](CHANGELOG.md).
2. Once CI passes on `main`, tag that commit `v` and the version, and push the
   tag.

CI runs again on the tag, `make test-release` included, and publishes the
release if all of it passes.

## Commits

```
ohm up: reload the driver when its module changes

Editing a comment rebuilt the same module and reloaded it for nothing.

Fixes #12
```

The subject is `<component>: <what changes>`, in lower case and under 72
characters. The component is a directory or a command. The body says why,
wrapped at 72 characters.
