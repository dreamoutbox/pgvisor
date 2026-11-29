#!/usr/bin/env bash
set -euo pipefail

# Install cross-compiler toolchain for aarch64-unknown-linux-gnu builds on Ubuntu runners.
sudo apt-get update
sudo apt-get install -y --no-install-recommends gcc-aarch64-linux-gnu
