FROM alpine:3.22

RUN apk add --no-cache bash g++ make perl python3 uv rustup

ENV RUSTUP_HOME=/opt/rustup CARGO_HOME=/opt/cargo PATH=/opt/cargo/bin:$PATH
COPY rust-toolchain.toml /tmp/
RUN rustup-init -y --no-modify-path --profile minimal -c rustfmt -c clippy \
        --default-toolchain "$(sed -n 's/^channel = "\(.*\)"/\1/p' /tmp/rust-toolchain.toml)" \
    && chmod -R a+rX /opt
