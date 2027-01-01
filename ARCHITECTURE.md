# krebs-rs architecture

Krebs is a Screeps private server in one program: the game rules, the map, the bots, the API and the console. The world
lives in memory. Bots are JavaScript, which runs in V8, or Rust, which is built into the server.

`docs/TICK.md` follows one tick through all of this, with measured times. `crates/engine/tests/docs.rs` fails when either
document names code that is gone.

## The whole picture

```
 clients: game client, upload tools             console: HTTP and TCP
              |                                        |
     crates/server: krebs serve ------ one lock around the world ------+
        |              |                                               |
        |        TickEngine::step (crates/engine)                 HTTP, sockets
        |              |                                          (crates/backend)
        |     +--------+-----------------+
        |     |                          |
        |   P1 bots                    P2..P6 the game itself
        |     |
        |     +-- Rust bot: reads the world in place, in the server's own process
        |     +-- JavaScript bot: a process of its own with V8, reached through two pipes
        |
   history thread, snapshot-drop thread
```

## Crates

```
util -> pathfinder -> engine -> { runtime, backend } -> modlist -> server
```

A crate only uses what is left of it. `runtime` and `backend` do not know each other, and `modlist` does not use `runtime`.

| Crate | What it is for | Rule |
|---|---|---|
| `util` | JSON, JavaScript numbers and strings, compression, hashes, random numbers, thread pool, CPU time | nothing from outside |
| `pathfinder` | The official path search, with the same answers | |
| `engine` | The world, the tick and every game rule | no V8, no network |
| `runtime` | Runs bots, and the JavaScript of the console | the only crate that links V8 (feature `v8-runtime`) |
| `backend` | HTTP, web sockets, tokens, and who follows which room | no V8, nothing from outside |
| `modlist` | Extensions that are compiled in, such as room history | |
| `server` | The `krebs` program: settings, API, console and the loop that runs the ticks. As a library, for a program with Rust bots of its own | |
| `examples/native-bot` | Such a program, with a small bot | uses only `server` |

## The world

`crates/engine/src/world.rs::World` holds everything: rooms, terrain, players, market, flags, and lookup tables such as
which player sees which room.

- A room is a `crates/engine/src/world.rs::RoomSnapshot` behind a shared pointer. It never changes; a tick makes a new one
  and puts it in place of the old. So a client or a bot can read a room while the next tick is worked out.
- An object is a `crates/engine/src/doc.rs::Doc`: fields in the order that JavaScript would give them, with its JSON text
  made once and kept. An object that did not change stays the same one, text included.
- While a room is worked out, its objects are `crates/engine/src/live.rs::Node`: a thin layer of changes over the `Doc`.
- Field names are `crates/engine/src/doc.rs::Atom`: each name exists once, so comparing two is comparing pointers.

## How a bot runs

A player's `runner_mode` decides. `crates/server/src/bots.rs::run` picks the runner.

### JavaScript bots

- Each bot has a process of its own, started and watched by `crates/runtime/src/js_host.rs::JsHost`. In it,
  `crates/runtime/src/bot_process.rs::main` runs V8 with the game's own API, made from the official code by
  `tools/bundle-api.js`.
- A tick is one message in and one out: everything the player sees as JSON, then the orders, `Memory` and console lines.
- A bot's process may use three times its heap and a gigabyte on top of what it holds when it starts; V8 compiles WebAssembly in that.
- A bot that loops, crashes or fills its memory costs only its own tick. After a crash it waits 10 ticks, then 20, up to
  1,280.
- Mode `strict` is the default. `fast_js` is for trusted code that leaves the objects of JavaScript itself alone.

### Rust bots

- A bot implements `crates/runtime/src/native_host.rs::NativeBot` and is built into the server. The server itself has only
  `crates/runtime/src/native_starter.rs::StarterNativeBot`, called `starter`. A program of your own has more: its `main` calls
  `crates/server/src/lib.rs::run` with a list of `crates/runtime/src/native_host.rs::NativeBotKind`, and is then `krebs` with
  those bots. `examples/native-bot` is such a program, and needs nothing but the crate `server`.
- `"runner": {"nativeBots": {"alice": "starter"}}` in the settings lets a bot play for a player. That player needs no
  code. Who is taken out of the list goes on with their own code after the restart. A name that this server does not know
  stops it at the start.
- It runs in the server's process, on a worker of the tick (`crates/runtime/src/native_host.rs::NativeHost`), at the same time as the other
  bots. There is no text, no copy and no pipe in between. It stays alive from tick to tick.
