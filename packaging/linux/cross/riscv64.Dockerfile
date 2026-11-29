# cross image for riscv64gc-unknown-linux-gnu on Ubuntu 20.04 (glibc 2.31), see Cross.toml.
# Env as in the official cross-rs riscv64 image.
FROM ubuntu:20.04@sha256:8feb4d8ca5354def3d8fce243717141ce31e2c428701f6682bd2fafe15388214

ENV DEBIAN_FRONTEND=noninteractive
# riscv64 packages come from ports.ubuntu.com, the amd64 ones stay on archive.ubuntu.com.
RUN sed -i 's/^deb /deb [arch=amd64] /' /etc/apt/sources.list \
 && for s in focal focal-updates focal-security; do \
        echo "deb [arch=riscv64] http://ports.ubuntu.com/ubuntu-ports $s main universe"; \
    done > /etc/apt/sources.list.d/ports.list \
 && dpkg --add-architecture riscv64 \
 && apt-get update \
 && apt-get install --assume-yes --no-install-recommends \
        ca-certificates pkg-config make gcc libc6-dev \
        gcc-riscv64-linux-gnu g++-riscv64-linux-gnu libc6-dev-riscv64-cross \
        libfontconfig1-dev:riscv64 \
 && rm -rf /var/lib/apt/lists/*

ENV CROSS_TOOLCHAIN_PREFIX=riscv64-linux-gnu- \
    CROSS_SYSROOT=/usr/riscv64-linux-gnu \
    CARGO_TARGET_RISCV64GC_UNKNOWN_LINUX_GNU_LINKER=riscv64-linux-gnu-gcc \
    AR_riscv64gc_unknown_linux_gnu=riscv64-linux-gnu-ar \
    CC_riscv64gc_unknown_linux_gnu=riscv64-linux-gnu-gcc \
    CXX_riscv64gc_unknown_linux_gnu=riscv64-linux-gnu-g++ \
    PKG_CONFIG_PATH=/usr/lib/riscv64-linux-gnu/pkgconfig/ \
    PKG_CONFIG_ALLOW_CROSS=1 \
    RUST_TEST_THREADS=1
# binutils 2.34 of 20.04 rejects the RISC-V ISA attributes of current rustc objects
# ("unsupported ISA subset `z'"), so link with the rust-lld of the toolchain cross mounts at /rust.
ENV CARGO_TARGET_RISCV64GC_UNKNOWN_LINUX_GNU_RUSTFLAGS="-C link-arg=-fuse-ld=lld -C link-arg=-B/rust/lib/rustlib/x86_64-unknown-linux-gnu/bin/gcc-ld"
