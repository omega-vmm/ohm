# Changelog

ohm follows [Semantic Versioning](https://semver.org). Before 1.0, a minor
release may change `ohm.toml`, a command, or the crates a chip's Rust and tests
use, and says here how to move to it. A patch release changes none of them.

A release has its own standard IP, simulator and tools, so a chip builds the
same until you update ohm.

## Unreleased

- A chip's model may have an Ethernet port, in whole frames.
- ohm runs on macOS on Apple silicon, its lab's guests arm64.
- omega-vmm's crates that a chip's tests use have new names: in `tests/`,
  `pci_host` is now `pci_testing`, `virtio_host` is `virtio_testing`, and
  `pcie_link::ats` is `pci_spec::ats`.
- `virtio_testing`'s network driver, `Net`, drives one queue pair: `rx[0]` is
  now `rx`, and the functions that took a pair are gone.
- A lab's agent is omega-vmm's `guest-agent`. Run `ohm down` before you update
  ohm: a lab that an older ohm started does not answer the new one, which
  can only kill it. Its disks stay. A command of `ohm exec`, `ohm kubectl` or
  `ohm logs` now ends when ohm does.
- `virtio_pci` 0.4.0 waits for Bus Master Enable, where it had failed and asked
  for a reset. It takes a new input, `bus_master`: declare
  `input pcie_pkg::fns_t bus_master` at the chip's top, connect each function's
  bit as `fn_active`'s is, and set `virtio_pci = "0.4"` in `ohm.toml`.
- A chip without RTL can have 64-bit prefetchable BARs at BAR1 and BAR3, where a
  GPU has them: `bar1` and `bar3` in `[chip.pcie]`, in place of `bar2`. A
  test that makes an `ohm_sim::Identity` gives it `bar1_size` and `bar3_size`,
  0 for none, and a `match` on `Bar` has `Bar1` and `Bar3` too.
- `[lab] setup` is a script that installs what a chip's guests need, as a
  vendor's driver, on their disk, once. `[lab] files` lists the downloads it
  installs from.
- `[lab.with.NAME]` is another such script, for the labs that `OHM_LAB_WITH`
  names it for. A line of `files` can end with a name for the file.
- `pcie-cap` in `[chip.pcie]` is where the PCI Express capability is in
  configuration space, for a driver that has its address. A test that makes an
  `ohm_sim::Identity` gives it `pcie_cap`, `config::PCIE_CAP` for the usual one.
- `[lab] devices` puts several of the chip in a lab, each with a server of its
  own that `+device=N` tells which it is, and `[lab] switch` puts them behind a
  PCI Express switch. In such a lab, `nvme0` N's serial number ends in `-N`.
- `ohm toolchain install vm` works with `CARGO_TARGET_DIR` set.

## 0.1.0 - 2026-12-24

The first release.
