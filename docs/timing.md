# Timing

`ohm timing` maps a chip to ASAP7, a predictive 7 nm library, and has
[OpenSTA](https://github.com/parallaxsw/OpenSTA) find its longest paths. It
finds logic too deep for the clock; it signs nothing off. It needs OpenSTA's
`sta` on the `PATH`, which [`tools/install-opensta`](../tools/install-opensta)
builds.

`[chip.timing]` has the clock, and the instances to time each by itself,
which is faster:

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

The RTL is the likeliest route between the two registers, as gates do not say
which they were.

The same RTL comes out some 10% apart as Yosys happens to order its work, so a
block is `close` if it is in time by less than that, and `within noise` of its
last run if that is all it moved.

A block is timed again only when it, or a tool, has changed. `--json` has
every path that is late, for a script or an agent.
