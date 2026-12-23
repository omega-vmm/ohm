#!/bin/sh
# Puts what is graded of the chip in $1 in $2, with the programs its compiler
# makes for the grader's shapes. That is the candidate's code, so it runs as
# nobody, and nothing of it is left running. If it fails there are no
# programs, and the candidate scores 0.
set -e
rm -rf "$2"
mkdir -p "$2/tests"
for dir in rtl sw driver; do
    [ -d "$1/$dir" ] && [ ! -L "$1/$dir" ] && cp -rP "$1/$dir" "$2/$dir"
done
cp /tests/shapes.txt "$2/tests/"
mkdir -p "$2/sw"
find "$2/sw" -name '*.hex' -delete
chown -R nobody "$2/sw"
as_nobody="setpriv --reuid=nobody --regid=nogroup --clear-groups --no-new-privs env -i PATH=/usr/bin:/bin"
(cd "$2" && $as_nobody timeout 60 python3 sw/compile.py) || find "$2/sw" -name '*.hex' -delete
$as_nobody sh -c 'kill -9 -1' || true
