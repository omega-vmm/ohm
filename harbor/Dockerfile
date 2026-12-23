# ohm and its toolchain, for agents to work on a chip in and for graders to
# grade it in, with no network. Built from the root of the repository, by
# `make harbor-image`.
FROM ubuntu:24.04 AS opensta
RUN apt-get update -q \
    && DEBIAN_FRONTEND=noninteractive apt-get install -y -q --no-install-recommends \
        bison ca-certificates cmake curl flex g++ git libeigen3-dev libfl-dev libfmt-dev make \
        swig tcl-dev zlib1g-dev
COPY tools/install-opensta /
RUN OHM_CACHE=/opt/ohm-cache /install-opensta

FROM ubuntu:24.04

RUN apt-get update -q \
    && DEBIAN_FRONTEND=noninteractive apt-get install -y -q --no-install-recommends \
        ca-certificates clang cmake curl g++ git libclang-dev libfmt9 make patch perl python3 \
        tcl8.6 tmux xz-utils \
    && rm -rf /var/lib/apt/lists/*

ENV RUSTUP_HOME=/opt/rustup CARGO_HOME=/opt/cargo OHM_CACHE=/opt/ohm-cache
ENV PATH=/opt/ohm/target/release:/opt/ohm-cache/bin:/opt/cargo/bin:$PATH
COPY rust-toolchain.toml /tmp/
RUN curl -fsSL https://sh.rustup.rs | sh -s -- -y --no-modify-path --profile minimal \
        --component rustfmt --component clippy \
        --default-toolchain "$(sed -n 's/^channel = "\(.*\)"/\1/p' /tmp/rust-toolchain.toml)"

COPY . /opt/ohm
COPY --from=opensta /opt/ohm-cache/bin /opt/ohm-cache/bin
WORKDIR /opt/ohm
RUN cargo build --release --locked -p ohm && ohm toolchain install cad rdl \
    && rm -rf "$OHM_CACHE/downloads"

# Each example with a [grade], graded and linted: that it scores 1 here, as
# its baselines say, and that all a grade builds is built.
RUN for chip in $(grep -l '^\[grade\]' examples/*/ohm.toml | xargs -n 1 dirname); do \
        ohm -C "$chip" check && ohm -C "$chip" test --sim \
        && ohm -C "$chip" grade --json /tmp/score.json \
        && python3 -c 'import json; s = json.load(open("/tmp/score.json")); assert abs(s["reward"] - 1) < 1e-3, s' \
        || exit 1; \
    done

ENV CARGO_NET_OFFLINE=true
