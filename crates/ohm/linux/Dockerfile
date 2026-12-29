# Builds a chip's driver where the host cannot, as macOS: the guest's kernel's
# headers and compiler, as they were at SNAPSHOT of Ubuntu's archive.
# crates/ohm/src/linux.rs gives each argument.
ARG BASE
FROM $BASE
ARG KVER SNAPSHOT
ENV DEBIAN_FRONTEND=noninteractive
# The snapshots are served by HTTPS alone.
RUN apt-get update -q && apt-get install -qy --no-install-recommends ca-certificates \
    && apt-get update -q --snapshot "$SNAPSHOT" \
    && apt-get install -qy --no-install-recommends --snapshot "$SNAPSHOT" \
        gcc-13 "linux-headers-$KVER" make python3 \
    && rm -rf /var/lib/apt/lists/*
