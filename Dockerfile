# syntax=docker/dockerfile:1
#
# The only toolchain steamcli needs: nothing Rust is installed on the host.
# `make` runs every cargo command inside the `toolchain` image, with the
# source bind-mounted and the cargo home in a named volume (see Makefile).

ARG RUST_VERSION=1.100.1

FROM rust:${RUST_VERSION}-bookworm AS toolchain

# Zig is the cross linker for cargo-zigbuild: static musl steamcli (x86_64 + aarch64), and the
# steamclient.so games load, against glibc 2.17 (aarch64 for Proton, x86_64 + i686 for Linux games).
# The image itself is built for x86_64 hosts (CI runners, dev machine).
ARG ZIG_VERSION=0.17.1
ARG ZIG_SHA256=3581863e3cbcfd0fce0efc682ce7e9e93da96668a977791d356a26d2a7e9b17a
RUN curl -fsSL -o /tmp/zig.tar.xz \
        "https://ziglang.org/download/${ZIG_VERSION}/zig-x86_64-linux-${ZIG_VERSION}.tar.xz" \
 && echo "${ZIG_SHA256}  /tmp/zig.tar.xz" | sha256sum -c - \
 && mkdir /opt/zig \
 && tar -xJf /tmp/zig.tar.xz -C /opt/zig --strip-components=1 \
 && rm /tmp/zig.tar.xz
ENV PATH="/opt/zig:${PATH}"

# cmake builds zlib-ng (flate2's backend) into the static binaries.
RUN apt-get update \
 && apt-get install -y --no-install-recommends cmake \
 && rm -rf /var/lib/apt/lists/*

RUN rustup component add rustfmt clippy llvm-tools-preview \
 && rustup target add x86_64-unknown-linux-musl aarch64-unknown-linux-musl \
        aarch64-unknown-linux-gnu x86_64-unknown-linux-gnu i686-unknown-linux-gnu

RUN cargo install --locked \
        cargo-zigbuild@0.24.1 \
        cargo-llvm-cov@0.9.4 \
        cargo-deny@0.22.3 \
 && rm -rf /usr/local/cargo/registry /usr/local/cargo/git

# Cargo home for the (non-root) build user. A new named volume mounted here
# starts from this directory, permissions included.
RUN mkdir -m 1777 /cargo
ENV CARGO_HOME=/cargo \
    HOME=/tmp

WORKDIR /src
