#!/usr/bin/env bash
# Static outbound workers. Install the target with rustup before building.
set -euo pipefail
target=${1:?expected TARGET}
case "$target" in
  armv7-unknown-linux-musleabihf|riscv64gc-unknown-linux-musl|aarch64-unknown-linux-musl|x86_64-unknown-linux-musl) ;;
  *) echo 'unsupported musl worker target' >&2; exit 2 ;;
esac
suffix=${target//-/_}
upper=$(printf '%s' "$suffix" | tr '[:lower:]' '[:upper:]')
export "CARGO_TARGET_${upper}_LINKER=rust-lld"
export "CARGO_TARGET_${upper}_RUSTFLAGS=-C target-feature=+crt-static"
export "CC_$suffix=${CLANG:-clang}" "AR_$suffix=${LLVM_AR:-llvm-ar}"
cargo build --locked --release --target "$target" -p symbioted --no-default-features --features remote-worker
