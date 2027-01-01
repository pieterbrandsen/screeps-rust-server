#!/usr/bin/env node
// Bundles the official Screeps JS Game API from $SCREEPS_ROOT into a single
// self-contained file for krebs-rs's embedded V8 runtime.
// Usage: SCREEPS_ROOT=/path/to/@screeps node tools/bundle-api.js [out.js]
'use strict';

const crypto = require('crypto');
const fs = require('fs');
const path = require('path');

const screepsRoot = process.env.SCREEPS_ROOT;
if (!screepsRoot || !fs.existsSync(screepsRoot)) {
    console.error('ERROR: SCREEPS_ROOT must point to the @screeps directory (containing engine, common, driver, pathfinding).');
    process.exit(1);
}

const outFile = process.argv[2] || path.resolve(__dirname, '../crates/runtime/js/api_bundle.js');
fs.mkdirSync(path.dirname(outFile), { recursive: true });

const mods = {};
function addMod(id, filePath) {
    if (!fs.existsSync(filePath)) {
        throw new Error(`Missing module file for ${id}: ${filePath}`);
    }
    mods[id] = fs.readFileSync(filePath, 'utf8');
}

// 1. lodash 3.10.1 (nested inside @screeps/engine or sibling)
const nestedLodash = path.join(screepsRoot, 'engine/node_modules/lodash/index.js');
const siblingLodash = path.join(screepsRoot, '..', 'lodash/index.js');
addMod('lodash', fs.existsSync(nestedLodash) ? nestedLodash : siblingLodash);

// 2. Constants, utils, heap, pathfinding, mapgrid
const heapCandidates = [
    path.join(screepsRoot, 'pathfinding/node_modules/heap/lib/heap.js'),
    path.join(screepsRoot, '..', 'heap/lib/heap.js'),
];
addMod('heap', heapCandidates.find(p => fs.existsSync(p)) || heapCandidates[0]);
addMod('@screeps/common/lib/constants', path.join(screepsRoot, 'common/lib/constants.js'));
addMod('@screeps/engine/src/utils', path.join(screepsRoot, 'engine/src/utils.js'));
// J10: memoize roomNameToXY / getRoomNameFromXY without altering observable behavior.
// FastJs: avoid per-instance Object.defineProperty/eval closures when __krebs_fast_js is enabled.
mods['@screeps/engine/src/utils'] += `
(function() {
    var _origToXY = exports.roomNameToXY;
    var _xyCache = Object.create(null);
    exports.roomNameToXY = function(name) {
        var hit = _xyCache[name];
        if (hit) return [hit[0], hit[1]];
        var res = _origToXY(name);
        _xyCache[name] = res;
        return [res[0], res[1]];
    };
    var _origDefProps = exports.defineGameObjectProperties;
    exports.defineGameObjectProperties = function(obj, dataFn, properties, opts) {
        if (!globalThis.__krebs_fast_js || !obj || !obj.id) {
            return _origDefProps(obj, dataFn, properties, opts);
        }
        var raw;
        try {
            raw = dataFn(obj.id);
        } catch (_) {
            return _origDefProps(obj, dataFn, properties, opts);
        }
        if (!raw) {
            return _origDefProps(obj, dataFn, properties, opts);
        }
        for (var name in properties) {
            obj[name] = properties[name](raw, obj.id);
        }
        obj.toJSON = function() {
            var result = {};
            for (var i in this) {
                if (i[0] == '_' || i === 'toJSON' || i === 'toString') continue;
                result[i] = this[i];
            }
            return result;
        };
    };
})();
`;
addMod('@screeps/pathfinding', path.join(screepsRoot, 'pathfinding/src/PathFinding.js'));
function addPfDir(dir, prefix) {
    if (!fs.existsSync(dir)) throw new Error(`Missing folder: ${dir}`);
    for (const ent of fs.readdirSync(dir, { withFileTypes: true })) {
        const full = path.join(dir, ent.name);
        if (ent.isDirectory()) addPfDir(full, prefix + '/' + ent.name);
        else if (ent.name.endsWith('.js')) addMod(prefix + '/' + ent.name.slice(0, -3), full);
    }
}
addPfDir(path.join(screepsRoot, 'pathfinding/src/core'), '@screeps/pathfinding/core');
addPfDir(path.join(screepsRoot, 'pathfinding/src/finders'), '@screeps/pathfinding/finders');
addMod('@screeps/driver/lib/runtime/mapgrid', path.join(screepsRoot, 'driver/lib/runtime/mapgrid.js'));

// 3. All @screeps/engine/src/game/*.js files
const gameDir = path.join(screepsRoot, 'engine/src/game');
for (const f of fs.readdirSync(gameDir).filter(x => x.endsWith('.js')).sort()) {
    const id = '@screeps/engine/src/game/' + f.slice(0, -3);
    addMod(id, path.join(gameDir, f));
}
// Changes official code, and refuses when that code is no longer what the change was made for.
function patch(id, changes) {
    for (const [from, to] of changes) {
        const parts = mods[id].split(from);
        if (parts.length !== 2) throw new Error(`${id} has ${parts.length - 1} times: ${from}`);
        mods[id] = parts.join(to);
    }
}
// J9: hoist constants copy out of per-tick makeGameObject (installed once onto globalThis at boot).
if (mods['@screeps/engine/src/game/game']) {
    mods['@screeps/engine/src/game/game'] = mods['@screeps/engine/src/game/game']
        .replace(
            '_.extend(globals, jsonParse(jsonStringify(C)));',
            'if (!globals.__krebs_consts_installed) { _.extend(globals, jsonParse(jsonStringify(C))); globals.__krebs_consts_installed = true; }'
        );
}
// The same, from one text to the end of another. `hash` is of what the official code has there.
function replacePart(id, start, end, hash, text) {
    const from = mods[id].indexOf(start);
    const to = mods[id].indexOf(end, from) + end.length;
    const found = mods[id].slice(from, to);
    const is = crypto.createHash('sha256').update(found.replace(/\r/g, '')).digest('hex').slice(0, 16);
    if (from < 0 || to < end.length || is !== hash) throw new Error(`${id} has another part (${is}) at: ${start}`);
    mods[id] = mods[id].slice(0, from) + text + mods[id].slice(to);
}

