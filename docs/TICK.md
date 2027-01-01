# One tick, from start to finish

What happens between two game times, where the time goes, and what can still be made faster. `crates/engine/tests/docs.rs`
fails when a phase of the tick is missing here or when a name below no longer exists in the code.

```
        serve loop (crates/server/src/lib.rs), holds the state lock from P0 to P6
 P0 commands
 P1 bots            one bot per worker, slowest first ---> bot process: parse, build Game, loop, answer
 P2 save and route  one thread
 P3 rooms           one worker per room, all at once
 P4 install         one thread
 P5 global          one thread
 P6 next time       one thread ---> history thread writes and compresses; snapshot-drop thread frees the old view
 P7 send and wait   sockets, then sleep until the tick rate
```

A phase starts when the one before it is completely done. Phases that touch the whole world run on one thread, so the
result does not depend on which worker was first: the same seed and the same bots give the same game.

## P0: commands

Before the tick, `serve` lets waiting requests go first (`crates/server/src/shared.rs::lock_for_tick`), for at most 5 ms.
A paused game does not get to the tick, unless the console asked for a number of ticks with `system.runTicks`. The rules of
the lane then set each player's CPU (`crates/server/src/lane_rules.rs::before_tick`), the settings
who is played by a Rust bot (`crates/server/src/bots.rs::before_tick`), and a new month on the real calendar puts the scores of the last one away
(`crates/server/src/leaderboard.rs::follow_calendar`).

`crates/engine/src/tick.rs::step` starts the room history afresh when somebody moved the clock, and adds what changed between
two ticks from outside, such as a flag or an object that the console wrote, to the history of this tick. A piece of history
that begins there shows the room as it was before.

## P1: bots

1. `crates/engine/src/runner/make.rs::users_to_run` lists the players who are active, have CPU and have code or
   a Rust bot.
2. `crates/engine/src/runner/data.rs::build_input` gives each its saved memory and segments.
3. `crates/server/src/bots.rs::run` picks what plays: JavaScript, or a Rust bot that is built into the server.
4. `crates/engine/src/tick.rs::run_bots` gives each worker a bot, and the next one when that has ended. The bot that usually
   takes longest starts first, and one that did not run in the last tick before all others, so that the tick does not
   wait for a slow bot that began last. The orders are still taken in the order of the players.
5. `crates/engine/src/tick.rs::step` waits for the slowest bot. With enough threads that one bot decides how long P1 takes.

**A JavaScript bot** has a process of its own, so a bot that crashes or fills its memory costs only its own tick.

| Step | Where |
|---|---|
| Write everything the player sees as JSON text | `crates/runtime/src/v8_host.rs::build_runtime_data_json` |
| Send it through a pipe and wait | `crates/runtime/src/js_host.rs::run` |
| Parse it, build `Game`, run the loop, write `Memory` and the orders as text | `__krebs_run_tick` in `tools/bundle-api.js` |
| Read the orders back | `crates/runtime/src/v8_host.rs::read_run` |

The objects go in the official order (`v8_host.rs::objects_in_order`): others' objects first, then the bot's own over all
rooms, oldest first. A bot that goes through `Game.creeps` acts in that order, so another order plays another game.

What came from outside since the bot's last tick goes along: console commands, and `Memory` or segments that the console or
the API replaced. The commands run after the loop, each one time, and their answers come back with the orders. A bot that calls
`Game.cpu.halt()` loses that tick and starts afresh in the next.

What a bot draws stays in its process, unless one of its player's clients has that room or the world map open
(`crates/backend/src/broadcaster.rs::watched_drawings`). Then the bot is asked for those drawings along with the tick and
hands them over after its time is taken, so looking on costs the player no CPU.

The text of an object is made once and kept with the object (`crates/engine/src/doc.rs::json`), so only what changed is
written again. The bot still parses all of it.

The orders and the history of the market are the same for every bot, and can be more than half of what one is given. Their
text is made once for all (`crates/runtime/src/v8_host.rs::MarketText`) and sent only when it changed; the bot keeps what
it has. A bot that starts afresh, or whose last tick failed, is sent all of it. The official code hands out copies only, so
what a bot does to an order is gone in the next tick. Its own orders and its transactions go along every tick.

`Game` is made anew each tick by the official code, which `tools/bundle-api.js` changes where a bot cannot notice it:

- Each object is written only into the lists that most bots need. What stands in a room or on a tile, all objects by room and
  the player's own objects are listed at the first question about them. Whoever never looks around pays nothing for it. The
  first look counts as the bot's own time, where making `Game` is not billed.
- The lists of what stands on each tile are emptied and used again.
- `RoomPosition` works out the number of a room once.
- The list of all rooms is parsed once, and a module finds the others it asks for only once.

A getter such as `creep.my` keeps its answer on the object as `_my`, where a bot can see it. So `Game` asks the same getters in
the same order as the official code does.

**A Rust bot** is played by `crates/runtime/src/native_host.rs::NativeHost`, on the worker itself: no text, no process, no `Game`.

