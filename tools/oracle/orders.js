#!/usr/bin/env node
// Runs every scenario of `order-scenarios.js` through the unmodified official processors
// (`engine/src/processor.js` and `engine/src/processor/global.js`) on an in-memory driver, and
// writes what each tick leaves behind. `crates/engine/tests/official_orders.rs` holds Krebs to it.
//
//   SCREEPS_ROOT=/path/to/node_modules/@screeps node tools/oracle/orders.js [out.json]
'use strict';

const fs = require('fs');
const path = require('path');
const Module = require('module');

const root = process.env.SCREEPS_ROOT;
if (!root || !fs.existsSync(root)) {
    console.error('SCREEPS_ROOT must point to the @screeps directory.');
    process.exit(1);
}
const out = process.argv[2] || path.resolve(__dirname, '../../crates/engine/tests/fixtures/orders.json');

// The server's clock runs with the tick, as Krebs's does.
const EPOCH = 1700000000000;
let gameTime = 0;
Date.now = () => EPOCH + gameTime * 1000;
const RealDate = Date;
global.Date = class extends RealDate {
    constructor(...args) { super(...(args.length ? args : [RealDate.now()])); }
    static now() { return RealDate.now(); }
};
Math.random = () => 0.5;

const constants = require(path.join(root, 'common/lib/constants'));
const clone = v => JSON.parse(JSON.stringify(v));

// ---- in-memory database behind the official `driver/lib/bulk.js` ----
let db = {};
let created = 0;
function applyBulk(collection, ops) {
    const rows = db[collection] = db[collection] || [];
    const at = id => rows.findIndex(r => String(r._id) === String(id));
    for (const op of ops) {
        if (op.op === 'insert') {
            const row = clone(op.data);
            if (!row._id) row._id = 'new' + (++created);
            rows.push(row);
        } else if (op.op === 'remove') {
            if (at(op.id) >= 0) rows.splice(at(op.id), 1);
        } else {
            const row = rows[at(op.id)];
            if (!row) continue;
            const { $set = {}, $inc = {} } = op.update;
            for (const k in $set) {
                if ($set[k] === undefined) delete row[k]; else row[k] = clone($set[k]);
            }
            for (const k in $inc) {
                const parts = k.split('.');
                const last = parts.pop();
                const holder = parts.reduce((o, p) => (o[p] = o[p] || {}), row);
                holder[last] = (holder[last] || 0) + $inc[k];
            }
        }
    }
    return Promise.resolve({});
}
const storage = { db: new Proxy({}, { get: (_, collection) => ({ bulk: ops => applyBulk(collection, ops) }) }) };
const load = Module._load;
Module._load = function (request, ...rest) {
    return request === '@screeps/common' ? { storage } : load.call(this, request, ...rest);
};
const bulk = require(path.join(root, 'driver/lib/bulk.js'));
const pathFinder = require(path.join(root, 'driver/lib/path-finder.js'));
const native = require(path.join(root, 'driver/native/build/Release/native.node'));

// ---- the driver the official engine asks for ----
let events = {};
let waiting = null, finished = null, room = null, intents = null;
const byId = rows => Object.fromEntries(clone(rows).map(r => [r._id, r]));
const nothing = () => Promise.resolve();
const driver = {
    constants,
    config: { emit() {}, historyChunkSize: 1e9 },
    connect: nothing,
    queue: {
        create: () => Promise.resolve({
            fetch: () => new Promise(resolve => { waiting = resolve; }),
            markDone: () => { finished(); return nothing(); },
        }),
    },
    pathFinder: pathFinder.create(native),
    strongholds: require(path.join(root, 'common/lib/strongholds')),
    history: { upload: nothing, saveTick: nothing },
    getRoomStatsUpdater: () => ({ inc() {} }),
    getWorldSize: () => 21,
    getRoomIntents: async name => {
        const users = {};
        for (const [user, given] of Object.entries(intents)) {
            const objects = {};
            const here = new Set(db['rooms.objects'].filter(o => o.room === name).map(o => o._id));
            if (given.room && given.room[name]) objects.room = clone(given.room[name]);
            // In the order of the bot, which the real driver keeps.
            for (const [id, orders] of Object.entries(given.objects || {})) {
                if (here.has(id)) objects[id] = clone(orders);
            }
            users[user] = { objects };
        }
        return { users };
    },
    clearRoomIntents: nothing,
    getRoomObjects: async name => ({ objects: byId(db['rooms.objects'].filter(o => o.room === name)), users: byId(db.users) }),
    getRoomTerrain: async name => ({ t: { terrain: terrain[name] } }),
    getGameTime: async () => gameTime,
    getRoomInfo: async name => ({ _id: name }),
    getRoomFlags: async () => [],
    mapViewSave: nothing,
    saveRoomEventLog: async (name, log) => { events[name] = log; },
    activateRoom() {}, saveRoomInfo: nothing, roomsStatsSave() {},
    sendNotification() {},
    addRoomToUser() {}, removeRoomFromUser() {},
    clearGlobalIntents: nothing, clearMarketIntents: nothing,
    getInterRoom: async () => [
        gameTime,
        clone(db['rooms.objects'].filter(o => ['creep', 'powerCreep'].includes(o.type) && o.interRoom)),
        Object.fromEntries(Object.keys(terrain).map(r => [r, {}])),
        clone(db['rooms.objects'].filter(o => ['terminal', 'powerSpawn', 'powerCreep'].includes(o.type))),
        {
            users: clone(db.users),
            orders: clone(db['market.orders']),
            userPowerCreeps: clone(db['users.power_creeps']),
            userIntents: Object.entries(intents).filter(([, i]) => i.global).map(([user, i]) => ({ user, intents: clone(i.global) })),
            shardName: '',
        },
    ],
};
const collections = {
    bulkObjectsWrite: 'rooms.objects', bulkFlagsWrite: 'rooms.flags', bulkUsersWrite: 'users', bulkRoomsWrite: 'rooms',
    bulkTransactionsWrite: 'transactions', bulkMarketOrders: 'market.orders', bulkMarketIntershardOrders: 'market.orders',
    bulkUsersMoney: 'users.money', bulkUsersResources: 'users.resources', bulkUsersPowerCreeps: 'users.power_creeps',
};
for (const [name, collection] of Object.entries(collections)) driver[name] = () => bulk(collection);

