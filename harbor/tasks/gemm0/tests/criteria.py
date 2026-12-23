"""What ohm measured, as criteria. Its gates and its measures are the chip's
[grade]; the reward is the logarithm of its score."""

import json
import math
from pathlib import Path

from rewardkit import criterion

SCORE = Path("/logs/verifier/ohm.json")
# ohm's score of the task's solution, on the grader's shapes.
SOLUTION = 263.6


def grade() -> dict:
    """Raises if there is none, so that there is no reward."""
    return json.loads(SCORE.read_text())


@criterion(shared=True, description="{key}, by ohm grade")
def ohm(workspace: Path, key: str) -> float:
    """`key` of the score: 0 of a candidate that failed a gate, however small
    or fast it is."""
    score = grade()
    return score[key] if score["reward"] > 0 else 0.0


@criterion(shared=True, description="the gain, in logarithms: the solution's is 1")
def log_gain(workspace: Path) -> float:
    """0 of a candidate that failed, or is no better than the chip was."""
    return max(0.0, math.log(max(1.0, grade()["reward"])) / math.log(SOLUTION))


@criterion(shared=True, description="passed every gate")
def passed(workspace: Path) -> bool:
    return grade()["reward"] > 0
