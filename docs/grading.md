# Grading chips that models change

`ohm grade` scores a candidate, a changed copy of a chip, by one number and
the metrics behind it. The same candidate has the same score each time and on
each machine, so it serves as the reward of reinforcement learning, the
verifier of an eval, or the fitness of a search.

```sh
ohm grade                                        # the chip as it is
ohm grade --from ../candidate --json score.json  # a changed copy of it
```

[`examples/gemm0`](../examples/gemm0) is a chip to try it on: a matrix multiply
engine whose RTL, instructions, compiler and driver are all the candidate's to
change.

## What is scored

The chip's `ohm.toml` says, and never the candidate's:

```toml
[grade]
edit = ["rtl/", "sw/", "driver/"]  # taken from the candidate, and nothing else

[grade.metric.relative_time]       # reported by a test
baseline = 1

[grade.metric.area_um2]            # of the library's cells, and RAMs
baseline = 7698.7
limit = 20000                      # past this it fails, whatever its weight
```

A candidate goes through these gates in order, and scores 0 if it fails one:

| | |
| --- | --- |
| `files` | Its files are plain ones, with plain names |
| `synth` | Yosys makes a netlist of it, with no latch, loop or black box |
| `timing` | If a metric is of it: OpenSTA times the same RTL, mapped to ASAP7's cells |
| `sim` | The chip's tests pass, on that netlist |
| `metrics` | Each metric is within its limit |
| `lab` | With `--lab`, the chip's checks pass in a guest, with the candidate's driver on its netlist |

The reward of one that passes is the product of each metric's gain over its
baseline to the power of its `weight`, 1 unless set. The baseline scores 1.
gemm0's is the gain in run time by that in area. `goal = "higher"` is for a
metric of which more is better.

`period_ps` and `area_um2` need OpenSTA, `sta` on the `PATH` or built by
[`tools/install-opensta`](../tools/install-opensta). Each is the median of
`timing-runs` maps of the chip, 9 unless set, with Yosys's work in another order
each time: one map of gemm0, unchanged, gives periods 12% apart.

With no OpenSTA, synthesis alone measures `area`, in NAND2 equivalents,
`cells`, `flops`, `ram_bits` and `depth`. A test reports anything else, and
draws its data from the grader's `--seed`:

```rust
let data = pattern(ohm_test::seed(), LEN);
ohm_test::metric("time_ns", cycles * ohm_test::period_ps() / 1000);
```

A score is of its seed, which may draw more than data: gemm0's draws the shapes
to multiply. Compare candidates by one seed, and keep it from them.

`--json` writes an object of numbers: `reward`, `gates_passed`, `gate_*`, each
metric, and each `*_gain`. The exit status is 0 for a candidate that passed and
1 for one that scored 0. When the grader itself fails, as with a tool missing,
it is 2 and there is **no JSON**: retry it, and do not teach a model that it
was a 0.

## Why the tests run on the netlist

