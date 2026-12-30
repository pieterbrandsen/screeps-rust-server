# krebs-rs Architecture

Single-process, in-memory authoritative Screeps private server in Rust + embedded V8.

## Exact Crate Dependency DAG

```
util -> pathfinder -> engine -> {runtime (+v8), backend} -> server (+ modlist)
```

- `util`: Zero third-party deps. JSON, ECMAScript number formatting, `JsStr`, deflate/zlib/gzip/CRC32, base64, SHA-1, SHA-256, HMAC, PBKDF2, FxHash, seeded PRNG, work-stealing thread pool, OS CPU/sys, PNG.
- `pathfinder`: Exact weighted JPS/A* port of `@screeps/driver/native/src/pf.cc`.
- `engine`: Zero V8 and zero networking deps. All determinism (`ORD-POLICY`, `RNG-SEED`, `VClock`, `Compat`) lives strictly in `engine::policy`.
- `runtime`: Only crate linking `v8` (behind `v8-runtime` feature). Exposes `RunnerMode` (`Strict`, `FastJs`, `Native`), `BotRunner`, and visibility-scoped `BotView`.
- `backend`: Zero V8 and zero third-party deps. HTTP/1.1, RFC 6455 WS, SockJS 0.3.24, HMAC/PBKDF2 auth, broadcaster, REST routes.
- `modlist`: Compile-time Rust `Mod`/`Manifest`/`Registry` with deterministic DFS post-order resolution.
- `server`: `krebs` binary wiring P0-P7 tick barriers and dedicated `snapshot-drop` thread.

## Tick Pipeline (Vanilla Barriers, Parallel Inside Phases)

`P0 API/Commands -> P1 Runners (parallel) -> P2 Save/Billing/Route (serial) -> P3 Active Rooms (parallel) -> P4 Install/IDs/Seq (serial) -> P5 Global: Inter-room/Power/Market (serial) -> P6 Time++/Access/Crons/Publish/Checkpoint (serial) -> P7 Pace/Pause`