const driverFile = path.join(root, 'krebs-oracle-driver.js');
require.cache[driverFile] = Object.assign(new Module(driverFile), { filename: driverFile, loaded: true, exports: driver });
const resolve = Module._resolveFilename;
Module._resolveFilename = function (request, ...rest) {
    return request === driverFile ? driverFile : resolve.call(this, request, ...rest);
};
process.env.DRIVER_MODULE = driverFile;

// Since 4.4.0 the official engine grows terminal nodes, and only terminals that they connect can trade. A world here has
// none, as on a private server without the season's mod: every terminal reaches every other.
const network = path.join(root, 'engine/src/terminal-network.js');
if (fs.existsSync(network)) {
    require(network).isConnected = () => true;
    const respawn = path.join(root, 'engine/src/processor/intents/terminal-nodes/respawn.js');
    require.cache[respawn] = Object.assign(new Module(respawn), { filename: respawn, loaded: true, exports() {} });
}

const problems = [];
const print = console.log;
console.log = (...args) => { if (String(args[0]).startsWith('Error')) problems.push(args.join(' ')); };
console.error = (...args) => problems.push(args.join(' '));

let terrain = {};
require(path.join(root, 'engine/src/processor.js'));
const runGlobal = require(path.join(root, 'engine/src/processor/global.js'));

/** What Krebs is compared on: no empty fields, no internal ones, and no ids the server made up. */
function clean(v) {
    if (Array.isArray(v)) return v.map(clean);
    if (v === null || typeof v !== 'object') return v;
    const o = {};
    for (const [k, x] of Object.entries(v)) {
        if (x === null || x === undefined || (k[0] === '_' && k !== '_id')) continue;
        o[k] = k === '_id' && /^new\d+$/.test(x) ? '*' : clean(x);
    }
    return o;
}

async function play(scenario, given) {
    gameTime = scenario.time;
    terrain = scenario.terrain;
    pathFinder.init(native, Object.entries(terrain).map(([room, digits]) => ({ room, terrain: digits })));
    db = {
        'rooms.objects': clone(scenario.objects), users: clone(scenario.users),
        'market.orders': clone(scenario.orders), 'users.power_creeps': clone(scenario.powerCreeps), transactions: [],
    };
    const expected = [];
    for (let i = 0; i < scenario.ticks; i++) {
        intents = i < (scenario.repeat || 1) ? given : {};
        events = {};
        for (const name of Object.keys(terrain).sort()) {
            while (!waiting) await new Promise(r => setTimeout(r, 0));
            const go = waiting;
            waiting = null;
            await new Promise(r => { finished = r; go(name); });
        }
        await runGlobal();
        gameTime++;
        expected.push(clean({
            objects: db['rooms.objects'],
            users: db.users.map(u => ({ _id: u._id, gcl: u.gcl, power: u.power, money: u.money, resources: u.resources })),
            orders: db['market.orders'], powerCreeps: db['users.power_creeps'], transactions: db.transactions,
            // An id that was made up says nothing, and an empty log is no log.
            events: Object.fromEntries(Object.entries(events).filter(([, log]) => log.length)),
        }));
    }
    if (problems.length) throw new Error(`${scenario.name}: ${problems.join('\n')}`);
    return expected;
}

async function run(scenario) {
    const expected = await play(scenario, scenario.intents);
    const idle = await play(scenario, {});
    // Only the tiles that are not plain are worth writing down.
    const terrain = {};
    for (const [name, digits] of Object.entries(scenario.terrain)) {
        terrain[name] = [...digits].flatMap((d, i) => d === '0' ? [] : [[i % 50, Math.floor(i / 50), +d]]);
    }
    return Object.assign({}, scenario, { terrain, acts: JSON.stringify(expected) !== JSON.stringify(idle), expected });
}

(async () => {
    const lines = [];
    for (const scenario of require('./order-scenarios')) lines.push(JSON.stringify(await run(scenario)));
    fs.mkdirSync(path.dirname(out), { recursive: true });
    fs.writeFileSync(out, '[\n' + lines.join(',\n') + '\n]\n');
    print(`${lines.length} scenarios -> ${out}`);
    process.exit(0);
})().catch(e => { print(e.stack || e); process.exit(1); });
