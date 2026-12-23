#!/bin/sh
# Grades what the agent left by the image's own gemm0, and has Reward Kit make
# the rewards of that. `ohm grade` exits 1 for a candidate that scores 0; with
# no score, the criteria fail and Harbor has an error in place of a reward.
ohm -C /opt/ohm/examples/gemm0 grade --from /work/gemm0 --seed 7368787 --json /logs/verifier/ohm.json
rewardkit /tests --workspace /work/gemm0
