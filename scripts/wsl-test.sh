#!/bin/bash
# Runs cargo inside WSL using a self-contained musl toolchain: no system C
# compiler/linker and no sudo needed. Useful on Windows machines where Smart
# App Control blocks locally built (unsigned) test executables.
#
# One-time setup inside WSL:
#   curl --proto =https --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y \
#     --profile minimal --target x86_64-unknown-linux-musl --no-modify-path
#
# Usage (from Windows):  wsl bash scripts/wsl-test.sh test
#         (from WSL):     scripts/wsl-test.sh test --test text_extraction
set -o pipefail
cd "$(dirname "$0")/.." || exit 1
export PATH="$HOME/.cargo/bin:/usr/bin:/bin"
# Keep Linux build artifacts out of the Windows target directory.
export CARGO_TARGET_DIR="$HOME/pdfrs-target"
export CARGO_TARGET_X86_64_UNKNOWN_LINUX_MUSL_LINKER=rust-lld
export CARGO_TARGET_X86_64_UNKNOWN_LINUX_MUSL_RUSTFLAGS="-C linker-flavor=ld.lld -C link-self-contained=yes"
cargo "$@" --target x86_64-unknown-linux-musl 2>&1
