#!/usr/bin/env bash
# Records a V8 builtins PGO profile from a real Screeps bot workload.
set -euo pipefail

KREBS_BIN="${1:-/target/dist-fast/krebs}"
BOT_JS="${2:-/bot/main.js}"
OUT_LOG="${3:-builtins.pgo}"

echo "Recording builtins PGO profile using $KREBS_BIN on $BOT_JS -> $OUT_LOG"
KREBS_V8_FLAGS="--max-semi-space-size=16 --no-lazy --turbo-profiling-output=$OUT_LOG" \
  "$KREBS_BIN" bench --world 22x22 --ticks 2000 --bot "$BOT_JS"
echo "Done: $OUT_LOG (set v8_builtins_profiling_log_file in args.gn)"
