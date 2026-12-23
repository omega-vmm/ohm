#!/bin/sh
# Grades what the agent left by the image's own gemm0. `ohm grade` exits 1 for
# a candidate that scores 0; with no score, this fails and Harbor has an error
# in place of a reward.
score=/logs/verifier/reward.json
ohm -C /opt/ohm/examples/gemm0 grade --from /work/gemm0 --seed 7368787 --json $score
test -s $score
