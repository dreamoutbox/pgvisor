#!/usr/bin/env bash
set -euo pipefail

# Install cross-compiler toolchain and arm64 sysroot/libc dev files for aarch64-unknown-linux-gnu builds on Ubuntu runners.
# gcc-aarch64-linux-gnu only Recommends libc6-dev-arm64-cross, so list it explicitly with --no-install-recommends.
sudo apt-get update
sudo apt-get install -y --no-install-recommends gcc-aarch64-linux-gnu libc6-dev-arm64-cross
