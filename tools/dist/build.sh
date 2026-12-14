#!/bin/bash
set -euo pipefail

chip=${1:?usage: $0 <chip>}
top=$(cd "$(dirname "$0")/../.." && pwd)
version=${VERSION:-$(git -C "$top" describe --tags --always --dirty)}

docker build -q -t omega-dist -f "$top/tools/dist/Dockerfile" "$top" >/dev/null
mkdir -p "$top/build/dist/venv"
docker run --rm --user "$(id -u):$(id -g)" -v "$top:/src" -w /src \
    -v "$top/build/dist/venv:/src/.venv" \
    -e HOME=/tmp \
    -e CARGO_HOME=/src/build/dist/cargo \
    -e CARGO_TARGET_DIR=/src/build/dist/target \
    -e UV_CACHE_DIR=/src/build/dist/uv-cache \
    -e UV_PYTHON_DOWNLOADS=never \
    -e OMEGA_VERSION="$version" \
    omega-dist sh -c 'uv sync --locked --quiet && cargo build --release --locked -p "$1" \
        && strip -o "build/dist/vfio-user-$1-x86_64-linux" "build/dist/target/release/vfio-user-$1"' \
    sh "$chip"
echo "build/dist/vfio-user-$chip-x86_64-linux ($version)"
