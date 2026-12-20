#!/bin/bash
set -euo pipefail

top=$(cd "$(dirname "$0")/.." && pwd)
source "$top/versions.env"
cache=${XDG_CACHE_HOME:-$HOME/.cache}/omega-vmm
bin=$top/build/bin
mkdir -p "$cache" "$bin"

fetch() {
    local url=$1 sha=$2 name=${3:-$(basename "$1")}
    local out=$cache/$name
    if ! { [[ -f $out ]] && echo "$sha  $out" | sha256sum -c --status; }; then
        echo "fetch $name" >&2
        curl -fsSL -o "$out.tmp" "$url"
        if ! echo "$sha  $out.tmp" | sha256sum -c --status; then
            echo "checksum mismatch for $name (got $(sha256sum "$out.tmp" | cut -d' ' -f1))" >&2
            rm -f "$out.tmp"
            exit 1
        fi
        mv "$out.tmp" "$out"
    fi
    echo "$out"
}

# Unless dir holds stamp's unpacking, the checksums of what it is unpacked
# from, empties it and runs the rest, a command that unpacks what into it.
unpack() {
    local what=$1 dir=$2 stamp=$3
    shift 3
    [[ $(cat "$dir/.unpacked" 2>/dev/null) != "$stamp" ]] || return 0
    echo "unpack $what" >&2
    rm -rf "$dir"
    mkdir -p "$dir"
    "$@"
    echo "$stamp" > "$dir/.unpacked"
}

fetch_cad() {
    local tgz suite=$top/build/oss-cad-suite
    tgz=$(fetch "$OSS_CAD_URL" "$OSS_CAD_SHA256")
    unpack "oss-cad-suite $OSS_CAD_VERSION" "$suite" "$OSS_CAD_SHA256" tar -xzf "$tgz" -C "$top/build"
    ln -sfn ../oss-cad-suite/bin/verilator "$bin/verilator"
}

# The packages a chip's guest on Ubuntu's cloud image adds, in build/debs.
fetch_debs() {
    local file sha dir=$top/build/debs
    rm -rf "$dir"
    mkdir -p "$dir"
    while read -r file sha; do
        [[ -n $file ]] || continue
        file=$(fetch "$UBUNTU_POOL/$file" "$sha")
        ln -s "$file" "$dir/"
    done <<< "$CLOUDIMG_DEBS"
}

for group in "$@"; do
    case $group in
        cad|debs) "fetch_$group" ;;
        *) echo "fetch: unknown group $group (cad, debs)" >&2; exit 1 ;;
    esac
done