1. A bot that still has to pay for a tick that took too long skips this one. Its console commands, and the news that
   `Memory` was written from outside, wait for it.
2. The bot of the last tick goes on. There is a new one at the start, after a panic, a halt or a restart from the console, or
   in another world.
3. It reads the world in place and gives its orders through `crates/runtime/src/native_host.rs::NativeTick`. Then it answers the console
   commands. The worker's CPU time is taken around all of this.
4. A panic ends here. Its tick gives no orders and saves nothing, but is billed. So is a tick that took too long, which is
   noticed only when the bot returns; until then the whole tick waits (`ARCHITECTURE.md`, "Rust bots").

## P2: save and route

`crates/engine/src/runner/make.rs::save_run` stores memory and bills CPU. Then every order goes to the room of the object it is
for. An order for another player's object is dropped here. A room is active when it has an order, or when something in it
is due (`crates/engine/src/world.rs::due`); all other rooms cost nothing this tick.

## P3: rooms

Each active room is worked out by itself from its own state of the last tick.

- **Normal path**, `crates/engine/src/processor/room_tick.rs::process_room_m1`: first the game's own creatures decide what they
  want, source keepers and raiders in `crates/engine/src/processor/npc.rs`, strongholds in
  `crates/engine/src/processor/stronghold.rs::decide`, whose largest two kinds pick what to shoot in
  `crates/engine/src/processor/stronghold/targeting.rs::strike`; a room without them skips this. Then room orders, then the orders
  to each object in the order in which the bot gave them (`crates/engine/src/intents.rs::ObjectOrders`), then movement (`crates/engine/src/processor/movement.rs`), then the upkeep of every object
  (`crates/engine/src/processor/upkeep.rs::tick_object`). A room that fails keeps its last state.
  A room in which nothing happened sleeps until something in it is due.
  A rule that only asks something reads the object where it lies (`crates/engine/src/live.rs::look`). An object is copied
  only when something in it changed, and what the rest of the tick looks up in a new one
  (`crates/engine/src/world.rs::DocFacts`: timers, owner, kind) is read here, by the workers.
- **Fast path**, `crates/engine/src/processor/hot_room.rs::process_tick`: plain columns of numbers in place of objects. It needs
  typed orders from a Rust bot, a room with nothing but creeps, sources, a mineral, a controller and one spawn
  (`crates/engine/src/processor/hot_room.rs::is_eligible`), the normal game constants, and no view and no history. `serve` always keeps history, so **only
  the benchmark uses the fast path today**.

## P4: install

New objects get their id and their place in the order here, on one thread, because ids must not depend on timing. Changed
rooms replace the old ones (`crates/engine/src/world.rs::install_room`), which asks the objects for nothing but their
`DocFacts`, and the changes go into the room history
(`crates/engine/src/tick.rs::record_history`). As on the official server, a new
object goes into the history of the next tick, except a pile, and what dies on its own turn leaves it then too.
What players earned by upgrading controllers and processing power is added to their totals and to their score of the month
(`crates/engine/src/world.rs::earn_control`, `crates/engine/src/world.rs::earn_power`).

## P5: global

What reaches beyond one room, in `crates/engine/src/processor/global.rs::process_global`: creeps that cross into another room, power
creeps, and the market. A creep crosses into every open room, also one without objects; before a closed one it waits on the edge.

## P6: next time

The clock goes up and the repeating jobs run (`crates/engine/src/cron/cronjobs.rs::run_all`): raids, power
banks and deposits (`crates/engine/src/cron/events.rs`), strongholds that appear and spread
(`crates/engine/src/cron/strongholds.rs`), orders of terminals that belong to nobody, and market history. One second of the
official schedule is one tick here, and the same seed gives the same events. `disabledCronjobs` turns a job off.
A full piece of history goes to the history thread, which writes, compresses and stores it
(`crates/modlist/src/builtins.rs::HistoryMod`). When a client follows along, the new view of the world is published for it
(`crates/engine/src/world.rs::publish_view`).

## P7: send and wait

Still in the lock, `serve` sends console lines, CPU use and room changes to whoever watches
(`crates/backend/src/broadcaster.rs::broadcast`). A player's own flags go along with the room, also when
only they changed, and so does what the player's bot drew in this tick. A client that is behind gets no drawings. Then it lets go of the lock and sleeps until the tick rate is reached.

## Where the time goes

Measured on eight efficiency cores of a home server (`dist-fast` build), in thousandths of a millisecond (us). Compare the
columns, not the numbers with another computer.

**One JavaScript bot, one room, 1,500 ticks: 40,000 us a tick.** The bot is Overmind, a heavy one, at the start of its
game. The computer was busy with other work, so only the parts say something.

| Step | us | Part |
|---|---|---|
| The bot's own code | 37,300 | 93% |
| Build `Game` | 1,140 | 3% |
| Write `Memory` and the orders | 460 | 1% |
| P3 rooms | 455 | 1% |
| Parse what the player sees | 240 | 1% |
| Read the orders back | 130 | below 1% |
| Write what the player sees | 115 | below 1% |
| P2, P4, P5 and P6 together | 175 | below 1% |

