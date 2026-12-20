#!/bin/bash
# The chips' image, to load over omega-vmm's guest image: chip-guest, and
# the modules of drivers/, which load after the guest image's own.
set -euo pipefail

out=${1:?usage: $0 <out.cpio>}
top=$(cd "$(dirname "$0")/.." && pwd)
root=$(mktemp -d)
trap 'rm -rf "$root"' EXIT

mkdir -p "$root"/{bin,lib/modules}
musl=x86_64-unknown-linux-musl
cargo build --release --quiet -p chip-guest --target $musl --manifest-path "$top/Cargo.toml"
cp "$top/target/$musl/release/chip-guest" "$root/bin/"
for d in "$top"/drivers/*/; do
    m=$(basename "$d")
    cp "$d/$m.ko" "$root/lib/modules/"
done

mkdir -p "$(dirname "$out")"
(cd "$root" && find . | "$top/../omega-vmm/build/bin/busybox" cpio -o -H newc 2>/dev/null) > "$out"
