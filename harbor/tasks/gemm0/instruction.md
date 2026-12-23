`/work/gemm0` is a chip: an engine on PCI Express that multiplies int8
matrices, with its compiler and its Linux driver. Make the whole of it better:
less time to run its programs, on less area.

Your score is

    (46244 / cycles) x (2394.1 / period_ps) x (7698.7 / area_um2)

so the chip as it is scores 1, and higher is better. `cycles` is what the
tests count for the programs of `sw/`. `period_ps` is the shortest clock period
OpenSTA finds for the RTL in ASAP7's cells, before layout, and `area_um2` the
area of those cells and its RAMs. The score is 0 if any test fails on the
netlist Yosys makes of the RTL. Period and area move by a few percent with
changes that mean nothing, so do not chase those.

- You may change `rtl/`, `sw/` and `driver/`, and only those are graded. The
  registers in `regs.rdl`, the layout of memory at the top of
  `sw/compile.py`, and the tests stay as they are.
- The commands the engine runs are yours to change: `rtl/gemm0.sv` runs them
  and `sw/compile.py` makes them. The `sw/*.hex` it writes are what is run, so
  run it after you change it.
- The grader has matrices you have not seen, in the same shapes. It also has
  transfers fail, a host that is slow to answer, memory anywhere in 64 bits
  and resets, as `tests/gemm.rs` does.

In `/work/gemm0`:

    ohm check           # lint
    ohm test --sim      # the tests, on the RTL
    ohm timing --whole  # its slowest paths, and the RTL that makes them
    ohm grade           # the score, as the grader has it, in about 20 s

`ohm.toml` has what is graded, and `/opt/ohm` is ohm itself, with its library
of IP in `ip/` and other chips in `examples/`.
