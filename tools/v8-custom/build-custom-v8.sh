#!/usr/bin/env bash
# Builds custom monolithic ptrcomp V8 (private 4 GB cage per isolate) for krebs-rs.
set -euo pipefail

V8_DIR="${1:-}"
if [ -z "$V8_DIR" ] || [ ! -d "$V8_DIR" ]; then
  echo "usage: $0 <path-to-v8-checkout>" >&2
  exit 2
fi

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
OUT_DIR="$V8_DIR/out/krebs-ptrcomp"
mkdir -p "$OUT_DIR"
cp "$SCRIPT_DIR/args.gn" "$OUT_DIR/args.gn"

cd "$V8_DIR"
gn gen "$OUT_DIR"
ninja -C "$OUT_DIR" v8_monolith
echo "Built: $OUT_DIR/obj/libv8_monolith.a"
