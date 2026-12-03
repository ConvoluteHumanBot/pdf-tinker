#!/bin/bash
# Runs cargo inside WSL. Useful on Windows machines where Smart App Control
# blocks locally built (unsigned) executables, including build scripts.
#
# With a C toolchain (`sudo apt-get install build-essential`) the native
# glibc target is used. Without one, it falls back to a self-contained musl
# build linked by rust-lld (enough for the dependency-free core, but not for
# dependencies with build scripts, such as the `pades` crypto backend).
#
# One-time setup inside WSL:
#   curl --proto =https --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y \
#     --profile minimal --component clippy,rustfmt --target x86_64-unknown-linux-musl --no-modify-path
#
# Usage (from Windows):  wsl bash scripts/wsl-test.sh test --all-features
#         (from WSL):     scripts/wsl-test.sh clippy --all-targets --all-features
set -o pipefail
cd "$(dirname "$0")/.." || exit 1
export PATH="$HOME/.cargo/bin:/usr/bin:/bin"
# Keep Linux build artifacts out of the Windows target directory. Each
# checkout (main folder `pdfrs`, feature worktrees `pdfrs-<branch>`) gets its
# own directory, so parallel builds never wait on each other's cargo lock.
checkout="$(basename "$PWD")"
if [ "$checkout" = pdfrs ]; then
  export CARGO_TARGET_DIR="$HOME/pdfrs-target"
else
  export CARGO_TARGET_DIR="$HOME/pdfrs-target-$checkout"
fi
if command -v cc >/dev/null 2>&1; then
  cargo "$@" 2>&1
else
  export CARGO_TARGET_X86_64_UNKNOWN_LINUX_MUSL_LINKER=rust-lld
  export CARGO_TARGET_X86_64_UNKNOWN_LINUX_MUSL_RUSTFLAGS="-C linker-flavor=ld.lld -C link-self-contained=yes"
  cargo "$@" --target x86_64-unknown-linux-musl 2>&1
fi
