// Console helpers that set a scene in a running world (screeps-server-creator's attack servers):
//   scenes.layBases([{ username, base }, ...])  a finished base for an account that has a spawn in the base's room
//   scenes.sendSquad({ room, exit, user, name, members: [{ count, body: [[part, count, boost?], ...] }] })
// `base` is screeps-bot's stage export: { room, gameTime, user, objects, memory, segments? }.
(sandbox) => {
  const { db, env } = sandbox.storage;
  const objects = db['rooms.objects'];
  const scenes = sandbox.scenes = {};
  const help = (f, text) => { f._help = text; return f; };
  const refuse = (text) => { throw new Error(text); };

  /** A new world has these in place; a base keeps them, and only the controller takes the base's state. */
  const SEEDED = ['source', 'mineral', 'controller'];
  /** Every field the engine writes as an absolute tick: on an object, inside a nested one, and on a room. */
  const TICKS = ['ageTime', 'cooldownTime', 'deathTime', 'decayTime', 'deployTime', 'destroyTime', 'downgradeTime', 'landTime',
    'nextDecayTime', 'nextExpandTime', 'nextRegenerationTime', 'nextSpawnTime', 'safeMode', 'safeModeCooldown', 'upgradeBlocked'];
  const NESTED = { memory_move: ['lastMove', 'time'], reservation: ['endTime'], sign: ['time'], spawning: ['spawnTime'] };
  const ROOM_TICKS = ['lastPvpTime', 'nextForceUpdateTime', 'nextNpcMarketOrder', 'powerBankTime'];

  /** The fields of `doc` that hold ticks, `delta` later. A value that is no number (null, a portal's {timestamp}) is no tick. */
  const later = (doc, delta, fields, nested) => {
    const set = {};
    const shift = (from, keys) => {
      const moved = {};
      for (const key of keys) if (from && typeof from[key] === 'number') moved[key] = from[key] + delta;
      return moved;
    };
    Object.assign(set, shift(doc, fields));
    for (const [field, keys] of Object.entries(nested)) {
      const moved = shift(doc[field], keys);
      if (Object.keys(moved).length > 0) set[field] = { ...doc[field], ...moved };
    }
    if (Array.isArray(doc.effects)) set.effects = doc.effects.map((effect) => ({ ...effect, ...shift(effect, ['endTime']) }));
    if (doc.powers) set.powers = Object.fromEntries(Object.entries(doc.powers).map(([id, power]) => [id, { ...power, ...shift(power, ['cooldownTime']) }]));
    return set;
  };

  // The world's clock moves to the first base's tick, and every timer outside the bases by the same distance, so each
  // keeps the ticks it had left. Everything is checked before the first write.
  scenes.layBases = help(async (entries) => {
    if (await env.get(env.keys.MAIN_LOOP_PAUSED) !== '1') refuse('pause the simulation first');
    if (!Array.isArray(entries) || entries.length === 0) refuse('name at least one base');
    const now = Number(await env.get(env.keys.GAMETIME));
    const tick = entries[0].base.gameTime;
    const laid = [];
    for (const { username, base } of entries) {
      if (!base.memory || typeof base.memory !== 'object') refuse(`the base in ${base.room} has no memory`);
      if (base.objects.some((object) => object.room !== base.room) || !base.objects.some((object) => object.type === 'spawn')) refuse(`the base in ${base.room} is not one room with a spawn`);
      if (!Number.isInteger(base.gameTime) || base.gameTime > tick) refuse(`the base in ${base.room} was saved at a later tick than the first base`);
      if (laid.some((other) => other.room === base.room)) refuse(`two bases stand in ${base.room}`);
      const user = await db.users.findOne({ username });
      if (!user) refuse(`there is no player ${username}`);
      const place = await objects.findOne({ room: base.room, type: 'controller' });
      if (!place || place.user !== user._id) refuse(`${username} has no spawn in ${base.room}`);
      const docs = base.objects.map((object) => {
        const doc = { ...object, ...later(object, tick - base.gameTime, TICKS, NESTED) };
        if (doc.user === base.user) doc.user = user._id;
        // Only spawns and extensions are ever switched off; on another structure the field breaks the room history's readers.
        if (doc.type !== 'spawn' && doc.type !== 'extension') { delete doc.off; delete doc._off; }
        return doc;
      });
      const controller = docs.find((doc) => doc.type === 'controller');
      if (!controller) refuse(`the base in ${base.room} has no controller`);
      laid.push({ room: base.room, id: user._id, base, docs, controller });
    }

    const at = (room) => laid.some((entry) => entry.room === room);
    const stays = (doc) => (at(doc.room) ? SEEDED.includes(doc.type) : !(doc.type === 'creep' && laid.some((entry) => entry.id === doc.user)));
    const world = (await objects.find({})).filter(stays);
    const ids = new Set(world.map((doc) => doc._id));
    for (const doc of laid.flatMap((entry) => entry.docs)) {
      if (SEEDED.includes(doc.type) || doc._id === undefined) continue;
      if (ids.has(doc._id)) refuse(`the ${doc.type} ${doc._id} of ${doc.room} is in the world already`);
      ids.add(doc._id);
    }
    // The engine takes these on the first tick it runs, so the base would start with a loss.
    const due = [
      ...laid.map(({ controller }) => ({ doc: controller, from: tick })),
      ...world.filter((doc) => doc.user && doc.user !== '2' && doc.user !== '3' && !at(doc.room)).map((doc) => ({ doc, from: now })),
    ].filter(({ doc, from }) => {
      const end = doc.type === 'controller' ? doc.downgradeTime : doc.type === 'creep' ? doc.ageTime : undefined;
      return typeof end === 'number' && end - 1 <= from;
    });
    if (due.length > 0) refuse(`no time is left for: ${due.map(({ doc }) => `${doc.type} in ${doc.room}`).join(', ')}`);

    await objects.removeWhere({ room: { $in: laid.map((entry) => entry.room) }, type: { $nin: SEEDED } });
    await objects.removeWhere({ user: { $in: laid.map((entry) => entry.id) }, type: 'creep' });
    const move = (collection, docs, fields, nested) => Promise.all(docs.map((doc) => {
      const set = later(doc, tick - now, fields, nested);
      return Object.keys(set).length > 0 ? collection.update({ _id: doc._id }, { $set: set }) : undefined;
    }));
    await move(objects, world.filter((doc) => !(doc.type === 'controller' && at(doc.room))), TICKS, NESTED);
    await move(db.rooms, await db.rooms.find({}), ROOM_TICKS, {});
    for (const { room, id, base, docs, controller } of laid) {
      await objects.insert(docs.filter((doc) => !SEEDED.includes(doc.type)));
      const { _id, type, room: _, x, y, ...state } = controller;
      await objects.update({ room, type: 'controller' }, { $set: state });
      await env.set(env.keys.MEMORY + id, JSON.stringify(base.memory));
      if (base.segments && Object.keys(base.segments).length > 0) await env.hmset(env.keys.MEMORY_SEGMENTS + id, base.segments);
      await db.users.update({ _id: id }, { $set: { rooms: [room] } });
      // The runner loads a player's code again when its timestamp moves.
      await db['users.code'].update({ user: id }, { $set: { timestamp: Date.now() } });
    }
    await env.set(env.keys.GAMETIME, tick);
    return `Laid ${laid.map((entry) => entry.room).join(', ')} at tick ${tick}`;
  }, 'layBases([{username, base}, ...]) - Lay saved bases for players that have a spawn in their rooms, while the simulation is paused');

  const PARTS = ['move', 'work', 'carry', 'attack', 'ranged_attack', 'tough', 'heal', 'claim'];
  const LIFETIME = 1500;
  /** What a creep may share a tile with. */
  const SHARED = ['road', 'container', 'constructionSite', 'energy', 'tombstone', 'ruin'];
  /** The border tile and the one behind it, `along` the side. */
  const SIDES = { top: (i) => [[i, 0], [i, 1]], bottom: (i) => [[i, 49], [i, 48]], left: (i) => [[0, i], [1, i]], right: (i) => [[49, i], [48, i]] };

  // The whole squad is one write, so it enters on one tick: one step inside the border, for a player's creep on the
  // border itself is moved to the next room at once, and as near to the middle of the side as it fits.
  scenes.sendSquad = help(async ({ room, exit, user, name, members }) => {
    if (!Object.hasOwn(SIDES, exit)) refuse('exit is top, right, bottom or left');
    if (typeof name !== 'string' || name === '') refuse('the squad needs a name');
    if (!await db.users.findOne({ _id: user })) refuse(`there is no player ${user}`);
    const bodies = members.flatMap(({ count, body }) => Array.from({ length: count }, () => body.flatMap(([type, parts, boost]) => {
      if (!PARTS.includes(type)) refuse(`${type} is not a body part`);
      return Array.from({ length: parts }, () => ({ type, hits: 100, ...(boost ? { boost } : {}) }));
    })));
    if (bodies.length === 0 || bodies.some((body) => body.length === 0 || body.length > 50)) refuse('a squad has creeps of 1 to 50 parts');
    const land = await db['rooms.terrain'].findOne({ room });
    if (!land) refuse(`there is no room ${room}`);
    const taken = new Set((await objects.find({ room })).filter((object) => !SHARED.includes(object.type)).map((object) => `${object.x},${object.y}`));
    const open = ([x, y]) => (Number(land.terrain[y * 50 + x]) & 1) === 0;
    const free = Array.from({ length: 48 }, (_, i) => i + 1).filter((i) => {
      const [border, inside] = SIDES[exit](i);
      return open(border) && open(inside) && !taken.has(inside.join());
    });
    if (free.length < bodies.length) refuse(`the ${exit} side of ${room} has room for ${free.length} creeps, not ${bodies.length}`);
    const middle = (free[0] + free[free.length - 1]) / 2;
    free.sort((a, b) => Math.abs(a - middle) - Math.abs(b - middle) || a - b);
    const now = Number(await env.get(env.keys.GAMETIME));
    await objects.insert(bodies.map((body, index) => {
      const [x, y] = SIDES[exit](free[index])[1];
      return {
        type: 'creep', user, name: `${name}_${index}`, body, hits: body.length * 100, hitsMax: body.length * 100, x, y, room, ageTime: now + LIFETIME, fatigue: 0, spawning: false,
        store: {}, storeCapacity: 0, storeCapacityResource: {}, notifyWhenAttacked: false, actionLog: {},
      };
    }));
    return `${bodies.length} creeps entered ${room} at tick ${now}`;
  }, 'sendSquad({room, exit, user, name, members}) - Let a squad of finished creeps enter a room from one side');
}