- `crates/runtime/src/native_host.rs::NativeTick` is all that a bot has in a tick: the whole `World`, its orders, and what follows.
  `NativeTick::view` gives a `crates/runtime/src/lib.rs::BotView`, which shows only what the player may know;
  `crates/runtime/src/lib.rs::IntentEmitter` writes the usual orders. That a bot looks no further is up to the bot.

| What | As for JavaScript | Different |
|---|---|---|
| `Memory`, segments, `InterShardMemory` | The same places and limits, so a player can change from one kind to the other. A segment is there from the tick after it was asked for. Making segments public does nothing | Nothing is read, written or copied unless the bot asks. It is told when `Memory` or a segment was changed from outside. The API changes the saved `Memory` itself, which has to be JSON for that |
| Console | Lines, commands and errors go the same way, with the same limits. A command gets one try, after the tick | The bot says itself what a command does (`NativeBot::command`) |
| Drawings | The same text, kept only for what somebody looks at | |
| CPU | The same limit, bucket, tick limit and 0.2 for each order | Making the bot and reading the world count as its time; only the time of its own thread does |
| A tick that takes too long | Lost, and billed for 500 ms | It cannot be stopped. It is billed for all the time it took, and what the bucket cannot pay costs the next ticks. The bot is told that the tick was lost |
| A crash | Billed, and the bot starts afresh from what was saved | After a panic that is in the next tick, without a rest. The console says in which line it was |

What the server cannot do for a Rust bot, so only run one that you trust:

- **Stop it.** A bot that never returns stops the whole game, the API and the saving too. After 5 seconds the log names it, and
  the only way out is to kill the server, which loses what came after the last save.
- **Survive** a stack overflow, `abort`, a second panic during a panic, or a bot that fills the memory. A program built with
  `panic = "abort"` ends at every panic.
- **Count** the time of threads that a bot starts itself, or limit its memory.
- **Hide** what the player cannot see, or drop a `crates/engine/src/intents.rs::TypedIntent` for the object of another player. It does
  drop the other orders for those.

## Threads

| Thread | Does |
|---|---|
| main | The tick, from start to end, holding the lock on the world |
| `krebs-w0`, `krebs-w1`, ... | Bots in P1 and rooms in P3. `runner.threads`, or one per core that the server may use |
| `history` | Writes and compresses finished room history |
| one per save | Writes the saved world |
| `native-watch` | Names a Rust bot that hangs in the log |
| `snapshot-drop` | Frees views of the world that nobody needs any more |
| `http-accept`, and one per connection | API and sockets. They wait for the lock, so between ticks |

At full speed there is no time between ticks, and an API call waits for the tick that is running. Give a server that people use a tick
rate.

## What a client can ask

The routes, the answers and the refusals are those of an official private server with the launcher's usual mods, so the
game's page and the usual tools work unchanged.

- `crates/server/src/player_api.rs`: accounts, logins, code, Memory, console and the first spawn.
- `crates/server/src/client_api.rs`: what the game's page needs to play by hand. An order given there waits in
  `World::manual_orders` and joins the player's own in the next tick, under the same rules.
- `crates/server/src/leaderboard.rs`: the ranking lists, this month's and those of the months before it, for upgrading controllers
  and for processing power. A month follows the real calendar (UTC), not the clock of the world. A world saved before there were
  scores starts counting at nothing.
- `crates/server/src/launcher_api.rs`: names, passwords, lasting tokens and tokens with limited rights (`screepsmod-auth`),
  server numbers, nukes and battles (`screepsmod-admin-utils`).
- `crates/server/src/channels.rs` and `crates/backend/src/broadcaster.rs`: rooms, the dots of the world map, console, CPU, Memory
  paths, resources, code and messages over the socket. A player's own drawings (`RoomVisual`, `Game.map.visual`) go along
  with a room and the world map. The console key `roomVisual:` stays empty: a bot hands over only what a client shows.
- A player whose document says `codeHidden: true` has code that nobody can read, not even with their login, and a console that
  takes no commands; uploading still works.
- Not here: more than one branch of code (asking for another is refused), logging in with Steam, GitHub or GitLab, and the
  admin page under `/web`.

## Rules that keep the game right

- **Same seed, same game.** Chance, time and order come only from `crates/engine/src/policy.rs::Policy`. Rooms are worked out
  at the same time, but new ids are handed out afterwards, on one thread.
