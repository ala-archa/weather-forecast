# Image of the build host, used through rb. It copies nothing from the tree.
# GDAL of this Debian release is the version the specification was checked with.
ARG RUST_VER
FROM rust:$RUST_VER-trixie

RUN rustup component add rustfmt clippy
# The stand needs iproute2, openssl and util-linux, the test of a power loss strace, the
# reference lab zstd, crates in C cmake and clang.
# Python repeats the reference calculations, Node and Chromium open the page of the map.
RUN apt-get update \
    && apt-get install -y --no-install-recommends \
        libgdal-dev pkg-config cmake clang \
        iproute2 util-linux openssl make rsync strace zstd \
        python3 python3-gdal python3-numpy python3-yaml python3-jsonschema \
        nodejs chromium \
        gcc-aarch64-linux-gnu libc6-dev-arm64-cross qemu-user \
    && rm -rf /var/lib/apt/lists/*

# The node of the hut is a Raspberry Pi 4, qemu runs its program here.
RUN rustup target add aarch64-unknown-linux-gnu

# The test of the page needs WebSocket, Node of this release hides it behind an option.
ENV NODE_OPTIONS=--experimental-websocket
