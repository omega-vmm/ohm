#!/usr/bin/env python3
"""A swarm of agents that optimize a chip, a generation at a time.

    harbor/swarm.py -o runs/a --generations 4 --parents 3 --samples 4 -- \\
        -a claude-code -m anthropic/claude-opus-5-6 -n 6

Each generation is a Harbor job, and what follows -- is `harbor run`'s: the
agent, its model, how many run at once. Each of its tasks is the task of
--task, but begins from a parent: a candidate of a generation before, whose
score and rivals the instruction gives. --samples agents take each, and each is
given a line of the task's directions.txt to begin by, if it has one: agents of
one model, told the same, make the same design.

Parents are of the Pareto front of --objectives, speed and area, and not the best few by
reward: those are soon all one design, and what is small and slow may be what
the next best is made from. The one of the most reward is always a parent, and
the others are those least chosen so far.

Every candidate that passed is in OUT/archive.jsonl with all its metrics, and
its files in OUT/archive/ID. All are graded by the one seed in OUT/seed, for
their scores to compare. Run again with the same OUT, it goes on from there."""

import argparse
import json
import math
import os
import secrets
import shutil
import subprocess
import sys
import tomllib
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent


def arguments():
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument("-o", "--out", type=Path, required=True)
    p.add_argument("--task", type=Path, default=ROOT / "harbor/tasks/gemm0")
    p.add_argument("--chip", type=Path, default=ROOT / "examples/gemm0", help="the chip the task grades by")
    p.add_argument("--generations", type=int, default=3)
    p.add_argument("--parents", type=int, default=3, help="tasks a generation, each from a parent of its own")
    p.add_argument("--samples", type=int, default=4, help="agents on each task")
    p.add_argument("--objectives", default="relative_time_gain,area_um2_gain",
                   help="what is traded, more being better: keys of the score, or products of them")
    p.add_argument("harbor", nargs="*", help="arguments of `harbor run`")
    return p.parse_args()


def value(score, objective):
    return math.prod(score[key] for key in objective.split("*"))


class Archive:
    """Every candidate that passed."""

    def __init__(self, out, objectives):
        self.dir = out / "archive"
        self.log = out / "archive.jsonl"
        self.objectives = objectives
        self.dir.mkdir(parents=True, exist_ok=True)
        self.all = [json.loads(l) for l in self.log.read_text().splitlines()] if self.log.exists() else []

    def add(self, entry, source, edit):
        entry["id"] = f"c{len(self.all):04}"
        to = self.dir / entry["id"]
        # One whose adding was cut short.
        shutil.rmtree(to, ignore_errors=True)
        for path in edit:
            if (source / path).is_dir():
                shutil.copytree(source / path, to / path, symlinks=True)
            elif (source / path).exists():
                (to / path).parent.mkdir(parents=True, exist_ok=True)
                shutil.copy2(source / path, to / path)
        self.all.append(entry)
        with self.log.open("a") as log:
            log.write(json.dumps(entry) + "\n")

    def front(self):
        """Those no other is as good as in every objective and better in one,
        by reward. Of those that score the same, the first."""
        point = lambda e: tuple(value(e["score"], o) for o in self.objectives)
        points = {}
        for entry in self.all:
            points.setdefault(point(entry), entry)
        beaten = lambda p: any(q != p and all(a >= b for a, b in zip(q, p)) for q in points)
        front = [e for p, e in points.items() if not beaten(p)]
        return sorted(front, key=lambda e: -e["score"]["reward"])

    def parents(self, count):
        front = self.front()
        chosen = lambda e: sum(c["parent"] == e["id"] for c in self.all)
        return front[:1] + sorted(front[1:], key=chosen)[: count - 1]


