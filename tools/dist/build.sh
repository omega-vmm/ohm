#!/bin/bash
set -euo pipefail

chip=${1:?usage: $0 <chip>}
top=$(cd "$(dirname "$0")/../.." && pwd)
version=${VERSION:-$(git -C "$top" describe --tags --always --dirty)}

docker build -q -t omega-dist -f "$top/tools/dist/Dockerfile" "$top" >/dev/null
mkdir -p "$top/build/dist/venv"
# The whole checkout, for the crates of ../omega-vmm the chips use.
docker run --rm --user "$(id -u):$(id -g)" -v "$top/..:/src" -w /src/ohm \
    -v "$top/build/dist/venv:/src/ohm/.venv" \
    -e HOME=/tmp \
    -e CARGO_HOME=/src/ohm/build/dist/cargo \
    -e CARGO_TARGET_DIR=/src/ohm/build/dist/target \
    -e UV_CACHE_DIR=/src/ohm/build/dist/uv-cache \
    -e UV_PYTHON_DOWNLOADS=never \
    -e OMEGA_VERSION="$version" \
    omega-dist sh -c 'uv sync --locked --quiet && cargo build --release --locked -p "$1" \
        && strip -o "build/dist/omega-$1-x86_64-linux" "build/dist/target/release/$1"' \
    sh "$chip"
echo "build/dist/omega-$chip-x86_64-linux ($version)"
