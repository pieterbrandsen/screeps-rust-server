# Agent rules for krebs-rs

For every coding agent in this repository. Edit only this file: `CLAUDE.md` and `GEMINI.md` import it.

Krebs is a Screeps private server in Rust with V8 inside. It must play exactly like the official server, and be as fast as
possible, for JavaScript bots and for Rust bots. Read `ARCHITECTURE.md` for the crates and `docs/TICK.md` for one tick.

## Keep the documents true

A change and its document go in the same commit. Do this without being asked.

| When you change | Update |
|---|---|
| What a tick does, its order, what runs on which thread, or what is sent to a bot | the phase in `docs/TICK.md` |
| Something that makes a tick faster or slower | "Where the time goes" and "What can still be gained" in `docs/TICK.md`, with new measurements |
| A feature the official server has and Krebs lacked | "What a tick does not do yet" in `docs/TICK.md` |
| Crates, their dependencies or what one is for | `ARCHITECTURE.md` |

- Describe what the code does now. No history, no plans that are not in "What can still be gained".
- Name code as `path/to/file.rs::name`. `cargo test -p engine --test docs` fails on a name that is gone and on a tick phase
  without a heading. Fix the document, not the test.
- Never copy a number you did not measure on the code as it is. Say what was measured, and on what.

## Rules

- **Same game.** The official engine decides what is right. A faster tick that ends in another game is a bug.
- **Speed needs proof.** Compare old and new in turns on the same world, and check that both games end the same. Leave out a
  change that does not beat the noise.
- **A player's code is hostile.** It runs in its own process, and nothing it does may stop or slow the server.
- **Tests first.** A fix has a test that fails without it. Before a commit: `cargo test --workspace --features server/v8-runtime`.
  It needs `crates/runtime/js/api_bundle.js`, made by `tools/bundle-api.js`; make it again when you change that file.