// The official code writes every object into ten lists, some of which nothing reads, and looks it up again for each. Here
// it is written into those that most bots need. What stands in a room or on a tile is listed at the first look, for one
// type of object in all rooms. Such a look gives what it always gave: nothing changes or moves these objects in a tick.
const LOOKS = {
    creep: 'creeps', energy: 'energy', resource: 'energy', source: 'sources', mineral: 'minerals', deposit: 'deposits',
    structure: 'structures', flag: 'flags', constructionSite: 'constructionSites', tombstone: 'tombstones', ruin: 'ruins',
    nuke: 'nukes', powerCreep: 'powerCreeps',
};
const looksClass = (name, list) => `class ${name} {
        #room;
        constructor(room) { this.#room = room; }
${Object.entries(LOOKS).map(([type, kind]) => `        get ${type}() { return ${list}(this.#room, '${kind}'); }`).join('\n')}
    }`;
// Which objects a search finds is asked in the loop below, so nothing asks these any more.
replacePart('@screeps/engine/src/game/game', '    var findCacheFn = {', '\n    };', 'f1243e3ed0c74c58', '    const findCacheFn = {};');
replacePart('@screeps/engine/src/game/game', '    function addObjectToFindCache(', '\n    function makeGameObject (', '26de1783ad5f0418', `    // One array of 2,500 tiles for each room and type is enough for all ticks, when the filled tiles are emptied.
    const tileArrays = [], filled = [], noTiles = [], nothing = objectCreate(null);
    const keysOf = Object.keys; // a bot can replace it
    let taken = 0, fills = 0;

    function tileArray() {
        return tileArrays[taken++] || (tileArrays[taken - 1] = new Array(2500));
    }

    function fillTile(spatial, index, object) {
        filled[fills++] = spatial;
        filled[fills++] = index;
        spatial[index] = [ object ];
    }

    function emptyTileArrays() {
        for (let i = 0; i < fills; i += 2) filled[i][filled[i + 1]] = undefined;
        tileArrays.length = taken; // what the last tick did not need is let go
        filled.length = taken = fills = 0;
    }

    // In the order of the objects, which decides in which order a look gives them.
    function eachOfKind(register, kind, visit) {
        const objects = register[kind], raws = register.raws;
        // The player's own power creeps come first in their list, also those that are in no room.
        const ids = keysOf(kind === 'powerCreeps' ? raws : objects);
        for (let i = 0; i < ids.length; i++) {
            const id = ids[i], object = objects[id];
            if (object && !raws[id].temp) visit(object, raws[id], id);
        }
    }

    function idsIn(room, kind) {
        if (kind === 'flags') return room.flags;
        const {register} = room;
        let rooms = register.idsOf[kind];
        if (!rooms) {
            rooms = objectCreate(null);
            eachOfKind(register, kind, (object, raw, id) => { (rooms[raw.room] || (rooms[raw.room] = objectCreate(null)))[id] = object; });
            register.idsOf[kind] = rooms; // last: a bot can catch that its stack was full halfway, and look again
        }
        return rooms[room.name] || nothing;
    }

    function tilesIn(room, kind) {
        if (kind === 'flags') return room.spatial.flags;
        const {register} = room;
        let rooms = register.tilesOf[kind];
        if (!rooms) {
            rooms = objectCreate(null);
            eachOfKind(register, kind, (object, raw) => {
                const tiles = rooms[raw.room] || (rooms[raw.room] = tileArray());
                const index = raw.x * 50 + raw.y;
                if (tiles[index] === undefined) fillTile(tiles, index, object); else tiles[index].push(object);
            });
            register.tilesOf[kind] = rooms;
        }
        return rooms[room.name] || noTiles;
    }

    ${looksClass('IdsByLook', 'idsIn')}

    ${looksClass('TilesByLook', 'tilesIn')}

    function makeRoomRegister(register, name) {
        const room = { register, name, flags: {}, spatial: { flags: tileArray() } };
        room.ids = new IdsByLook(room);
        room.tiles = new TilesByLook(room);
        return room;
    }

    // Everything in sight by room, made when the first of these is asked for.
    function sortByRoom(register) {
        const objects = {}, keys = {}, raws = register.raws;
        const ids = keysOf(raws);
        for (let i = 0; i < ids.length; i++) {
            const id = ids[i], raw = raws[id], {room} = raw;
            if (raw.temp) continue;
            if (!objects[room]) {
                objects[room] = {};
                keys[room] = [];
            }
            objects[room][id] = raw;
            keys[room].push(id);
        }
        register.sortedKeys = keys;
        register.sortedObjects = objects;
    }

    // The lists that Room.find gives, by their place in the lists of one room.
    const FINDS = [C.FIND_CREEPS, C.FIND_MY_CREEPS, C.FIND_HOSTILE_CREEPS, C.FIND_STRUCTURES, C.FIND_MY_STRUCTURES,
        C.FIND_HOSTILE_STRUCTURES, C.FIND_SOURCES, C.FIND_SOURCES_ACTIVE, C.FIND_CONSTRUCTION_SITES,
        C.FIND_MY_CONSTRUCTION_SITES, C.FIND_HOSTILE_CONSTRUCTION_SITES, C.FIND_DROPPED_RESOURCES, C.FIND_TOMBSTONES,
        C.FIND_RUINS, C.FIND_MINERALS, C.FIND_DEPOSITS, C.FIND_NUKES, C.FIND_MY_SPAWNS, C.FIND_HOSTILE_SPAWNS,
        C.FIND_POWER_CREEPS, C.FIND_MY_POWER_CREEPS, C.FIND_HOSTILE_POWER_CREEPS];
    const [CREEPS, MY_CREEPS, HOSTILE_CREEPS, STRUCTURES, MY_STRUCTURES, HOSTILE_STRUCTURES, SOURCES, SOURCES_ACTIVE, SITES,
        MY_SITES, HOSTILE_SITES, DROPPED, TOMBSTONES, RUINS, MINERALS, DEPOSITS, NUKES, MY_SPAWNS, HOSTILE_SPAWNS,
        POWER_CREEPS, MY_POWER_CREEPS, HOSTILE_POWER_CREEPS] = FINDS.keys();

    function addFound(register, found, find, room, object) {
        const list = found[find];
        if (list) {
            list.push(object);
            return;
        }
        const type = FINDS[find];
        (register.findCache[type] || (register.findCache[type] = {}))[room] = found[find] = [ object ];
    }

    function makeGameObject (`);
patch('@screeps/engine/src/game/game', [
    ['spatial[index] = [ flag ];', 'fillTile(spatial, index, flag);'],
    ['        var customObjectsInfo = {};', '        emptyTileArrays();\n        var customObjectsInfo = {};'],
    ['            roomEventLogCache: {},', `            roomEventLogCache: {},
            raws: runtimeData.roomObjects,
            idsOf: objectCreate(null),
            tilesOf: objectCreate(null),
            get objectsByRoom() {
                if (!this.sortedObjects) sortByRoom(this);
                return this.sortedObjects;
            },
            get objectsByRoomKeys() {
                if (!this.sortedKeys) sortByRoom(this);
                return this.sortedKeys;
            },`],
]);
replacePart('@screeps/engine/src/game/game', '        register.objectsByRoom = {};', 'populateRegister(register.byRoom[i], true);\n        }', '6caa248c0f80d11c',
    `        for (var i in runtimeData.rooms) {
            register.byRoom[i] = makeRoomRegister(register, i);
        }`);
// Nothing here makes objects of a type of its own (`customObjectPrototypes`), so those lines are gone. A getter keeps its
// answer on the object, where a bot can see it, so each is asked in the official order and only when it was asked there.
replacePart('@screeps/engine/src/game/game', "        var c = {};", "\n        }\n\n        runtimeData.flags.forEach(", '1a45942a3e3296c3',
    `        for(var i in runtimeData.userPowerCreeps) {
            register.powerCreeps[i] = new globals.PowerCreep(i);
            game.powerCreeps[register.powerCreeps[i].name] = register.powerCreeps[i];
        }

        const {_objects, creeps, structures} = register;
        const {Creep, OwnedStructure, ConstructionSite} = globals;
        const userId = runtimeData.user._id;
        const foundIn = objectCreate(null);

        for (const i in runtimeData.roomObjects) {
            const raw = runtimeData.roomObjects[i];
            if (raw.temp) {
                continue;
            }
            const {type, room} = raw;
            const found = foundIn[room] || (foundIn[room] = new Array(FINDS.length).fill(undefined));
            const own = raw.user === userId;
            const Structure = structureTypes[type];

            if (Structure) {
                const object = _objects[i] = structures[i] = new Structure(i);
                if (own && object instanceof OwnedStructure) {
                    game.structures[i] = object;
                }
                addFound(register, found, STRUCTURES, room, object);
                const my = object.my;
                if (my === true) {
                    addFound(register, found, MY_STRUCTURES, room, object);
                } else if (my === false && object.owner) {
                    addFound(register, found, HOSTILE_STRUCTURES, room, object);
                }
                if (type === 'spawn') {
                    register.spawns[i] = object;
                    if (own) {
                        game.spawns[object.name] = object;
                    }
                    if (my === true) {
                        addFound(register, found, MY_SPAWNS, room, object);
                    } else if (my === false) {
                        addFound(register, found, HOSTILE_SPAWNS, room, object);
                    }
                }
                if (own && !raw.off && (type === 'extension' || type === 'spawn')) {
                    register.rooms[room].energyAvailable += raw.store.energy;
                    register.rooms[room].energyCapacityAvailable += raw.storeCapacityResource.energy;
                }
                continue;
            }

            switch (type) {
                case 'creep': {
                    const object = _objects[i] = creeps[i] = new Creep(i);
                    if (own) {
                        const name = object.name;
                        if (game.creeps[name]) {
                            object.suicide();
                        } else {
                            game.creeps[name] = object;
                        }
                    }
                    if (!object.spawning) {
                        addFound(register, found, CREEPS, room, object);
                        addFound(register, found, object.my ? MY_CREEPS : HOSTILE_CREEPS, room, object);
                    }
                    break;
                }
                case 'powerCreep': {
                    const object = _objects[i] = register.powerCreeps[i] || (register.powerCreeps[i] = new globals.PowerCreep(i));
                    addFound(register, found, POWER_CREEPS, room, object);
                    addFound(register, found, object.my ? MY_POWER_CREEPS : HOSTILE_POWER_CREEPS, room, object);
                    break;
                }
                case 'constructionSite': {
                    const object = _objects[i] = register.constructionSites[i] = new ConstructionSite(i);
                    if (own) {
                        game.constructionSites[i] = object;
                        if (!register.byRoom[room]) {
                            register.byRoom[room] = makeRoomRegister(register, room);
                        }
                    }
                    if (runtimeData.rooms[room]) {
                        addFound(register, found, SITES, room, object);
                        const my = object.my;
                        if (my) {
                            addFound(register, found, MY_SITES, room, object);
                        } else if (my === false) {
                            addFound(register, found, HOSTILE_SITES, room, object);
                        }
                    }
                    break;
                }
                case 'source': {
                    const object = _objects[i] = register.sources[i] = new globals.Source(i);
                    addFound(register, found, SOURCES, room, object);
                    if (object.energy > 0) {
                        addFound(register, found, SOURCES_ACTIVE, room, object);
                    }
                    break;
                }
                case 'energy':
                    addFound(register, found, DROPPED, room, _objects[i] = register.energy[i] = new globals.Energy(i));
                    break;
                case 'tombstone':
                    addFound(register, found, TOMBSTONES, room, _objects[i] = register.tombstones[i] = new globals.Tombstone(i));
                    break;
                case 'ruin':
                    addFound(register, found, RUINS, room, _objects[i] = register.ruins[i] = new globals.Ruin(i));
                    break;
                case 'mineral':
                    addFound(register, found, MINERALS, room, _objects[i] = register.minerals[i] = new globals.Mineral(i));
                    break;
                case 'deposit':
                    addFound(register, found, DEPOSITS, room, _objects[i] = register.deposits[i] = new globals.Deposit(i));
                    break;
                case 'nuke':
                    addFound(register, found, NUKES, room, _objects[i] = register.nukes[i] = new globals.Nuke(i));
                    break;
            }
        }

        runtimeData.flags.forEach(`);
replacePart('@screeps/engine/src/game/rooms', '            lookTypeRegisters: {', 'powerCreep: register.byRoom[id].spatial.powerCreeps\n            }', '58293efce910b6f3',
    `            lookTypeRegisters: register.byRoom[id].ids,
            lookTypeSpatialRegisters: register.byRoom[id].tiles`);
// A bot makes thousands of positions in a tick, in few rooms, so the number of a room is worked out once.
patch('@screeps/engine/src/game/rooms', [
    ['    let RoomPosition = register.wrapFn(function RoomPosition(xx, yy, roomName) {', `    const packedRooms = Object.create(null);
    let RoomPosition = register.wrapFn(function RoomPosition(xx, yy, roomName) {
        const packedRoom = typeof roomName === 'string' ? packedRooms[roomName] : undefined;
        if (packedRoom !== undefined && xx >= 0 && xx <= 49 && yy >= 0 && yy <= 49) {
            Object.defineProperty(this, '__packedPos', {
                enumerable: false,
                value: packedRoom | xx << 8 | yy,
                writable: true,
            });
            return;
        }`],
    ['            throw new Error(\'Invalid arguments in RoomPosition constructor\');\n        }', `            throw new Error('Invalid arguments in RoomPosition constructor');
        }
        if (typeof roomName === 'string') packedRooms[roomName] = xy[0] << 24 | xy[1] << 16;`],
]);
// The list of rooms only ever answers whether a room is in it, so one list does for all ticks.
patch('@screeps/engine/src/game/map', [
    ['exports.makeMap = function(', 'let roomsText, roomsList;\nexports.makeMap = function('],
    ['const accessibleRooms = JSON.parse(runtimeData.accessibleRooms);', `if (roomsText !== runtimeData.accessibleRooms) {
        roomsList = JSON.parse(runtimeData.accessibleRooms);
        roomsText = runtimeData.accessibleRooms;
    }
    const accessibleRooms = roomsList;`],
]);
// What engine 4.4 changed for players, in the files of 4.3.2. Its terminal nodes are left out: a world here has none, so every
// terminal reaches every other.
patch('@screeps/engine/src/game/market', [
    ['utils.calcRoomsDistance(roomName1, roomName2, true)', 'utils.calcRoomsDistance(roomName1, roomName2)'],
]);
patch('@screeps/engine/src/game/structures', [
    ['utils.calcRoomsDistance(data(this.id).room, targetRoomName, true)', 'utils.calcRoomsDistance(data(this.id).room, targetRoomName)'],
    ["        intents.pushByName('room', 'destroyStructure', {", `        const structure = data(this.id);
        if(!C.CONSTRUCTION_COST[structure.type] ||
            (structure.type == C.STRUCTURE_WALL && structure.decayTime && !structure.user)) {
            return C.ERR_INVALID_TARGET;
        }

        intents.pushByName('room', 'destroyStructure', {`],
    ['!(target instanceof globals.Structure) && !(target instanceof globals.StructureSpawn)) {',
        '!(target instanceof globals.Structure) && !(target instanceof globals.StructureSpawn) ||\n            !C.CONSTRUCTION_COST[target.structureType]) {'],
]);
patch('@screeps/engine/src/game/creeps', [
    ['!(target instanceof globals.Structure) && !(target instanceof globals.StructureSpawn)) {\n            register.assertTargetObject(target);\n            return C.ERR_INVALID_TARGET;\n        }\n        if(!this.pos.inRangeTo(target, 3)',
        '!(target instanceof globals.Structure) && !(target instanceof globals.StructureSpawn) ||\n            !C.CONSTRUCTION_COST[target.structureType]) {\n            register.assertTargetObject(target);\n            return C.ERR_INVALID_TARGET;\n        }\n        if(!this.pos.inRangeTo(target, 3)'],
]);
patch('@screeps/engine/src/game/map', [
    ['        getRoomLinearDistance(roomName1, roomName2, continuous) {\n', `        getRoomLinearDistance(roomName1, roomName2, continuous) {
            if(continuous) {
                register.deprecated('Parameter \`continuous\` of \`Game.map.getRoomLinearDistance\` is deprecated and will be removed. No game mechanic uses the wrapped distance; terminal transfer costs use the distance without it.');
            }
`],
    ['            return driver.getWorldSize();\n        },\n', `            return driver.getWorldSize();
        },

        hasTerminalConnection(roomName1, roomName2) {
            return [roomName1, roomName2].every(name => /^[WE]\\d+[NS]\\d+$/.test(name));
        },
`],
]);
patch('@screeps/engine/src/game/path-finder', [
    ['`PathFinder.use` is considered deprecated and will be removed soon.', '`PathFinder.use` is deprecated and has no effect. The legacy pathfinder has been removed.'],
    ['                register._useNewPathFinder = !!isActive;\n', ''],
]);
if (mods['@screeps/engine/src/game/console']) {
    mods['@screeps/engine/src/game/console'] = mods['@screeps/engine/src/game/console'].replace(
        'addVisual: {\n            value: sandboxedFunctionWrapper(function(roomName, data) {',
        'addVisual: {\n            value: sandboxedFunctionWrapper(function(roomName, data) {\n                if (globalThis.__krebs_skip_visuals) return;'
    );
}

// 4. Minimal host shims for `util` and `~runtime-driver`
mods['util'] = `
exports.inspect = function(v) { return String(v); };
exports.format = function() {
    var args = Array.prototype.slice.call(arguments);
    return args.map(function(a) { return a && a.toString ? a.toString() : String(a); }).join(' ');
};
`;

mods['~runtime-driver'] = `
'use strict';
const C = require('@screeps/common/lib/constants');
const _ = require('lodash');
const K_WORLD_SIZE = 255;

function parseRoomName(roomName) {
    const room = /^([WE])([0-9]+)([NS])([0-9]+)$/.exec(roomName);
    if (!room) throw new Error('Invalid room name');
    const rx = (K_WORLD_SIZE >> 1) + (room[1] === 'W' ? -Number(room[2]) : Number(room[2]) + 1);
    const ry = (K_WORLD_SIZE >> 1) + (room[3] === 'N' ? -Number(room[4]) : Number(room[4]) + 1);
    if (!(rx >= 0 && rx <= K_WORLD_SIZE && ry >= 0 && ry <= K_WORLD_SIZE)) throw new Error('Invalid room name');
    return { xx: rx, yy: ry };
}
function generateRoomName(xx, yy) {
    return (xx <= (K_WORLD_SIZE >> 1) ? 'W' + ((K_WORLD_SIZE >> 1) - xx) : 'E' + (xx - (K_WORLD_SIZE >> 1) - 1)) +
           (yy <= (K_WORLD_SIZE >> 1) ? 'N' + ((K_WORLD_SIZE >> 1) - yy) : 'S' + (yy - (K_WORLD_SIZE >> 1) - 1));
}
function toWorldPosition(rp) {
    const xx = rp.x | 0, yy = rp.y | 0;
    if (!(xx >= 0 && xx < 50 && yy >= 0 && yy < 50)) throw new Error('Invalid room position');
    const offset = parseRoomName(rp.roomName);
    return { xx: xx + offset.xx * 50, yy: yy + offset.yy * 50 };
}

let pfGlobals = null;
const pathFinder = {
    make(globals) { pfGlobals = globals; },
    search(origin, goal, options) {
        options = options || {};
        const plainCost = Math.min(254, Math.max(1, (options.plainCost | 0) || 1));
        const swampCost = Math.min(254, Math.max(1, (options.swampCost | 0) || 5));
        const heuristicWeight = Math.min(9, Math.max(1, options.heuristicWeight || 1.2));
        const maxOps = Math.max(1, (options.maxOps | 0) || 2000);
        const maxCost = Math.max(1, (options.maxCost | 0) || 0xffffffff);
        const maxRooms = Math.min(64, Math.max(1, (options.maxRooms | 0) || 16));
        const flee = !!options.flee;
        const arr = Array.isArray(goal) ? goal : [goal];
        const goals = arr.map(g => {
            if (g.x !== undefined && g.y !== undefined && g.roomName !== undefined) {
                return { range: 0, pos: toWorldPosition(g) };
            }
            return { range: Math.max(0, g.range | 0), pos: toWorldPosition(g.pos) };
        });
        const cb = typeof options.roomCallback === 'function'
            ? function(xx, yy) {
                const ret = options.roomCallback(generateRoomName(xx, yy));
                if (ret === false) return false;
                if (ret && ret._bits) return ret._bits;
                return undefined;
            }
            : undefined;
        const o = toWorldPosition(origin);
        const ret = __krebs_pf_search(o.xx, o.yy, goals, cb, plainCost, swampCost, maxRooms, maxOps, maxCost, flee, heuristicWeight);
        if (ret === undefined) return { path: [], ops: 0, cost: 0, incomplete: false };
        if (ret === -1) return { path: [], ops: 0, cost: 0, incomplete: true };
        const flat = ret.path;
        const n = flat.length >> 1;
        const path = new Array(n);
        let lastRx = -1, lastRy = -1, lastRoom = '';
        for (let i = 0; i < n; i++) {
            const xx = flat[i << 1];
            const yy = flat[(i << 1) | 1];
            const rx = Math.floor(xx / 50);
            const ry = Math.floor(yy / 50);
            if (rx !== lastRx || ry !== lastRy) {
                lastRx = rx;
                lastRy = ry;
                lastRoom = generateRoomName(rx, ry);
            }
            path[i] = new pfGlobals.RoomPosition(xx % 50, yy % 50, lastRoom);
        }
        ret.path = path;
        return ret;
    }
};

module.exports = {
    constants: C,
    pathFinder,
    getWorldSize() { return __krebs_world_size; },
    bufferFromBase64(b64) {
        const bytes = new Uint8Array(__krebs_b64_decode(b64));
        __krebs_b64_decode(b64, bytes);
        return bytes;
    },
    evalCode(moduleObject, globals, returnResult) {
        if (returnResult) {
            // A console command: the text of its value is the answer, as in the official driver.
            const command = '(function(code,module,exports) { return "" + eval(code); })';
            return __krebs_eval_code(command, moduleObject.name).call(globals, moduleObject.code, moduleObject, moduleObject.exports);
        }
        const wrapper = '(function __module(module,exports){ ' + moduleObject.code + '\\n})';
        const fn = __krebs_eval_code(wrapper, moduleObject.name || 'main');
        fn.call(globals, moduleObject, moduleObject.exports);
    }
};
`;

// 5. Emit self-contained IIFE loader + host bridge
let out = `// Generated by tools/bundle-api.js from SCREEPS_ROOT — do not edit by hand.\n`;
out += `(function() {\n`;
// The server's own functions, taken out of reach of the player's code.
// `rules` are the constants this server changed (`engine::constants::changed_rules`), if any.
for (const name of ['cpu_ns', 'loop_started', 'b64_decode', 'eval_code', 'pf_search', 'heap_statistics', 'rules']) {
    out += `const __krebs_${name} = globalThis.__krebs_${name}; delete globalThis.__krebs_${name};\n`;
}
out += `const __modules = Object.create(null);\n`;
out += `const __cache = Object.create(null);\n`;

function resolveId(fromId, req) {
    if (req === 'lodash' || req === 'util' || req === '~runtime-driver' || req === '@screeps/pathfinding') return req;
    if (req === '@screeps/common/lib/constants') return req;
    if (req === '@screeps/engine/src/utils') return req;
    if (req.startsWith('./') || req.startsWith('../')) {
        const base = path.posix.dirname(fromId);
        let r = path.posix.normalize(path.posix.join(base, req));
        if (r.endsWith('.js')) r = r.slice(0, -3);
        if (r === './runtime-driver' || r.endsWith('/runtime-driver')) return '~runtime-driver';
        return r;
    }
    return req;
}

out += `function __resolve(fromId, req) {\n`;
out += `  if (req === 'lodash' || req === 'util' || req === 'heap' || req === '~runtime-driver' || req === '@screeps/pathfinding') return req;\n`;
out += `  if (req === './runtime-driver' || req.endsWith('/runtime-driver')) return '~runtime-driver';\n`;
out += `  if (req.startsWith('./') || req.startsWith('../')) {\n`;
out += `    const baseId = fromId === '@screeps/pathfinding' ? '@screeps/pathfinding/index' : fromId;\n`;
out += `    const parts = baseId.split('/'); parts.pop();\n`;
out += `    for (const seg of req.split('/')) {\n`;
out += `      if (seg === '.' || seg === '') continue;\n`;
out += `      if (seg === '..') parts.pop();\n`;
out += `      else parts.push(seg);\n`;
out += `    }\n`;
out += `    let r = parts.join('/');\n`;
out += `    if (r.endsWith('.js')) r = r.slice(0, -3);\n`;
out += `    return r;\n`;
out += `  }\n`;
out += `  return req;\n`;
out += `}\n`;
out += `function __change(table, changes) {\n`;
out += `  for (const key of Object.keys(changes)) {\n`;
out += `    if (typeof changes[key] === 'object') __change(table[key], changes[key]); else table[key] = changes[key];\n`;
out += `  }\n`;
out += `}\n`;
out += `function __req(fromId, req) { return __load(__resolve(fromId, req), fromId, req); }\n`;
out += `function __load(id, fromId, req) {\n`;
out += `  if (id in __cache) return __cache[id].exports;\n`;
out += `  const fn = __modules[id];\n`;
out += `  if (!fn) throw new Error('API module not found: ' + id + ' (from ' + fromId + ' via ' + req + ')');\n`;
out += `  const m = { exports: {} };\n`;
out += `  __cache[id] = m;\n`;
out += `  const ids = Object.create(null); // some modules ask for others in every tick\n`;
out += `  fn(m, m.exports, function(r) { return __load(ids[r] || (ids[r] = __resolve(id, r)), id, r); });\n`;
out += `  if (id === '@screeps/common/lib/constants') __change(m.exports, __krebs_rules || {});\n`;
out += `  return m.exports;\n`;
out += `}\n`;

for (const [id, src] of Object.entries(mods)) {
    out += `__modules[${JSON.stringify(id)}] = function(module, exports, require) {\n${src}\n};\n`;
}

out += `
// Fallback only when embedded V8 has no ICU common data loaded.
try { 'a'.localeCompare('b'); } catch (_) {
    String.prototype.localeCompare = function(other) {
        const a = String(this), b = String(other);
        return a < b ? -1 : a > b ? 1 : 0;
    };
}
// Bundled bots reach Game through "global", as the official isolate provides it.
globalThis.global = globalThis;
const _driver = __req('host', '~runtime-driver');
const _game = __req('host', '@screeps/engine/src/game/game');
const _fakeConsole = __req('host', '@screeps/engine/src/game/console');
const _WorldMapGrid = __req('host', '@screeps/driver/lib/runtime/mapgrid');
const _ = __req('host', 'lodash');
const _origJsonParse = JSON.parse;
const _origJsonStringify = JSON.stringify;
const _defineProperty = Object.defineProperty;

let _staticTerrain = {};
let _mapGrid = null;
let _accessibleRoomsJson = '[]';
let _userCode = {};
let _userMemoryStr = '{}';
let _userCodeTs = 1;
const MEMORY_LIMIT = 2 * 1024 * 1024;
const SEGMENT_LIMIT = 100 * 1024;
const LOG_LINES_LIMIT = 1000;
const LOG_CHARS_LIMIT = 256 * 1024;
let _savedMemoryStr = _userMemoryStr;
let _savedSegments = Object.create(null);
let _activeSegments = [];
// What the last tick wanted to save; it is saved once the server says that the tick counted.
let _unsavedMemoryStr;
let _unsavedSegments;
let _interShard = '';
let _shardName = 'shard0';
let _shardObj = { name: 'shard0', type: 'normal', ptr: false };
let _remoteInterShard = Object.create(null);
const INTER_SHARD_LIMIT = 100 * 1024;
const _freeMethods = Object.create(null);
_freeMethods.say = true;
_freeMethods.pull = true;
const _noop = () => {};
const _emptyArr = [];
const _heapStatsFn = __krebs_heap_statistics;
const _intentsProto = {
    set(id, name, payload) {
        if (!this.list[id]) this.list[id] = Object.create(null);
        if (!_freeMethods[name] && !this.list[id][name]) this.cpu += 0.2;
        this.list[id][name] = payload;
    },
    push(name, payload, maxLen) {
        if (!this.list[name]) this.list[name] = [];
        if (maxLen && this.list[name].length >= maxLen) return false;
        this.list[name].push(payload);
        this.cpu += 0.2;
        return true;
    },
    pushByName(id, name, payload, maxLen) {
        if (!this.list[id]) this.list[id] = Object.create(null);
        if (!this.list[id][name]) this.list[id][name] = [];
        if (maxLen && this.list[id][name].length >= maxLen) return false;
        this.list[id][name].push(payload);
        this.cpu += 0.2;
        return true;
    },
    remove(id, name) {
        if (this.list[id] && this.list[id][name]) {
            delete this.list[id][name];
            this.cpu -= 0.2;
            return true;
        }
        return false;
    }
};

globalThis.__krebs_init_world = function(worldSize, accessibleRoomsJson, terrainMap, shardName) {
    globalThis.__krebs_world_size = worldSize;
    _accessibleRoomsJson = accessibleRoomsJson;
    if (shardName) {
        _shardName = String(shardName);
        _shardObj = { name: _shardName, type: 'normal', ptr: false };
    }
    _staticTerrain = {};
    for (const r in terrainMap) {
        const str = terrainMap[r];
        const buf = new Uint8Array(2500);
        for (let i = 0; i < 2500; i++) buf[i] = str.charCodeAt(i) - 48;
        _staticTerrain[r] = buf;
    }
    _mapGrid = new _WorldMapGrid(_origJsonParse(accessibleRoomsJson), _staticTerrain);
};

globalThis.__krebs_set_remote_intershard = function(mapObj) {
    _remoteInterShard = mapObj || Object.create(null);
};

globalThis.InterShardMemory = Object.freeze({
    getLocal() {
        // The official game answers null while nobody has written any.
        return _interShard || null;
    },
    setLocal(value) {
        if (typeof value !== 'string') {
            throw new Error('InterShardMemory value must be a string');
        }
        if (value.length > INTER_SHARD_LIMIT) {
            throw new Error('InterShardMemory size limit exceeded (100 KB)');
        }
        _interShard = value;
    },
    getRemote(shard) {
        const k = String(shard);
        if (k === _shardName) return _interShard || null;
        return Object.prototype.hasOwnProperty.call(_remoteInterShard, k)
            ? String(_remoteInterShard[k])
            : null;
    }
});

// What a bot starts with: its memory and segments from before a restart.
globalThis.__krebs_load_user = function(memoryStr, segments, interShard) {
    _userMemoryStr = _savedMemoryStr = memoryStr || '{}';
    for (const id in segments) _savedSegments[id] = segments[id];
    _interShard = interShard || '';
};

// The memory to save, or nothing when it is still what was saved last.
globalThis.__krebs_changed_memory = function() {
    if (_userMemoryStr === _savedMemoryStr) return undefined;
    _unsavedMemoryStr = _userMemoryStr;
    return _userMemoryStr;
};

// The segments a bot asked for in an earlier tick. They stay active until it asks for others.
function _visibleSegments() {
    const segments = Object.create(null);
    for (let i = 0; i < _activeSegments.length; i++) {
        segments[_activeSegments[i]] = _savedSegments[_activeSegments[i]] || '';
    }
    return segments;
}

function _segmentId(value) {
    const id = parseInt(value);
    if (!(id >= 0 && id <= 99)) throw new Error('"' + value + '" is not a valid segment ID');
    return id;
}

function _setActiveSegments(ids) {
    if (!Array.isArray(ids)) throw new Error('"' + ids + '" is not an array');
    if (ids.length > 10) throw new Error('Only 10 memory segments can be active at the same time');
    _activeSegments = ids.map(_segmentId);
}

function _changedSegments(segments) {
    const keys = Object.keys(segments);
    if (keys.length > 10) throw new Error('Cannot save more than 10 memory segments on the same tick');
    for (const key of keys) {
        _segmentId(key);
        if (typeof segments[key] !== 'string') throw new Error('Memory segment #' + key + ' is not a string');
        if (segments[key].length > SEGMENT_LIMIT) {
            throw new Error('Memory segment #' + key + ' has exceeded 100 KB length limit');
        }
    }
    const changed = Object.create(null);
    for (const key of keys) {
        const id = _segmentId(key);
        if (segments[key] !== _savedSegments[id]) changed[id] = segments[key];
    }
    _unsavedSegments = changed;
    return changed;
}

function _logLines(msgs) {
    const lines = [];
    let chars = 0;
    for (let i = 0; i < msgs.length && i < LOG_LINES_LIMIT; i++) {
        const text = String(msgs[i].message);
        chars += text.length;
        if (chars > LOG_CHARS_LIMIT) {
            lines.push(['[the rest of this tick was cut off]', true]);
            break;
        }
        lines.push([text, msgs[i].escape !== false]);
    }
    return lines;
}

globalThis.__krebs_set_code = function(modulesObj, ts) {
    _userCode = modulesObj;
    _userCodeTs = ts;
};

// What the bot drew in its last tick: one text for each room, for all rooms ('') and for the world map ('map').
let _drawn;
const _ownProperty = Object.getOwnPropertyDescriptor;
const _hasOwn = Function.prototype.call.bind(Object.prototype.hasOwnProperty);
// Asked only about what a client shows, after the time of the tick is taken. So nothing here may run the player's code,
// also not when a bot made its drawing a property with a getter.
globalThis.__krebs_drawn_in = function(place) {
    const text = _drawn && _ownProperty(_drawn, place);
    return text && _hasOwn(text, 'value') ? text.value : undefined;
};

let _market;
globalThis.__krebs_run_tick = function(dataInput, lastTickCounted) {
    if (lastTickCounted) {
        if (_unsavedMemoryStr !== undefined) _savedMemoryStr = _unsavedMemoryStr;
        for (const id in _unsavedSegments) _savedSegments[id] = _unsavedSegments[id];
    }
    _drawn = undefined;
    const t0 = __krebs_cpu_ns();
    const data = typeof dataInput === 'string' ? _origJsonParse(dataInput) : dataInput;
    if (data.outsideMemory !== undefined) _savedMemoryStr = data.outsideMemory || '{}';
    for (const id in data.outsideSegments) _savedSegments[id] = data.outsideSegments[id];
    _userMemoryStr = _savedMemoryStr;
    _unsavedMemoryStr = _unsavedSegments = undefined;
    // The market comes only when it changed. The official code gives a bot nothing but copies of it.
    if (data.market.orders) {
        _market = data.market;
    } else {
        data.market.orders = _market.orders;
        data.market.history = _market.history;
    }
    const tParse = __krebs_cpu_ns();

    data.userCode = _userCode;
    data.userCodeTimestamp = _userCodeTs;
    data.mapGrid = _mapGrid;
    data.accessibleRooms = _accessibleRoomsJson;
    data.staticTerrainData = _staticTerrain;
    data.customObjectPrototypes = _emptyArr;
    data.consoleCommands = data.consoleCommands || _emptyArr;
    data.userMemory = { data: _userMemoryStr };
    // Those of the player themself, listed when something asks for them, which most ticks nothing does.
    let own;
    _defineProperty(data, 'userObjects', { get() {
        if (!own) {
            const found = Object.create(null), all = data.roomObjects;
            for (const id in all) if (all[id] && all[id].user === data.user._id) found[id] = all[id];
            own = found;
        }
        return own;
    } });

    const intents = Object.create(_intentsProto);
    intents.list = Object.create(null);
    intents.cpu = 0;

    const rawMemory = Object.create(null, {
        get: { value: () => data.userMemory.data },
        set: { value: (v) => { if (typeof v !== 'string') throw new Error('Raw memory value is not a string'); if (v.length > MEMORY_LIMIT) throw new Error('Raw memory length exceeded 2 MB limit'); if (rawMemory._parsed) delete rawMemory._parsed; data.userMemory.data = v; } },
        segments: { value: _visibleSegments() },
        // The older name of the same text: whichever of the two was written last counts.
        interShardSegment: { get: () => _interShard, set: (v) => { _interShard = v || ''; } },
        setActiveSegments: { value: _setActiveSegments },
        setPublicSegments: { value: _noop },
        setDefaultPublicSegment: { value: _noop },
        setActiveForeignSegment: { value: _noop },
    });

    let halted = false;
    const cpuHalt = () => { halted = true; throw new Error('CPU halted'); };
    let startLoopNs = 0;
    const getUsedCpu = () => ((__krebs_cpu_ns() - startLoopNs) / 1e6) + intents.cpu;
    const fc = _fakeConsole.makeConsole(data.user._id, fn => fn);
    _game.init(globalThis, _userCode, data, intents, rawMemory, fc, data.consoleCommands, data.cpu, getUsedCpu, _noop, undefined, _heapStatsFn, cpuHalt);
    if (globalThis.Game && !globalThis.Game.shard) {
        globalThis.Game.shard = _shardObj;
    }

    const tSetup = __krebs_cpu_ns();
    __krebs_loop_started();
    startLoopNs = tSetup;
    let errStr = null;
    try {
        _game.run(data.user._id);
    } catch (e) {
        errStr = (e && e.stack) ? String(e.stack) : String(e);
    }
    const tLoop = __krebs_cpu_ns();
    if (halted) return '{"halted":true}';

    try {
        const next = rawMemory._parsed ? _origJsonStringify(rawMemory._parsed) : data.userMemory.data;
        if (next.length > MEMORY_LIMIT) throw new Error('Raw memory length exceeded 2 MB limit');
        _userMemoryStr = next;
    } catch (e) {
        errStr = errStr || String((e && e.stack) || e);
    }
    let segments;
    try {
        segments = _changedSegments(rawMemory.segments);
    } catch (e) {
        errStr = errStr || String((e && e.stack) || e);
    }
    const msgs = _fakeConsole.getMessages(data.user._id) || [];
    _drawn = _fakeConsole.getVisual(data.user._id);
    const out = {
        intents: intents.list,
        intentsCpu: intents.cpu,
        interShardMemory: _interShard,
        error: errStr && errStr.slice(0, 10000),
        logCount: msgs.length,
        firstLog: msgs.length > 0 ? String(msgs[0].message).slice(0, 1000) : null,
        logs: _logLines(msgs),
        results: _fakeConsole.getCommandResults(data.user._id).map(r => r.slice(0, LOG_CHARS_LIMIT)),
        segments,
        nsParse: tParse - t0,
        nsSetup: tSetup - tParse,
        nsLoop: tLoop - tSetup,
    };
    // The time this text took goes in at its end, because writing it twice costs as much again.
    const json = _origJsonStringify(out);
    return json.slice(0, -1) + ',"nsMem":' + (__krebs_cpu_ns() - tLoop) + '}';
};
})();
`;

fs.writeFileSync(outFile, out, 'utf8');
console.log(`Bundled ${Object.keys(mods).length} modules into ${outFile} (${(out.length / 1024).toFixed(1)} KB)`);
