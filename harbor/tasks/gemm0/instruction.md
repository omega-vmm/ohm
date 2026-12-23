`/work/gemm0` is a chip: an engine on PCI Express that multiplies int8
matrices, with its compiler and its Linux driver. Make the whole of it better:
less time to run its programs, on less area.

Your score is

    (1 / relative_time) x (7698.7 / area_um2)

so the chip as it is scores 1, and higher is better. `relative_time` is the
time of a shape's program over what the chip as it is takes for it, in the
geometric mean over the shapes: the cycles the tests count, by the shortest
clock period OpenSTA finds for the RTL in ASAP7's cells, before layout.
`area_um2` is the area of those cells and its RAMs. The score is 0 if any test
fails on the netlist Yosys makes of the RTL. Period and area move by a few
percent with changes that mean nothing, so do not chase those.

- The chip is for any M x K by K x N of M from 1 to 128, N a multiple of 16 to
  128 and K a multiple of 64 to 512, of which (N + 1) K is 16384 at most. The
  grader draws shapes from all of those, and you are not told which. They are
  as often of a small M as of a large, and four are always there: 1x16x64,
  16x16x64, 128x128x64 and 128x16x512. One that fails is a score of 0, and
  each counts as much as another. `OHM_SEED=2 ohm grade` draws others than
  `ohm grade` does.
- You may change `rtl/`, `sw/` and `driver/`, and only those are graded. The
  registers in `regs.rdl`, the layout of memory at the top of
  `sw/compile.py`, and the tests stay as they are.
- The commands the engine runs are yours to change: `rtl/gemm0.sv` runs them
  and `sw/compile.py` makes them. The grader runs `python3 sw/compile.py M N K`
  for each shape and has its stdout, a command a line. It can read your files
  and Python's own, and write none, and has 20 s.
- The host is on PCI Express 4.0 x16: 31.5 GB/s each way and 500 ns to a read's
  data, whatever your clock is. The reads you have asked for and not taken are
  32 KiB at most; more wait until there is room. `ohm grade` times the chip
  first, and its tests have that link by your own period. `Link` in
  `/opt/ohm/crates/ohm-test/src/wide.rs` is all of it. `ohm test --sim` alone
  has a period of 1000 ps.
- Reads of different AXI IDs may come back in another order than you made them,
  and the host can make writes wait. A test does both.
- A RAM has the area of a macro of 32 words and 1280 bits at the least, or of
  flip-flops if that is less.
- The grader also has transfers fail, a host that is slow to answer, memory
  anywhere in 64 bits and resets, as `tests/gemm.rs` does.

You have no network. In `/work/gemm0`:

    ohm check           # lint
    ohm test --sim      # the tests, on the RTL
    ohm timing --whole  # its slowest paths, and the RTL that makes them
    ohm grade           # the score, in about 30 s

`ohm.toml` has what is graded, and `/opt/ohm` is ohm itself, with its library
of IP in `ip/` and other chips in `examples/`.
