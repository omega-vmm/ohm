#!/bin/sh
# A better gemm0, not the best: it loads the matrices in bursts, and a
# command multiplies a beat of A by all 16 columns of B, the next one read as
# the last is multiplied. Multiplying and adding to a sum are stages of their
# own, for a faster clock.
set -e
here=$(cd "$(dirname "$0")" && pwd)
rm -rf /work/gemm0/rtl /work/gemm0/sw
cp -r /opt/ohm/examples/gemm0/rtl /opt/ohm/examples/gemm0/sw /work/gemm0
cd /work/gemm0
patch -p1 < "$here/gemm0.patch"
ohm grade
