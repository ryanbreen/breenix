FROM rust:1.91-slim
ARG TOOLCHAIN

# Binary filesystem tools only; the BreenFS formatter uses this checkout's code,
# built with the channel rust-toolchain.toml pins (tools/breenfs uses nightly features).
RUN apt-get update && apt-get install -y --no-install-recommends e2fsprogs python3 \
    && rm -rf /var/lib/apt/lists/* \
    && rustup toolchain install "$TOOLCHAIN" --profile minimal
