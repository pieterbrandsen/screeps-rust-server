# Phase 5 — Extreme-Speed Optimization & Custom V8 Guide

## 1. Custom V8 Build (`ptrcomp` + patches)

V8 execution dominates wall time (~82% on grown worlds; Rust P3 ~10%, serial phases ~2%).

1. **Pointer compression with private 4 GB `IsolateGroup` cage per isolate** (never shared cage).
2. **Maglev / TurboFan `Memory` global IC patch**: emit global IC loads/stores for the global `Memory` binding instead of property-cell dependencies, eliminating per-tick memhack deopt/recompile storms while preserving 100% observable JS semantics.
3. **Builtins PGO profiles**: record profiles from real Screeps bot workloads matching the exact V8 version and feed back into the builtins compile step.
4. **GC tuning knobs**: expose `semiSpaceMb` (8–16 MB) and `heapGrowingPercent` (100%) in `V8RuntimeConfig`.

## 2. Release Build & Allocator

Build with the workspace `dist-fast` profile:

```bash
RUSTFLAGS="-C target-cpu=native" cargo build --profile dist-fast -p server
```

`dist-fast` sets `lto = "fat"`, `codegen-units = 1`, `opt-level = 3`, `debug = false`, `strip = true`.
`panic = "abort"` may be enabled only after confirming zero `catch_unwind` dependencies (room-level failure isolation uses `Result`).

## 3. Measurement Protocol

- Isolated P3 changes: `krebs bench --p3-repeat` on a saved grown world.
- Whole-tick P1 changes: interleaved back-to-back A/B rounds reporting median and min/max.
- Reject any change that does not beat run-to-run noise.
- Never silently mix `FastJs` or `Native` CPU figures with `Strict` or official Screeps baselines.
