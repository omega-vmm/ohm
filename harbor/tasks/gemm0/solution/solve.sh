#!/bin/sh
# A gemm0 an agent made, whose score is 1: the best of six that is right for
# shapes it was not shown.
set -e
here=$(cd "$(dirname "$0")" && pwd)
cd /work/gemm0
rm -rf rtl sw
cp -r "$here/rtl" "$here/sw" .
python3 sw/compile.py
ohm grade
