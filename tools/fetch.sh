#!/bin/bash
set -euo pipefail

top=$(cd "$(dirname "$0")/.." && pwd)
source "$top/versions.env"
cache=${XDG_CACHE_HOME:-$HOME/.cache}/omega-vmm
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
    local busybox kimage kmodules kheaders kheaders_common stamp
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
    ln -sfn "kernel/$KVER/vmlinuz" "$top/build/vmlinuz"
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

# NVIDIA's driver, unpacked without running its installer, and glibc for
# nvidia-smi.
fetch_nvidia() {
    local run libc6 dir=$top/build/nvidia/dist stamp="$NVIDIA_SHA256 $LIBC6_SHA256"
    run=$(fetch "$NVIDIA_URL" "$NVIDIA_SHA256")
    libc6=$(fetch "$LIBC6_URL" "$LIBC6_SHA256")
    if [[ $(cat "$dir/.unpacked" 2>/dev/null) != "$stamp" ]]; then
        echo "unpack NVIDIA $NVIDIA_VERSION" >&2
        rm -rf "$dir"
        mkdir -p "$dir/libc6"
        local skip
        skip=$(sed -n 's/^skip=\([0-9]*\)$/\1/p;4q' "$run")
        tail -n +"$skip" "$run" | zstd -dc | tar -x -C "$dir"
        dpkg-deb -x "$libc6" "$dir/libc6"
        echo "$stamp" > "$dir/.unpacked"
    fi
}

# Ubuntu's cloud image as a raw disk, which --disk takes, the kernel and
# initrd it was built with, and in debs/ the packages a chip's guest adds.
fetch_ubuntu() {
    local image kernel initrd file sha dir=$top/build/cloudimg
    image=$(fetch "$CLOUDIMG_URL" "$CLOUDIMG_SHA256")
    kernel=$(fetch "$CLOUDIMG_KERNEL_URL" "$CLOUDIMG_KERNEL_SHA256")
    initrd=$(fetch "$CLOUDIMG_INITRD_URL" "$CLOUDIMG_INITRD_SHA256")
    if [[ $(cat "$dir/.unpacked" 2>/dev/null) != "$CLOUDIMG_SHA256" ]]; then
        echo "convert $(basename "$image") to raw" >&2
        rm -rf "$dir"
        mkdir -p "$dir"
        qemu-img convert -O raw "$image" "$dir/disk.raw"
        echo "$CLOUDIMG_SHA256" > "$dir/.unpacked"
    fi
    ln -sfn "$kernel" "$dir/vmlinuz"
    ln -sfn "$initrd" "$dir/initrd"
    rm -rf "$dir/debs"
    mkdir "$dir/debs"
    while read -r file sha; do
        [[ -n $file ]] || continue
        file=$(fetch "$UBUNTU_POOL/$file" "$sha")
        ln -s "$file" "$dir/debs/"
    done <<< "$CLOUDIMG_DEBS"
}

for group in "${@:-vm}"; do
    case $group in
        vm|cad|nvidia|ubuntu) "fetch_$group" ;;
        *) echo "fetch: unknown group $group (vm, cad, nvidia, ubuntu)" >&2; exit 1 ;;
    esac
done
