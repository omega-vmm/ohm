FROM alpine:3.22

RUN apk add --no-cache bash g++ make perl rustup

ENV RUSTUP_HOME=/opt/rustup CARGO_HOME=/opt/cargo PATH=/opt/cargo/bin:$PATH
COPY rust-toolchain.toml /tmp/
# With all that file asks for: whoever builds cannot write there.
RUN rustup-init -y --no-modify-path --profile minimal -c rustfmt -c clippy \
        --default-toolchain "$(sed -n 's/^channel = "\(.*\)"/\1/p' /tmp/rust-toolchain.toml)" \
    && rustup target add $(sed -n 's/^targets = \[\(.*\)\]/\1/p' /tmp/rust-toolchain.toml | tr -d '",') \
    && chmod -R a+rX /opt