def make_task(args, archive, parent, direction, to):
    """The task, from `parent`, or as it is if that is None."""
    shutil.copytree(args.task, to, ignore=shutil.ignore_patterns("directions.txt"))
    if direction:
        with (to / "instruction.md").open("a") as f:
            f.write(f"\n## Your direction\n\nOthers work on this at the same time, each from another side. {direction}\n"
                    "Go on from there to whatever else raises the score.\n")
    if parent is None:
        return
    config = tomllib.loads((args.task / "task.toml").read_text())
    work = config["artifacts"][0]["source"]
    edit = edited(args.chip)
    shutil.copytree(archive.dir / parent["id"], to / "environment/parent", symlinks=True)
    with (to / "environment/Dockerfile").open("a") as f:
        f.write(f"\nRUN cd {work} && rm -rf {' '.join(edit)}\nCOPY parent/ {work}/\n")
    keys = ["reward", *archive.objectives]
    row = lambda cells: "| " + " | ".join(cells) + " |\n"
    with (to / "instruction.md").open("a") as f:
        f.write("\n## Where you begin\n\nOthers have worked on this before you, and the chip you have is one of\n"
                f"theirs, {parent['id']}. Its score is to be beaten, or another traded for it. These are\n"
                "the best so far, none better than another in everything:\n\n")
        f.write(row(["", *keys]) + row(["---"] * (len(keys) + 1)))
        for e in archive.front()[:10]:
            f.write(row([e["id"], *(f"{value(e['score'], k):.3f}" for k in keys)]))


def seed(out):
    """The grader's, which no agent is told: it would know what it is graded on."""
    path = out / "seed"
    if not path.exists():
        path.write_text(f"{secrets.randbits(48)}\n")
    return path.read_text().strip()


def edited(chip):
    return tomllib.loads((chip / "ohm.toml").read_text())["grade"]["edit"]


def generation(args, archive, n):
    out = args.out / f"gen{n:03}"
    # A generation cut short is run again.
    shutil.rmtree(out, ignore_errors=True)
    parents = archive.parents(args.parents) or [None]
    # As many agents, if there are fewer parents.
    samples = -(-args.parents * args.samples // len(parents))
    of = {}
    told = args.task / "directions.txt"
    directions = told.read_text().splitlines() if told.exists() else [None]
    for i, parent in enumerate(p for p in parents for _ in range(samples)):
        name = f"{parent['id'] if parent else 'first'}-{i % samples}"
        # On from where the last generation ended, so that all are had.
        direction = directions[((n - 1) * samples * len(parents) + i) % len(directions)]
        make_task(args, archive, parent, direction, out / "tasks" / name)
        of[name] = (parent and parent["id"], direction)
    command = ["harbor", "run", "-p", out / "tasks", "-o", out, "--job-name", "job", "-y", "-q"]
    with (out / "harbor.log").open("w") as log:
        subprocess.run([*map(str, command), *args.harbor], check=True, stdout=log, stderr=log,
                       env={**os.environ, "OHM_SEED": seed(args.out)})

    work = tomllib.loads((args.task / "task.toml").read_text())["artifacts"][0]["source"].lstrip("/")
    passed = failed = errors = 0
    for result in sorted((out / "job").glob("*/result.json")):
        trial = json.loads(result.read_text())
        score = (trial.get("verifier_result") or {}).get("rewards")
        if not score:
            # Not a score of 0: the grader or the agent did not run.
            errors += 1
        elif score["reward"] <= 0:
            failed += 1
        else:
            passed += 1
            # What the rewards were made of.
            score = json.loads((result.parent / "verifier/ohm.json").read_text()) | score
            parent, direction = of[Path(trial["config"]["task"]["path"]).name]
            entry = {"generation": n, "parent": parent, "direction": direction, "trial": trial["trial_name"], "score": score}
            archive.add(entry, result.parent / "artifacts" / work, edited(args.chip))
    print(f"generation {n}: {passed} passed, {failed} scored 0, {errors} errors")
    for e in archive.front():
        metrics = "  ".join(f"{o} {value(e['score'], o):.3f}" for o in archive.objectives)
        print(f"  {e['id']}  reward {e['score']['reward']:.3f}  {metrics}  from {e['parent'] or 'the chip'}")
    (out / "done").touch()
    if passed + failed == 0:
        sys.exit(f"no trial was graded: see {out / 'harbor.log'}, and `harbor view {out}`")


def main():
    args = arguments()
    args.out = args.out.resolve()
    args.out.mkdir(parents=True, exist_ok=True)
    archive = Archive(args.out, args.objectives.split(","))
    first = 1 + max((int(d.parent.name[3:]) for d in args.out.glob("gen*/done")), default=0)
    for n in range(first, first + args.generations):
        generation(args, archive, n)


if __name__ == "__main__":
    main()