- **Same as the official game.** `crates/engine/tests/official_orders.rs` runs every order next to recorded results of the
  official engine, on both the normal and the fast path.
- **A room that fails** keeps its last state and does not take the others down.
- **Orders are checked** against the official list of fields (`crates/engine/src/system.rs::sanitize_intent`) before the engine
  sees them.

## The console

A command runs the official console code (`crates/runtime/js/cli`) in a V8 of its own, made for that command
(`crates/runtime/src/cli_js.rs::run_console_command`). It reaches the server only through
`crates/runtime/src/cli_js.rs::CliHost`, answered by `crates/server/src/cli_server.rs::Console`, which takes the lock for one call at a
time, or from the reading to the writing of a change, so that no tick is undone. The console has a port of its own and is not
on the port of the game:

- **The database.** `storage.db.users`, `rooms.objects` and the rest are views of the world, made and written back by
  `crates/engine/src/db.rs::docs` and `crates/engine/src/db.rs::write`. A field the world does not know is kept beside it and comes back
  as it was written. Importing an official world goes the same way.
- **The environment.** The clock, the pause, the pace, `Memory` and segments are the world's own values; other keys are kept
  with the world.
- **Calls** such as `bots.spawn` (scripts from `<data>/bots/<name>`), `system.runTicks`, `system.save` and `system.resetAllData`.

Making strongholds, making and removing rooms and running one repeating job answer that they are not available yet.

## What outlives a restart

All of it is in the `data` folder. Without one, everything is gone when the server stops.

- **The world**, in `world.bin`, with the save before it as `world.bin.prev`. `serve` saves every `engine.saveSeconds` (60),
  on `system.save()` in the console, and when it stops. The tick only takes a cheap copy
  (`crates/engine/src/persist.rs::Checkpoint`); another thread writes it. A server that is killed loses what came after its last
  save. A pause and a pace set on the console are part of it. With a saved world, `world.original` is not read again.
- **The key of the players' sign-ins**, in `sign-in.key` (`crates/server/src/sign_in_key.rs::of`), so that nobody has to sign in again. A new
  world gets a new key. Whoever reads it can act as any player, so do not hand it out with a copy of the world.
- When neither save can be read the server does not start, so that no new world is written over them.
- **Room history**, in `room-history/<room>/<first tick>.json.gz` (`crates/modlist/src/builtins.rs::HistoryStore`), until it is
  `keepTicks` old. The first tick of a file shows the whole room and later ticks show what changed. It is read at
  `/room-history?room=W1N1&time=100` or `/room-history/shard0/W1N1/100.json` (`crates/server/src/history_api.rs::answer`); the
  `X-History-Status` header says why there is none.

## Settings

`krebs serve --config krebs.json`, read by `crates/server/src/lib.rs::load_krebs_config`: `http`, `cli`, `data`,
`world.original` (a world from an official private server), `engine` (tick rate, history size, time between saves, jobs to leave out) and
`runner` (threads, time limit, memory per bot, API bundle, and who is played by a Rust bot). `<data>/ucs.json` holds what our own lanes need: the shard's name,
the folder of the browser client, history, and the rules in `crates/server/src/lane_rules.rs::LaneRules`. `KREBS_V8_FLAGS` replaces the V8 settings of every bot.

`constants` changes the rules of the game by their official names, such as `{"CREEP_LIFE_TIME": 3000, "CONTROLLER_LEVELS": {"3": 9}}`
(`crates/engine/src/constants.rs::set_rules`). They are set once, before the world is read; a name or a value that cannot be
used stops the server. The same change goes to every bot, in front of its API bundle (`crates/server/src/bots.rs`), and to the
console (`crates/runtime/src/cli_js.rs`). The fast path of P3 knows only the normal rules, so it is not used then.

`krebs new --sectors 3x3 --seed 7 --out world.json` makes a new map of whole sectors (`crates/engine/src/sectors.rs::generate_sectors`)
as a file for `world.original`. A seed always gives the same map. It holds only the rooms, their terrain and their objects.

## Not finished

- `krebs import`, `krebs export` and `krebs user` only print a line. More than one shard works only in the benchmark.
- Written but used nowhere: `crates/runtime/src/typed_view.rs`, `crates/runtime/src/doc_reuse.rs`, `crates/runtime/src/sched.rs`,
  `crates/engine/src/wire.rs` and `crates/engine/src/bulk.rs`.
- What the game itself still lacks is at the end of `docs/TICK.md`.
