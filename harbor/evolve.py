"""gemm0's grade as an evolutionary search calls it: `evaluate`, of a program's
path, gives its metrics, as OpenEvolve has it.

    openevolve-run examples/gemm0/rtl/gemm0.sv harbor/evolve.py --config ...

The program is one file of the chip, EVOLVE_FILE, rtl/gemm0.sv unless set, and
the rest of the chip is as it is. Grades run at once, each process in a
directory of its own, which the next builds on. Needs `ohm` in PATH, or OHM."""

import json
import os
import shutil
import subprocess
import tempfile
from pathlib import Path

CHIP = Path(__file__).resolve().parent.parent / "examples/gemm0"
FILE = os.environ.get("EVOLVE_FILE", "rtl/gemm0.sv")
WORK = Path(os.environ.get("EVOLVE_WORK", Path(tempfile.gettempdir()) / f"gemm0-evolve-{os.getuid()}"))


def evaluate(program_path):
    """The candidate's metrics, `combined_score` its reward, and what ohm said
    of it, for the model to read. Raises if it could not be graded."""
    work = WORK / str(os.getpid())
    candidate, score = work / "candidate", work / "score.json"
    shutil.rmtree(candidate, ignore_errors=True)
    shutil.copytree(CHIP, candidate, ignore=shutil.ignore_patterns("target", "gen"))
    shutil.copyfile(program_path, candidate / FILE)
    command = [os.environ.get("OHM", "ohm"), "-C", CHIP, "grade", "--from", candidate, "--work", work / "grade", "--json", score]
    ran = subprocess.run(command, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True, errors="replace")
    if not score.exists():
        raise RuntimeError(f"no grade: {ran.stdout[-4000:]}")
    metrics = json.loads(score.read_text())
    metrics["combined_score"] = metrics["reward"]
    try:
        from openevolve.evaluation_result import EvaluationResult
    except ImportError:
        return metrics
    return EvaluationResult(metrics=metrics, artifacts={"log": ran.stdout[-4000:]})
