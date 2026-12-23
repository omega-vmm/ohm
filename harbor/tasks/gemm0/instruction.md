`/work/gemm0` is a chip: an engine on PCI Express that multiplies int8
matrices, with its compiler and its Linux driver. Make the whole of it better:
less time to run its programs, on less area.

Your score is

    (1079150 / time_ns) x (7698.7 / area_um2)

so the chip as it is scores 1, and higher is better. `time_ns` is how long all
the programs of `sw/` take, one for each shape: the cycles the tests count, by
the shortest clock period OpenSTA finds for the RTL in ASAP7's cells, before
layout. `area_um2` is the area of those cells and its RAMs. The score is 0 if
any test fails on the netlist Yosys makes of the RTL. Period and area move by a
few percent with changes that mean nothing, so do not chase those.

- You may change `rtl/`, `sw/` and `driver/`, and only those are graded. The
  registers in `regs.rdl`, the layout of memory at the top of
  `sw/compile.py`, and the tests stay as they are.
- The commands the engine runs are yours to change: `rtl/gemm0.sv` runs them
  and `sw/compile.py` makes them. The `sw/*.hex` it writes are what is run, so
  run it after you change it.
- Every shape in `sw/compile.py` is needed, and counts.
- The host is on PCI Express 4.0 x16: 31.5 GB/s each way and 500 ns to a read's
  data, whatever your clock is. `ohm grade` times the chip first, and its tests
  have that link by your own period. `Link` in `/opt/ohm/crates/ohm-test/src/wide.rs`
  is all of it. `ohm test --sim` alone has a period of 1000 ps.
- Reads of different AXI IDs may come back in another order than you made them,
  and the host can make writes wait. A test does both.
- A RAM has the area of a macro of 32 words and 1280 bits at the least, or of
  flip-flops if that is less.
- The grader has matrices you have not seen, in the same shapes. It also has
  transfers fail, a host that is slow to answer, memory anywhere in 64 bits
  and resets, as `tests/gemm.rs` does.

In `/work/gemm0`:

    ohm check           # lint
    ohm test --sim      # the tests, on the RTL
    ohm timing --whole  # its slowest paths, and the RTL that makes them
    ohm grade           # the score, as the grader has it, in about 30 s

`ohm.toml` has what is graded, and `/opt/ohm` is ohm itself, with its library
of IP in `ip/` and other chips in `examples/`.
