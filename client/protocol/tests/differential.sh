#!/usr/bin/env bash
# Builds rubylight-protocol for this machine and compares it with the old C++ framing on
# random and corrupted frames. Usage: tests/differential.sh [seeds] [streams per seed]
set -euo pipefail

here="$(cd "$(dirname "$0")/.." && pwd)"
seeds="${1:-8}"
streams="${2:-2000}"
jobs=${TEST_NATIVE_JOBS:-$(nproc 2>/dev/null || getconf _NPROCESSORS_ONLN || echo 1)}
[[ "$jobs" =~ ^[1-9][0-9]*$ && "$seeds" =~ ^[1-9][0-9]*$ && "$streams" =~ ^[1-9][0-9]*$ ]] ||
    { echo "TEST_NATIVE_JOBS, seeds and streams must be positive integers" >&2; exit 2; }
cargo build --locked --manifest-path "$here/Cargo.toml" -p rubylight-protocol-ffi --release --quiet
target_dir="${CARGO_TARGET_DIR:-$here/target}"
bin="$target_dir/differential"
"${CXX:-c++}" -std=c++17 -O2 -fsanitize=address,undefined -fno-sanitize-recover=all \
    -I "$here/ffi/include" "$here/tests/differential.cpp" "$target_dir/release/librubylight_protocol.a" -o "$bin"

# Each process seeds its own generator and returns nonzero on any mismatch.
seq 1 "$seeds" | xargs -P "$jobs" -I {} "$bin" {} "$streams"