This benchmark runs V8 in the same process, and has no market. In `serve` the two pipes come on top.

**Seven JavaScript bots in `serve`, a saved game with 476 creeps at tick 64,300: 219 ms of CPU a tick** (206 to 232 in four
runs, on the same busy computer). The server itself, without the processes of the bots, takes 35 ms of it (33 to 37). When
the rules copied what they only read, P4 looked every object through and the history copied what it compared, the same
ticks took 237 ms (218 to 251) at the same moment, and the server itself 51 ms (46 to 54).

**Sixteen JavaScript bots on four workers in `serve`, a saved game at tick 10,350: 20 ms a tick** (19 to 21 in four runs of 300
ticks on performance cores, on a busy computer), with 79 ms of CPU. The id of the heaviest bot sorts last there. When the
bots started in the order of their ids, the same ticks took 27 ms (26 to 28) with the same CPU. With an id for that bot that
sorts first, both orders were equally fast.

**Eight JavaScript bots on four workers in `serve`, a saved game at tick 317,000:** to build `Game` takes 6.1 ms a tick for all
bots together (5.7 to 6.7 in four runs of 400 ticks on performance cores, on a busy computer). With every object written into
all lists of the official code at once, it took 8.4 ms (8.1 to 8.7) in turns with those runs. All CPU of such a tick is about
120 ms, 73 of it the bots' own code, and there the difference is lost in the noise.

**One Rust bot, everything that `serve` keeps** (`multiroom_bench served`, two creeps a room):

| Rooms | Whole tick | P1, the bot | P2 | P3 | P4 | P5 | P6 |
|---|---|---|---|---|---|---|---|
| 1 | 56 | 9 | 1 | 21 | 2 | 0.6 | 3 |
| 4 | 577 | 194 | 5 | 21 | 11 | 2 | 9 |
| 10 | 919 | 385 | 10 | 30 | 23 | 2 | 13 |
| 50 | 3,654 | 1,903 | 88 | 142 | 146 | 7 | 46 |

The phases show the CPU time of the main thread. In P3 the other workers do most of the work, so the whole tick is longer
than the sum. The bot spends most of its time on finding paths.

The middle of three runs, on a busy computer. At a quieter moment the 50 rooms took 3,175 us, and 1,890 us on the fast path
of P3.

## What can still be gained

Largest first, for each kind of bot.

**JavaScript bots**

1. **The bot's own code.** Only the bot can change this much. A larger young part of V8's
   memory (`semiSpaceMb` 64 under `runner`) took about 8% less CPU with seven bots, but 2.7 GB in place of 1.5 GB. It is
   not the default: the size is fixed when a bot starts, so a game that players join later can run out of memory, and then
   bots are ended. Compiling lazily, the baseline compiler and a single thread for clean-up gave nothing that beats the noise.
2. **Send only the objects that changed.** Every tick the bot parses all it sees and builds every object anew. The bot could
   keep the rest of the data, which saves most of the parsing. The official API makes new objects each tick, so a bot must
   not be able to tell the difference.

**Rust bots**

1. **The fast path in `serve` (40% of the tick with 50 rooms).** It is off because the history and the clients need
   complete objects. It could run and write out only the rooms that someone follows, and the history once per piece.
2. **P4.** One thread still goes through the objects of each changed room, though only through their `DocFacts`.

**Both**

1. **Let go of the lock between phases.** It does not make a tick shorter, but at full speed API calls wait for seconds.
   Clients could read the published view without the lock.

## What a tick does not do yet

These make a tick look cheaper than on the official server, so keep them in mind with every comparison.

- The fast path of P3 keeps no event log, so `Room.getEventLog()` is empty there. `serve` does not use that path.
- An event log is not saved, so a bot misses that of the last tick before a restart.

The rules are those of the official engine 4.4.4, held to its own answers (`tools/oracle/orders.js`,
`crates/engine/tests/official_orders.rs`). Four things differ from the official server on purpose:

- Terminals need no terminal nodes: every terminal reaches every other, as before engine 4.4.
- A raid can come to any room. The official job passes over rooms that are being worked out at that very moment.
- Deposits appear. In the open source server a missing backslash keeps its job from ever finding a sector, and it never says
  which kind belongs to which highway; here each quarter of a new map has one kind (`crates/engine/src/mapgen.rs`).
- The core of a stronghold tops up its reservation once in about a hundred ticks, also when a player is in the room.

## Measuring

- One JavaScript bot, with every step apart: `krebs bench --world 11x11 --ticks 1500 --bot main.js`.
- Rust bots: `multiroom_bench`, with every phase apart. `multiroom_bench served 50 2000` runs one mode, number of rooms and
  number of ticks. `fast`, `normal` and `served` must end with the same `gcl`; when they do not, `KREBS_BENCH_TRACE=1` prints
  every object of every tick, and the first line that differs is the bug.
- The real server: `krebs serve --config krebs.json --ticks 500` with a tick rate of 0.
- On a busy computer compare CPU time, not the clock, and run old and new in turns. Check that both games end the same.
