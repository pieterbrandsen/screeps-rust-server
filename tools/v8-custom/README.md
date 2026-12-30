# Custom V8 Build Kit (`ptrcomp` + `Memory` IC + Builtins PGO)

Builds a custom `librusty_v8.a` for `krebs-rs` on a build host with ~50 GB free disk, `depot_tools`, `gn`, and `ninja`:

1. **Pointer compression with a private 4 GB `IsolateGroup` cage per isolate** (`v8_enable_pointer_compression = true`, `v8_enable_pointer_compression_shared_cage = false` in `args.gn`).
2. **Maglev / TurboFan `Memory` global IC patch**: replace property-cell dependencies for global `Memory` with a global IC load/store so per-tick memhack redefinitions do not trigger deopt/recompile storms. Observable JS behavior remains identical.
3. **Builtins PGO profile**: run `record-builtins-pgo.sh` against a real Screeps bot workload on the matching V8 version, then pass `v8_builtins_profiling_log_file` to `args.gn`.

## Usage

```bash
# 1. Build with pointer compression (private per-isolate cage)
./build-custom-v8.sh /path/to/v8

# 2. Point Cargo / rusty_v8 at the built archive
export RUSTY_V8_ARCHIVE=/path/to/v8/out/krebs-ptrcomp/obj/librusty_v8.a
RUSTFLAGS="-C target-cpu=native" cargo build --profile dist-fast -p server --features v8-runtime
```

On stock V8 (default dev/CI builds), `v8_host::init_v8` already applies runtime GC flags from `KREBS_V8_FLAGS` (default `--max-semi-space-size=16 --no-lazy`).
