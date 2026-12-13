#!/bin/bash
set -euo pipefail

top=$(cd "$(dirname "$0")/.." && pwd)
source "$top/versions.env"
cache=${XDG_CACHE_HOME:-$HOME/.cache}/pcie
bin=$top/build/bin
kernel=$top/build/kernel/$KVER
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

fetch_vm() {
    local ch busybox kimage kmodules kheaders kheaders_common stamp
    ch=$(fetch "$CH_URL" "$CH_SHA256" "cloud-hypervisor-$CH_VERSION")
    chmod +x "$ch"
    ln -sfn "$ch" "$bin/cloud-hypervisor"

    busybox=$(fetch "$BUSYBOX_URL" "$BUSYBOX_SHA256")
    if [[ $(cat "$bin/.busybox" 2>/dev/null) != "$BUSYBOX_SHA256" ]]; then
        dpkg-deb --fsys-tarfile "$busybox" | tar -xO ./usr/bin/busybox > "$bin/busybox"
        chmod +x "$bin/busybox"
        echo "$BUSYBOX_SHA256" > "$bin/.busybox"
    fi

    # Plain assignments, so a failed fetch stops the script under set -e.
    kimage=$(fetch "$KIMAGE_URL" "$KIMAGE_SHA256")
    kmodules=$(fetch "$KMODULES_URL" "$KMODULES_SHA256")
    kheaders=$(fetch "$KHEADERS_URL" "$KHEADERS_SHA256")
    kheaders_common=$(fetch "$KHEADERS_COMMON_URL" "$KHEADERS_COMMON_SHA256")
    stamp="$KIMAGE_SHA256 $KMODULES_SHA256 $KHEADERS_SHA256 $KHEADERS_COMMON_SHA256"
    if [[ $(cat "$kernel/.unpacked" 2>/dev/null) != "$stamp" ]]; then
        echo "unpack kernel $KVER" >&2
        rm -rf "$kernel"
        mkdir -p "$kernel/root"
        for deb in "$kimage" "$kmodules" "$kheaders" "$kheaders_common"; do
            dpkg-deb -x "$deb" "$kernel/root"
        done
        depmod -b "$kernel/root" "$KVER"
        cp "$kernel/root/boot/vmlinuz-$KVER" "$kernel/vmlinuz"
        chmod 644 "$kernel/vmlinuz"
        ln -sfn "root/usr/src/linux-headers-$KVER" "$kernel/build"
        echo "$stamp" > "$kernel/.unpacked"
    fi
}

fetch_cad() {
    local tgz suite=$top/build/oss-cad-suite
    tgz=$(fetch "$OSS_CAD_URL" "$OSS_CAD_SHA256")
    if [[ $(cat "$suite/.unpacked" 2>/dev/null) != "$OSS_CAD_SHA256" ]]; then
        echo "unpack oss-cad-suite $OSS_CAD_VERSION" >&2
        rm -rf "$suite"
        tar -xzf "$tgz" -C "$top/build"
        echo "$OSS_CAD_SHA256" > "$suite/.unpacked"
    fi
    ln -sfn ../oss-cad-suite/bin/verilator "$bin/verilator"
}

for group in "${@:-vm}"; do
    case $group in
        vm|cad) "fetch_$group" ;;
        *) echo "fetch: unknown group $group (vm, cad)" >&2; exit 1 ;;
    esac
done
