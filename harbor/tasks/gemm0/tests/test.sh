#!/bin/sh
# Grades what the agent left by the grader's own gemm0, on shapes the agent
# was not shown, and has Reward Kit make the rewards of that. `ohm grade`
# exits 1 for a candidate that scores 0; with no score, the criteria fail and
# Harbor has an error in place of a reward.
/tests/compile.sh /work/gemm0 /grade/candidate
# None but those made here.
rm -rf /logs/verifier/reward* /logs/verifier/ohm.json
ohm -C /grade/gemm0 grade --from /grade/candidate --seed 7368787 --json /logs/verifier/ohm.json
rewardkit /tests --workspace /work/gemm0
