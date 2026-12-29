# CLAUDE.md

ohm builds PCI Express devices for omega-vmm. [README.md](README.md)
introduces the tool, [docs/](docs) has a guide to each part of using it, and
[CONTRIBUTING.md](CONTRIBUTING.md) covers the layout, pull requests and
commits. Each component's design notes are in its header comment.

- `make test` runs every RTL and simulator test in about a minute, with no
  VM. `cargo ohm -C examples/<chip> test` runs one chip's tests.
  `cargo ohm -C examples/<chip> ci` checks it in a lab, which needs
  Docker, and on Linux `/dev/kvm`.
- `toolchain.toml` pins Verilator, Yosys and uv, and `crates/ohm-build/rdl`
  pins PeakRDL. `ohm toolchain install` puts them in `~/.cache/ohm`.
- omega-vmm is built in `~/.cache/ohm/omega-vmm/` at the commit that
  `Cargo.lock` pins for its crates. `OMEGA_VMM` names another checkout.
- A chip's register block, `regs` module, port wiring, Rust crate
  (`target/crate/`) and driver headers (`driver/gen/`) are generated as it
  builds, from `ohm.toml`, `regs.rdl` and its top module's ports. Nothing
  generated is committed.
- A register change spans `regs.rdl`, the chip's RTL, its `tests/`, its
  guest check in `crates/ohm-guest/src/`, and its `driver/` if it has one.
