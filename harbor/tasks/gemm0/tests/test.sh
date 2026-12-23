#!/bin/sh
# Grades what the agent left by the image's own gemm0, and has Reward Kit make
# the rewards of that. `ohm grade` exits 1 for a candidate that scores 0; with
# no score, the criteria fail and Harbor has an error in place of a reward.
#
# The seed draws the shapes and the matrices. It is $OHM_SEED of whoever runs
# Harbor, for scores to compare, and else one of its own to each grade.
seed=${OHM_SEED:-$(od -An -N6 -tu8 /dev/urandom | tr -d ' ')}
echo "seed $seed"
ohm -C /opt/ohm/examples/gemm0 grade --from /work/gemm0 --seed "$seed" --json /logs/verifier/ohm.json
rewardkit /tests --workspace /work/gemm0
