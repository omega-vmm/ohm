"""What ohm measured, as criteria. The score is ohm's, by the chip's [grade]:
its formula and its gates are there, and not here."""

import json
from pathlib import Path

from rewardkit import criterion

SCORE = Path("/logs/verifier/ohm.json")


@criterion(shared=True, description="{key}, by ohm grade")
def ohm(workspace: Path, key: str) -> float:
    """`key` of the score: 0 of a candidate that failed a gate, however small
    or fast it is. Raises if there is no score, so that there is no reward."""
    score = json.loads(SCORE.read_text())
    return score[key] if score["reward"] > 0 else 0.0