Simulating the RTL and measuring its area separately scores two designs. RTL
can be one thing to a simulator and another to synthesis: logic inside
`` `ifndef SYNTHESIS `` passes every test and costs no area. A netlist is what
both are of. It also has only gates, so a candidate's `$system` or DPI call
never runs on the grader.

A candidate's compiler does have to run. A test does that by
`ohm_test::sandboxed`, which has Landlock keep it from every file but the
candidate's own to read, and from the seed: with that, a program could have the
answers in it. With no Landlock in the kernel, there is no score.

[`crates/ohm/tests/grade.rs`](../crates/ohm/tests/grade.rs) has cheats like
these, and checks that each scores 0. Add one there when you find another.

## Writing a test to be optimized against

- Count cycles in the test. A counter in the chip says what the candidate likes.
- Put the inputs in memory last, just before the start, or a chip may begin
  before it is timed.
- Check the whole of the output, against the test's own arithmetic, with data
  from `seed()`.
- Test what a chip does when things go wrong: transfers that fail, stalls,
  resets. Logic no test needs is area to be saved. To find it, break lines of
  the RTL one at a time and see which the tests let pass.
- Have a host with limits, in time and not in cycles. `wide::run` has a `Link`
  of a rate, a latency and a buffer for what was read and not taken, and `period_ps()` is what `ohm grade` measured. With
  a host that answers at once and without end, agents took all the memory out of
  gemm0 and read its matrices again and again, for nothing.
- Say all that a chip is for, and draw from that. With two shapes to multiply,
  agents made an engine for those two; with eight small ones, six agents of six
  made an engine that could do no large one, 315 times the original by its
  score. Draw from the seed, run the candidate's compiler for what was drawn,
  and always have the least and the most.
- Average over inputs by the geometric mean of the gain in each. By the sum of
  times, only the largest counts, and by the mean of ratios only the slowest.
- Run once with `jitter`, which has reads come in another order, and on a slow
  link, which has writes wait.
- Fix the interface, and leave what is behind it free. gemm0's tests know its
  registers and memory layout, and not its instructions, so hardware and
  compiler can change together.
- Score time and not cycles. Fewer cycles come from logic no fast clock could
  run, and on such a link from a slow clock alone.
- Score what a gain could be bought with, or give it a `limit`.
- Take baselines from a design worth beating. A poor one makes any change a
  large gain.

## As a Harbor environment

[`harbor/tasks/gemm0`](../harbor/tasks/gemm0) is a [Harbor](https://docs.harborframework.com)
task. The agent has the chip and ohm in a container and can grade itself as it
goes, and reaches its model and nothing else. The verifier is another container,
with no network, which gets only the agent's files. It has a seed of its own to
each grade, or `OHM_SEED` of the environment `harbor` is run in.

There `ohm grade` measures, and [Reward
Kit](https://docs.harborframework.com/rewardkit/quick-start) makes the rewards:
each directory of `tests/` is one, `reward` and each metric's gain. To score
something else of a candidate, as by a judge, add a directory, and a
`reward.toml` if it is to count in `reward`.

```sh
make harbor-image    # once, and when ohm changes
make harbor          # its solution scores about 8, and doing nothing 1
harbor run -p harbor/tasks/gemm0 -a claude-code -m anthropic/claude-opus-5-6 -k 4
```

Harbor finds the host of an agent's model by its API key. With another login, as
a token of Claude Code's, name it: `--allow-agent-host api.anthropic.com`.

For a task of your own chip, copy that directory and change the paths. The
image has the chips of `examples/`.

## As a swarm

[`harbor/swarm.py`](../harbor/swarm.py) runs generations of agents. Each begins
from a design of an earlier one's, chosen from the Pareto front of speed
and area, and with a line of the task's `directions.txt`: agents told the same
make the same design.

```sh
harbor/swarm.py -o runs/a --generations 4 --parents 3 --samples 4 -- \
    -a claude-code -m anthropic/claude-opus-5-6 -n 6
```

[`harbor/evolve.py`](../harbor/evolve.py) is the same grade as the `evaluate`
function of [OpenEvolve](https://github.com/algorithmicsuperintelligence/openevolve),
for a search that mutates one file with no agent.

## As a reward for training

Train on Harbor's rollouts, or call `ohm grade` from a reward function, with a
`--work` directory to each worker so that they run at once and reuse what they
built. What others have found, in training models on RTL:

- **Keep the metrics, not only the reward.** The JSON has each gain, to
  normalize or weigh as your trainer does. [Training on one scalar of power,
  performance and area](https://arxiv.org/pdf/2610.26904) brought models to
  write the same few circuits; that work rewards what a candidate adds to a
  Pareto front.
- **Gate first, then score.** [ChipSeek](https://arxiv.org/pdf/2507.04736) and
  [Alpha-RTL](https://arxiv.org/pdf/2606.05253) both give nothing for area or
  speed until a design works. If a model seldom passes, `gates_passed` is a
  denser signal to begin with.
- **The reward has no upper bound.** Take its logarithm, or clip it, if one
  lucky sample should not outweigh a batch.
- **Average ratios by their harmonic mean** over chips, as
  [SWE-fficiency](https://arxiv.org/pdf/2511.06090) does.

## What it does not say

- **The speed of silicon.** The period is before layout, in a predictive 7 nm
  library that no foundry makes, and every RAM has one delay whatever its size. A RAM is
  charged for 1280 bits at the least, or as flip-flops if that is less.
  Compare designs by it, and sign nothing off. There is no power.
- **The host's own numbers.** The 32 KiB of `Link::GEN4_X16`'s buffer are an
  assumption, about twice what the link carries in a round trip, and not a
  datasheet's.
- **Small differences.** Yosys gives [different results to RTL that differs
  only in style](https://arxiv.org/pdf/2601.01765). Take 5% as noise.
- **Proof.** Tests can miss a bug, and a model trained on them will look for
  what they miss. Read the winners.
- **That a lab is a score.** A candidate's driver is in the guest's kernel, and
  could make a check there say anything. So `lab` is a gate and no metric comes
  from it. It also needs `/dev/kvm`, which the Harbor task does not use, so
  there the driver is not run.
