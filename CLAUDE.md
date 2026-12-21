# CLAUDE.md

ohm builds PCI Express devices for omega-vmm; [README.md](README.md) gives
the layout, [CONTRIBUTING.md](CONTRIBUTING.md) pull requests and commits.
Design notes live in each component's header comment.

- `make test` runs the RTL and simulator tests in seconds, no VM (`cargo
  test` once `make fetch-cad venv` has set up the pinned Verilator and
  PeakRDL). `cargo ohm test <chip>` runs a chip's; `cargo ohm preview
  <chip>` boots a guest and needs `/dev/kvm`. A chip's Rust crate is
  written into its `.ohm/`.
- omega-vmm is checked out in `build/omega-vmm` at the commit `Cargo.lock`
  has of its crates; `OMEGA_VMM` names another checkout.
- A chip's register block, `regs` module and port wiring are generated as
  it builds, from `ohm.toml`, `regs.rdl` and its top module's ports;
  nothing generated is committed.
- A register change spans `regs.rdl`, the chip's RTL, its `tests/`, its
  guest check in `e2e/guest/src/` and any driver in `drivers/` that it
  uses.
