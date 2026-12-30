// One small world per case, each with the orders of its first tick. Every order Krebs accepts needs
// at least one case in which the order changes something; the other cases pin refusals and timers.
'use strict';

const T = 1000;
const HOME = 'E1N1', NEXT = 'E2N1';
const plain = '0'.repeat(2500);

const body = parts => parts.split(' ').flatMap(p => {
    const [, n, type, boost] = /^(\d*)([a-z_]+)(?::(\w+))?$/.exec(p);
    return Array.from({ length: +n || 1 }, () => Object.assign({ type, hits: 100 }, boost && { boost }));
});
const boostedCarry = { KH: 2, KH2O: 3, XKH2O: 4 };
const at = (x, y, room = HOME) => ({ room, x, y });
const creep = (_id, user, pos, parts, more = {}) => {
    const b = body(parts);
    const carry = b.filter(p => p.type === 'carry').reduce((s, p) => s + 50 * (boostedCarry[p.boost] || 1), 0);
    return Object.assign({
        _id, type: 'creep', name: _id, user, body: b, hits: b.length * 100, hitsMax: b.length * 100,
        store: { energy: 0 }, storeCapacity: carry, fatigue: 0, spawning: false, ageTime: T + 700, notifyWhenAttacked: false,
    }, at(...pos), more);
};
const made = (type, hits, more) => (_id, pos, extra = {}) =>
    Object.assign({ _id, type, user: 'owner', hits, hitsMax: hits, notifyWhenAttacked: false }, more, at(...pos), extra);
const controller = (level, more = {}) => Object.assign({
    _id: 'ctrl', type: 'controller', level, progress: 0, user: level ? 'owner' : null,
    downgradeTime: level ? T + 9000 : null, safeModeAvailable: 0,
}, at(40, 40), more);
const spawn = made('spawn', 5000, { name: 'Spawn1', store: { energy: 300 }, storeCapacityResource: { energy: 300 } });
const extension = made('extension', 1000, { store: { energy: 50 }, storeCapacityResource: { energy: 50 } });
const tower = made('tower', 3000, { store: { energy: 500 }, storeCapacityResource: { energy: 1000 } });
const storage = made('storage', 10000, { store: { energy: 1000 }, storeCapacity: 1000000 });
const terminal = made('terminal', 3000, { store: { energy: 20000 }, storeCapacity: 300000 });
const link = made('link', 1000, { store: { energy: 400 }, storeCapacityResource: { energy: 800 }, cooldown: 0 });
const lab = made('lab', 500, { store: { energy: 0 }, storeCapacity: 5000, storeCapacityResource: { energy: 2000 }, cooldown: 0 });
const factory = made('factory', 1000, { store: { energy: 0 }, storeCapacity: 50000, cooldown: 0 });
const nuker = made('nuker', 1000, { store: { energy: 300000, G: 5000 }, storeCapacityResource: { energy: 300000, G: 5000 }, cooldownTime: 0 });
const observer = made('observer', 500, {});
const powerSpawn = made('powerSpawn', 5000, { store: { energy: 5000, power: 50 }, storeCapacityResource: { energy: 5000, power: 100 } });
const extractor = made('extractor', 500, {});
const rampart = made('rampart', 50000, { hitsMax: 300000000, nextDecayTime: T + 90 });
const wall = (id, pos, more) => Object.assign(made('constructedWall', 5000, { hitsMax: 300000000 })(id, pos, more), { user: undefined });
const road = (id, pos, more) => Object.assign(made('road', 5000, { nextDecayTime: T + 500 })(id, pos, more), { user: undefined });
const container = (id, pos, more) =>
    Object.assign(made('container', 250000, { store: { energy: 0 }, storeCapacity: 2000, nextDecayTime: T + 90 })(id, pos, more), { user: undefined });
const source = (id, pos, more = {}) => Object.assign({ _id: id, type: 'source', energy: 3000, energyCapacity: 3000 }, at(...pos), more);
const mineral = (id, pos, more = {}) => Object.assign({ _id: id, type: 'mineral', mineralType: 'H', density: 2, mineralAmount: 5000 }, at(...pos), more);
const site = (id, user, structureType, pos, progress, progressTotal, more = {}) =>
    Object.assign({ _id: id, type: 'constructionSite', user, structureType, progress, progressTotal }, at(...pos), more);
const pile = (id, pos, resourceType, amount) => Object.assign({ _id: id, type: 'energy', resourceType, [resourceType]: amount }, at(...pos));
const minerals = (resource, amount) => ({
    store: { energy: 0, [resource]: amount }, storeCapacity: null, storeCapacityResource: { energy: 2000, [resource]: 3000 },
});
const effect = (power, level, ends = T + 50) => ({ effects: [{ effect: power, power, level, endTime: ends }] });

const pc = (_id, powers = {}, more = {}) => {
    const level = Object.values(powers).reduce((s, l) => s + l, 0);
    return Object.assign({
        _id, name: 'Op' + _id, className: 'operator', user: 'owner', level, hitsMax: 1000 + 1000 * level,
        store: { ops: 200 }, storeCapacity: 100 + 100 * level, spawnCooldownTime: null, shard: '',
        powers: Object.fromEntries(Object.entries(powers).map(([p, l]) => [p, { level: l }])),
    }, more);
};
const inRoom = (creep, pos, more = {}) =>
    Object.assign({}, creep, { type: 'powerCreep', hits: creep.hitsMax, ageTime: T + 3000, notifyWhenAttacked: false }, at(...pos), more);
const resting = { spawnCooldownTime: 0, shard: null, store: {} };
const order = (_id, user, type, resourceType, price, amount, more = {}) => Object.assign({
    _id, user, type, resourceType, price, amount, remainingAmount: amount, totalAmount: amount, active: true,
    created: T - 100, createdTimestamp: 1700000000000, roomName: user === 'owner' ? HOME : NEXT,
}, more);

const cases = [];
/** `orders` maps an object id to its orders, all given by that object's owner unless `by` says else. */
function add(name, objects, orders, more = {}) {
    // Owned structures only stand in rooms with a controller.
    const held = objects.find(o => o.user && o.hits && o.room === HOME && !['creep', 'powerCreep'].includes(o.type));
    if (held && !objects.some(o => o.type === 'controller' && o.room === HOME)) objects = [controller(4, { user: held.user }), ...objects];
    const intents = more.intents || {};
    for (const [id, given] of Object.entries(orders || {})) {
        const user = (more.by || {})[id] || (objects.find(o => o._id === id) || {}).user || 'owner';
        intents[user] = intents[user] || {};
        intents[user].objects = intents[user].objects || {};
        intents[user].objects[id] = given;
    }
    const terrain = Object.assign({ [HOME]: plain, [NEXT]: plain }, more.terrain);
    cases.push({
        name, time: T, ticks: more.ticks || 2, terrain, objects, intents,
        users: ['owner', 'rival'].map(_id => Object.assign(
            { _id, username: _id, gcl: 5000000, power: 0, money: 0, resources: {} }, (more.users || {})[_id])),
        orders: more.orders || [], powerCreeps: more.powerCreeps || [],
    });
}
const roomOrder = (name, ...list) => ({ intents: { owner: { room: { [HOME]: { [name]: list } } } } });
const globalOrder = (name, ...list) => ({ intents: { owner: { global: { [name]: list } } } });
const tile = (tiles) => { const d = plain.split(''); for (const [x, y, v] of tiles) d[y * 50 + x] = v; return { [HOME]: d.join('') }; };

// ---- moving and towing ----
add('move', [creep('a', 'owner', [10, 10], 'move work')], { a: { move: { direction: 3 } } }, { ticks: 3 });
add('move onto swamp', [creep('a', 'owner', [10, 10], 'move work')], { a: { move: { direction: 3 } } }, { ticks: 4, terrain: tile([[11, 10, '2']]) });
add('move into a wall', [creep('a', 'owner', [10, 10], 'move work')], { a: { move: { direction: 3 } } }, { terrain: tile([[11, 10, '1']]) });
add('move over a road', [creep('a', 'owner', [10, 10], 'move 2work'), road('r', [11, 10])], { a: { move: { direction: 3 } } });
add('move tired', [creep('a', 'owner', [10, 10], 'move work', { fatigue: 6 })], { a: { move: { direction: 3 } } });
add('move swap', [creep('a', 'owner', [10, 10], 'move'), creep('b', 'owner', [11, 10], 'move')], { a: { move: { direction: 3 } }, b: { move: { direction: 7 } } });
add('move two to one tile', [creep('a', 'owner', [10, 10], 'move 4work'), creep('b', 'owner', [12, 10], 'move work')], { a: { move: { direction: 3 } }, b: { move: { direction: 7 } } });
add('move onto a hostile site', [creep('a', 'owner', [10, 10], 'move'), site('s', 'rival', 'road', [11, 10], 100, 300)], { a: { move: { direction: 3 } } });
add('move onto an own tower site', [creep('a', 'owner', [10, 10], 'move'), site('s', 'owner', 'tower', [11, 10], 100, 5000)], { a: { move: { direction: 3 } } });
add('move through a hostile rampart', [creep('a', 'owner', [10, 10], 'move'), rampart('r', [11, 10], { user: 'rival' })], { a: { move: { direction: 3 } } });
add('boosted move', [creep('a', 'owner', [10, 10], 'move:XZHO2 6work')], { a: { move: { direction: 3 } } });
add('leave the room', [creep('a', 'owner', [48, 10], 'move work')], { a: { move: { direction: 3 } } }, { ticks: 3 });
add('leave the world', [creep('a', 'owner', [10, 1], 'move work')], { a: { move: { direction: 1 } } }, { ticks: 3 });
add('pull', [creep('a', 'owner', [10, 10], '3move'), creep('b', 'owner', [10, 11], '4work carry')],
    { a: { move: { direction: 1 }, pull: { id: 'b' } }, b: { move: { id: 'a' } } }, { ticks: 4 });
add('pull a train', [creep('a', 'owner', [10, 10], '5move'), creep('b', 'owner', [10, 11], '2work'), creep('c', 'owner', [10, 12], '2work move')],
    { a: { move: { direction: 1 }, pull: { id: 'b' } }, b: { move: { id: 'a' }, pull: { id: 'c' } }, c: { move: { id: 'b' } } }, { ticks: 4 });
add('pull without following', [creep('a', 'owner', [10, 10], '3move'), creep('b', 'owner', [10, 11], '4work')], { a: { move: { direction: 1 }, pull: { id: 'b' } } });
add('pull from afar', [creep('a', 'owner', [10, 10], '3move'), creep('b', 'owner', [10, 13], '4work')], { a: { move: { direction: 1 }, pull: { id: 'b' } }, b: { move: { id: 'a' } } });
add('portal', [creep('a', 'owner', [10, 10], 'move'), Object.assign({ _id: 'p', type: 'portal', destination: { room: NEXT, x: 20, y: 21 } }, at(11, 10))], { a: { move: { direction: 3 } } });

// ---- energy ----
add('harvest', [controller(3), creep('a', 'owner', [10, 10], '2work carry move'), source('s', [11, 10])], { a: { harvest: { id: 's' } } });
add('harvest boosted', [controller(3), creep('a', 'owner', [10, 10], 'work:XUHO2 work carry'), source('s', [11, 10])], { a: { harvest: { id: 's' } } });
add('harvest with a full store', [controller(3), creep('a', 'owner', [10, 10], '5work carry', { store: { energy: 45 } }), source('s', [11, 10]), container('c', [10, 10])], { a: { harvest: { id: 's' } } });
add('harvest in a reserved room', [controller(0, { reservation: { user: 'rival', endTime: T + 500 } }), creep('a', 'owner', [10, 10], '2work carry'), source('s', [11, 10])], { a: { harvest: { id: 's' } } });
add('harvest a mineral', [controller(6), creep('a', 'owner', [10, 10], '3work carry'), mineral('m', [11, 10]), extractor('x', [11, 10])], { a: { harvest: { id: 'm' } } }, { ticks: 3 });
add('harvest a mineral without extractor', [controller(6), creep('a', 'owner', [10, 10], '3work carry'), mineral('m', [11, 10])], { a: { harvest: { id: 'm' } } });
add('harvest a deposit', [creep('a', 'owner', [10, 10], '10work carry'), Object.assign({ _id: 'd', type: 'deposit', depositType: 'mist', harvested: 9000, decayTime: T + 900 }, at(11, 10))], { a: { harvest: { id: 'd' } } });
add('transfer', [controller(3), creep('a', 'owner', [10, 10], '2carry', { store: { energy: 80 } }), spawn('s', [11, 10], { store: { energy: 250 } })], { a: { transfer: { id: 's', resourceType: 'energy', amount: 80 } } });
add('transfer more than carried', [controller(3), creep('a', 'owner', [10, 10], '2carry', { store: { energy: 30 } }), extension('e', [11, 10], { store: { energy: 0 } })], { a: { transfer: { id: 'e', resourceType: 'energy', amount: 40 } } });
add('transfer a mineral to a lab', [controller(6), creep('a', 'owner', [10, 10], '2carry', { store: { energy: 0, H: 60 } }), lab('l', [11, 10])], { a: { transfer: { id: 'l', resourceType: 'H', amount: 60 } } });
add('transfer to a creep', [creep('a', 'owner', [10, 10], 'carry', { store: { energy: 50 } }), creep('b', 'rival', [11, 10], 'carry move')], { a: { transfer: { id: 'b', resourceType: 'energy', amount: 50 } } });
add('withdraw', [controller(4), creep('a', 'owner', [10, 10], '2carry'), storage('s', [11, 10])], { a: { withdraw: { id: 's', resourceType: 'energy', amount: 100 } } });
add('withdraw the last mineral of a lab', [controller(6), creep('a', 'owner', [10, 10], '2carry'), lab('l', [11, 10], minerals('H', 40))], { a: { withdraw: { id: 'l', resourceType: 'H', amount: 40 } } });
add('withdraw under a hostile rampart', [creep('a', 'owner', [10, 10], '2carry'), container('c', [11, 10], { store: { energy: 90 } }), rampart('r', [11, 10], { user: 'rival' })], { a: { withdraw: { id: 'c', resourceType: 'energy', amount: 50 } } });
add('withdraw in a hostile safe mode', [controller(4, { user: 'rival', safeMode: T + 90 }), creep('a', 'owner', [10, 10], '2carry'), container('c', [11, 10], { store: { energy: 90 } })], { a: { withdraw: { id: 'c', resourceType: 'energy', amount: 50 } } });
add('pickup', [creep('a', 'owner', [10, 10], '2carry'), pile('p', [11, 10], 'energy', 1500)], { a: { pickup: { id: 'p' } } });
add('pickup all', [creep('a', 'owner', [10, 10], '2carry'), pile('p', [11, 10], 'H', 60)], { a: { pickup: { id: 'p' } } });
add('drop', [creep('a', 'owner', [10, 10], '2carry', { store: { energy: 80 } })], { a: { drop: { resourceType: 'energy', amount: 50 } } });
add('drop on a pile', [creep('a', 'owner', [10, 10], '2carry', { store: { energy: 80 } }), pile('p', [10, 10], 'energy', 20)], { a: { drop: { resourceType: 'energy', amount: 50 } } });
add('drop into a nearly full container', [creep('a', 'owner', [10, 10], '2carry', { store: { energy: 80 } }), container('c', [10, 10], { store: { energy: 1980 } })], { a: { drop: { resourceType: 'energy', amount: 50 } } });

// ---- building ----
add('build', [controller(3), creep('a', 'owner', [10, 10], '2work carry', { store: { energy: 50 } }), site('s', 'owner', 'tower', [12, 10], 100, 5000)], { a: { build: { id: 's' } } });
add('build boosted', [controller(3), creep('a', 'owner', [10, 10], 'work:LH2O 2work carry', { store: { energy: 50 } }), site('s', 'owner', 'tower', [12, 10], 100, 5000)], { a: { build: { id: 's' } } });
for (const [kind, level] of Object.entries({
    spawn: 7, extension: 7, link: 5, storage: 4, rampart: 5, road: 2, constructedWall: 3, tower: 3, observer: 8, extractor: 6,
    lab: 6, powerSpawn: 8, terminal: 6, container: 2, nuker: 8, factory: 7,
})) {
    add('finish a ' + kind, [controller(level), creep('a', 'owner', [10, 10], '2work carry', { store: { energy: 50 } }), site('s', 'owner', kind, [12, 10], 95, 100, kind === 'spawn' ? { name: 'Spawn9' } : {})], { a: { build: { id: 's' } } });
}
add('finish a road on swamp', [controller(3), creep('a', 'owner', [10, 10], '2work carry', { store: { energy: 50 } }), site('s', 'owner', 'road', [12, 10], 95, 100)], { a: { build: { id: 's' } } }, { terrain: tile([[12, 10, '2']]) });
add('build under a creep', [controller(3), creep('a', 'owner', [10, 10], '2work carry', { store: { energy: 50 } }), creep('b', 'owner', [12, 10], 'move'), site('s', 'owner', 'tower', [12, 10], 100, 5000)], { a: { build: { id: 's' } } });
add('repair', [creep('a', 'owner', [10, 10], '2work carry', { store: { energy: 50 } }), road('r', [12, 10], { hits: 4000 })], { a: { repair: { id: 'r' } } });
add('repair boosted', [creep('a', 'owner', [10, 10], 'work:LH work carry', { store: { energy: 50 } }), road('r', [12, 10], { hits: 4000 })], { a: { repair: { id: 'r' } } });
add('dismantle', [creep('a', 'owner', [10, 10], '3work carry'), wall('w', [11, 10])], { a: { dismantle: { id: 'w' } } });
add('dismantle to ruin', [creep('a', 'owner', [10, 10], '3work carry', { store: { energy: 50 } }), container('c', [11, 10], { hits: 120, store: { energy: 700, H: 20 } })], { a: { dismantle: { id: 'c' } } });
add('dismantle boosted under a rampart', [creep('a', 'owner', [10, 10], 'work:ZH work carry'), extension('e', [11, 10], { user: 'rival' }), rampart('r', [11, 10], { user: 'rival' })], { a: { dismantle: { id: 'e' } } });
add('createConstructionSite', [controller(3)], null, roomOrder('createConstructionSite', { roomName: HOME, x: 20, y: 20, structureType: 'tower', name: '' }));
add('removeConstructionSite', [controller(3), site('s', 'owner', 'tower', [12, 10], 101, 5000)], null, roomOrder('removeConstructionSite', { roomName: HOME, id: 's' }));
add('destroyStructure', [controller(4), storage('s', [11, 10])], null, roomOrder('destroyStructure', { roomName: HOME, id: 's' }));

// ---- controller ----
const upgrader = (parts, more) => creep('a', 'owner', [38, 40], parts, Object.assign({ store: { energy: 50 } }, more));
add('upgradeController', [controller(3), upgrader('3work carry')], { a: { upgradeController: { id: 'ctrl' } } });
add('upgrade boosted', [controller(3), upgrader('work:XGH2O 2work carry')], { a: { upgradeController: { id: 'ctrl' } } });
add('upgrade to the next level', [controller(2, { progress: 44999, downgradeTime: T + 9950 }), upgrader('3work carry')], { a: { upgradeController: { id: 'ctrl' } } });
add('upgrade a neglected controller', [controller(2, { progress: 44999, downgradeTime: T + 4000 }), upgrader('3work carry')], { a: { upgradeController: { id: 'ctrl' } } });
add('upgrade at the highest level', [controller(8), upgrader('20work carry')], { a: { upgradeController: { id: 'ctrl' } } });
add('upgrade while blocked', [controller(3, { upgradeBlocked: T + 9 }), upgrader('3work carry')], { a: { upgradeController: { id: 'ctrl' } } });
const claimer = (parts, more) => creep('a', 'owner', [39, 40], parts, Object.assign({ ageTime: T + 300 }, more));
add('claimController', [controller(0), claimer('claim move')], { a: { claimController: { id: 'ctrl' } } }, { ticks: 3 });
add('claim beyond the global level', [controller(0), claimer('claim move')], { a: { claimController: { id: 'ctrl' } } }, { users: { owner: { gcl: -1 } } });
add('reserveController', [controller(0), claimer('2claim move')], { a: { reserveController: { id: 'ctrl' } } }, { ticks: 3 });
add('reserve longer', [controller(0, { reservation: { user: 'owner', endTime: T + 50 } }), claimer('2claim move')], { a: { reserveController: { id: 'ctrl' } } });
add('attackController', [controller(4, { user: 'rival' }), claimer('2claim move')], { a: { attackController: { id: 'ctrl' } } });
add('attack a reservation', [controller(0, { reservation: { user: 'rival', endTime: T + 50 } }), claimer('2claim move')], { a: { attackController: { id: 'ctrl' } } });
add('signController', [controller(0), claimer('move')], { a: { signController: { id: 'ctrl', sign: 'hello' } } });
add('generateSafeMode', [controller(4), claimer('20carry', { store: { energy: 0, G: 1000 } })], { a: { generateSafeMode: { id: 'ctrl' } } });
add('activateSafeMode', [controller(4, { safeModeAvailable: 1, downgradeTime: T + 39000 })], { ctrl: { activateSafeMode: {} } });
add('activate safe mode too late', [controller(4, { safeModeAvailable: 1, downgradeTime: T + 100 })], { ctrl: { activateSafeMode: {} } });
add('unclaim', [controller(4, { safeModeAvailable: 1 }), extension('e', [20, 20])], { ctrl: { unclaim: {} } });
add('downgrade', [controller(4, { downgradeTime: T + 2 })], null, { ticks: 3 });
add('lose the room', [controller(1, { downgradeTime: T + 1 })], null);
add('reservation ends', [controller(0, { reservation: { user: 'owner', endTime: T + 2 } }), source('s', [11, 10])], null, { ticks: 3 });

// ---- combat ----
add('attack', [creep('a', 'owner', [10, 10], '2attack move'), creep('b', 'rival', [11, 10], '2move')], { a: { attack: { id: 'b' } } });
add('attack and be hit back', [creep('a', 'owner', [10, 10], '2attack move'), creep('b', 'rival', [11, 10], '3attack move')], { a: { attack: { id: 'b' } } });
add('attack from a rampart', [rampart('r', [10, 10]), creep('a', 'owner', [10, 10], '2attack move'), creep('b', 'rival', [11, 10], '3attack move')], { a: { attack: { id: 'b' } } });
add('attack to death', [creep('a', 'owner', [10, 10], '4attack:XUH2O move'), creep('b', 'rival', [11, 10], '2carry move', { store: { energy: 70 } })], { a: { attack: { id: 'b' } } });
add('attack a tough creep', [creep('a', 'owner', [10, 10], '5attack move'), creep('b', 'rival', [11, 10], '2tough:XGHO2 2move')], { a: { attack: { id: 'b' } } });
add('attack a loaded creep', [creep('a', 'owner', [10, 10], '3attack move'), creep('b', 'rival', [11, 10], '2carry move', { hits: 110, store: { energy: 40, H: 20 } })], { a: { attack: { id: 'b' } } });
add('attack in a hostile safe mode', [controller(4, { user: 'rival', safeMode: T + 90 }), creep('a', 'owner', [10, 10], '2attack move'), creep('b', 'rival', [11, 10], '2move')], { a: { attack: { id: 'b' } } });
add('attack a power bank', [creep('a', 'owner', [10, 10], '5attack move'), Object.assign({ _id: 'b', type: 'powerBank', hits: 2000000, hitsMax: 2000000, store: { power: 900 }, decayTime: T + 900 }, at(11, 10))], { a: { attack: { id: 'b' } } });
add('rangedAttack', [creep('a', 'owner', [10, 10], '2ranged_attack move'), creep('b', 'rival', [13, 10], '2move')], { a: { rangedAttack: { id: 'b' } } });
add('ranged attack on a rampart', [creep('a', 'owner', [10, 10], '2ranged_attack move'), creep('b', 'rival', [13, 10], '2move'), rampart('r', [13, 10], { user: 'rival' })], { a: { rangedAttack: { id: 'b' } } });
add('rangedMassAttack', [creep('a', 'owner', [10, 10], '3ranged_attack move'), creep('b', 'rival', [11, 10], '2move'), creep('c', 'rival', [12, 10], '2move'), creep('d', 'rival', [13, 10], '2move'), creep('e', 'owner', [10, 11], '2move'), extension('x', [10, 12], { user: 'rival' }), wall('w', [9, 9])], { a: { rangedMassAttack: {} } });
add('heal', [creep('a', 'owner', [10, 10], '2heal move'), creep('b', 'owner', [11, 10], '2move', { hits: 130, body: [{ type: 'move', hits: 30 }, { type: 'move', hits: 100 }] })], { a: { heal: { id: 'b' } } });
add('rangedHeal', [creep('a', 'owner', [10, 10], '2heal:LO move'), creep('b', 'owner', [13, 10], '2move', { hits: 130, body: [{ type: 'move', hits: 30 }, { type: 'move', hits: 100 }] })], { a: { rangedHeal: { id: 'b' } } });
add('heal wins from ranged heal and attack', [creep('a', 'owner', [10, 10], '2heal 2attack move', { hits: 450 }), creep('b', 'rival', [11, 10], '2move')], { a: { heal: { id: 'a' }, rangedHeal: { id: 'a' }, attack: { id: 'b' } } });
add('build wins from ranged attack', [controller(3), creep('a', 'owner', [10, 10], 'work carry ranged_attack', { store: { energy: 50 } }), creep('b', 'rival', [11, 10], '2move'), site('s', 'owner', 'road', [12, 12], 0, 300)], { a: { build: { id: 's' }, rangedAttack: { id: 'b' }, rangedMassAttack: {} } });
add('say', [creep('a', 'owner', [10, 10], 'move')], { a: { say: { message: 'hello there you', isPublic: true } } });
add('suicide', [creep('a', 'owner', [10, 10], '2work:GH carry move', { store: { energy: 30, H: 5 } })], { a: { suicide: {} } });
add('suicide on a container', [creep('a', 'owner', [10, 10], '2work carry move', { store: { energy: 30 } }), container('c', [10, 10], { store: { energy: 1990 } })], { a: { suicide: {} } });
add('die of age', [creep('a', 'owner', [10, 10], 'work carry move', { ageTime: T + 2 })], null, { ticks: 3 });
add('notifyWhenAttacked', [creep('a', 'owner', [10, 10], 'move'), tower('t', [20, 20])], { a: { notifyWhenAttacked: { enabled: true } }, t: { notifyWhenAttacked: { enabled: true } } });
add('tower attack', [controller(3), tower('t', [10, 10]), creep('b', 'rival', [22, 10], '9move')], { t: { attack: { id: 'b' } } });
add('tower heal', [controller(3), tower('t', [10, 10]), creep('b', 'owner', [22, 10], '9move', { hits: 500 })], { t: { heal: { id: 'b' } } });
add('tower repair', [controller(3), tower('t', [10, 10], effect(3, 2)), road('r', [22, 10], { hits: 1000 })], { t: { repair: { id: 'r' } } });
add('tower heal wins', [controller(3), tower('t', [10, 10]), creep('b', 'owner', [12, 10], '9move', { hits: 500 }), creep('c', 'rival', [13, 10], '9move')], { t: { attack: { id: 'c' }, heal: { id: 'b' } } });
add('setPublic', [controller(4), rampart('r', [10, 10], { hitsMax: 3000000 })], { r: { setPublic: { isPublic: true } } });

// ---- spawning ----
const order1 = { name: 'baby', body: ['work', 'carry', 'move'] };
add('createCreep', [controller(3), spawn('s', [10, 10])], { s: { createCreep: order1 } }, { ticks: 11 });
add('createCreep with claim', [controller(3), spawn('s', [10, 10], { store: { energy: 300 } }), ...[1, 2, 3, 4, 5, 6, 7, 8].map(i => extension('e' + i, [20, i + 9]))], { s: { createCreep: { name: 'baby', body: ['claim', 'move'], directions: [5] } } }, { ticks: 8 });
add('createCreep from chosen stores', [controller(3), spawn('s', [10, 10]), extension('e', [15, 10]), extension('f', [14, 10]), extension('g', [13, 10])], { s: { createCreep: { name: 'baby', body: ['work', 'move'], energyStructures: ['f', 'e', 'e', 's'] } } });
add('createCreep too expensive', [controller(3), spawn('s', [10, 10], { store: { energy: 199 } })], { s: { createCreep: order1 } });
add('createCreep with a spawn boost', [controller(8), spawn('s', [10, 10], effect(2, 3))], { s: { createCreep: order1 } }, { ticks: 6 });
const busy = { spawning: { name: 'baby', needTime: 9, spawnTime: T + 4 }, store: { energy: 300 } };
const baby = creep('baby', 'owner', [10, 10], 'work carry move', { spawning: true, ageTime: undefined });
add('setSpawnDirections', [controller(3), spawn('s', [10, 10], busy), baby], { s: { setSpawnDirections: { directions: [5, 5, 6] } } }, { ticks: 5 });
add('cancelSpawning', [controller(3), spawn('s', [10, 10], busy), baby], { s: { cancelSpawning: {} } });
add('birth onto an enemy', [controller(3), spawn('s', [10, 10], busy), baby, ...[[10, 9], [11, 9], [11, 10], [11, 11], [10, 11], [9, 11], [9, 10], [9, 9]].map((p, i) => creep('e' + i, 'rival', p, 'move'))], null, { ticks: 4 });
add('birth waits for friends', [controller(3), spawn('s', [10, 10], busy), baby, ...[[10, 9], [11, 9], [11, 10], [11, 11], [10, 11], [9, 11], [9, 10], [9, 9]].map((p, i) => creep('e' + i, 'owner', p, 'move'))], null, { ticks: 5 });
add('renewCreep', [controller(3), spawn('s', [10, 10]), creep('a', 'owner', [11, 10], '3work carry move')], { s: { renewCreep: { id: 'a' } } });
add('renew a boosted creep', [controller(3), spawn('s', [10, 10]), creep('a', 'owner', [11, 10], 'work carry:KH move', { store: { energy: 90 } })], { s: { renewCreep: { id: 'a' } } });
add('renew a claimer', [controller(3), spawn('s', [10, 10]), creep('a', 'owner', [11, 10], 'claim move', { ageTime: T + 300 })], { s: { renewCreep: { id: 'a' } } });
add('renew a fresh creep', [controller(3), spawn('s', [10, 10]), creep('a', 'owner', [11, 10], '3work carry move', { ageTime: T + 1450 })], { s: { renewCreep: { id: 'a' } } });
add('recycleCreep', [controller(3), spawn('s', [10, 10]), creep('a', 'owner', [11, 10], '3work carry move', { store: { energy: 20 } })], { s: { recycleCreep: { id: 'a' } } });
add('recycle on a container', [controller(3), spawn('s', [10, 10]), creep('a', 'owner', [11, 10], '3work carry claim', { ageTime: T + 300 }), container('c', [11, 10])], { s: { recycleCreep: { id: 'a' } } });

// ---- links, labs, factory ----
add('link transfer', [controller(6), link('l', [10, 10]), link('k', [20, 10], { store: { energy: 500 } })], { l: { transfer: { id: 'k', resourceType: 'energy', amount: 400 } } }, { ticks: 3 });
add('runReaction', [controller(6), lab('l', [10, 10]), lab('m', [11, 10], minerals('H', 5)), lab('n', [12, 10], minerals('O', 50))], { l: { runReaction: { lab1: 'm', lab2: 'n' } } });
add('runReaction boosted', [controller(8), lab('l', [10, 10], effect(5, 2)), lab('m', [11, 10], minerals('H', 50)), lab('n', [12, 10], minerals('O', 50))], { l: { runReaction: { lab1: 'm', lab2: 'n' } } });
add('runReaction while cooling', [controller(6), lab('l', [10, 10], { cooldownTime: T + 5 }), lab('m', [11, 10], minerals('H', 50)), lab('n', [12, 10], minerals('O', 50))], { l: { runReaction: { lab1: 'm', lab2: 'n' } } });
add('reverseReaction', [controller(6), lab('l', [10, 10], minerals('OH', 5)), lab('m', [11, 10]), lab('n', [12, 10], minerals('O', 50))], { l: { reverseReaction: { lab1: 'm', lab2: 'n' } } });
add('boostCreep', [controller(6), lab('l', [10, 10], Object.assign(minerals('KH', 90), { store: { energy: 200, KH: 90 } })), creep('a', 'owner', [11, 10], '3carry move')], { l: { boostCreep: { id: 'a', bodyPartsCount: 2 } } });
add('boostCreep with the last mineral', [controller(6), lab('l', [10, 10], Object.assign(minerals('GO', 60), { store: { energy: 40, GO: 60 } })), creep('a', 'owner', [11, 10], '3tough move')], { l: { boostCreep: { id: 'a' } } });
add('unboostCreep', [controller(6), lab('l', [10, 10]), creep('a', 'owner', [11, 10], '2carry:KH work:GH2O move', { store: { energy: 180 } })], { l: { unboostCreep: { id: 'a' } } });
add('produce', [controller(7), factory('f', [10, 10], { store: { energy: 700, U: 500 } })], { f: { produce: { resourceType: 'utrium_bar', amount: 0 } } });
add('produce a commodity', [controller(8), factory('f', [10, 10], Object.assign({ level: 1, store: { energy: 9000, composite: 900, tube: 900, phlegm: 900, crystal: 900, switch: 900, concentrate: 900, alloy: 900, cell: 900, wire: 900, condensate: 900, utrium_bar: 900, lemergium_bar: 900, zynthium_bar: 900, keanium_bar: 900, oxidant: 900, reductant: 900, purifier: 900 } }, effect(19, 1)))], { f: { produce: { resourceType: 'composite', amount: 0 } } });
add('produce above the factory level', [controller(8), factory('f', [10, 10], { store: { energy: 9000, utrium_bar: 900, zynthium_bar: 900 } })], { f: { produce: { resourceType: 'composite', amount: 0 } } });

// ---- nuker, observer, power spawn ----
add('launchNuke', [controller(8), nuker('n', [10, 10])], { n: { launchNuke: { x: 20, y: 21, roomName: NEXT } } });
add('launchNuke out of range', [controller(8), nuker('n', [10, 10])], { n: { launchNuke: { x: 20, y: 21, roomName: 'E15N1' } } });
const nuke = more => Object.assign({ _id: 'nuke', type: 'nuke', landTime: T + 2, launchRoomName: NEXT }, at(20, 20), more);
add('nuke lands', [controller(8, { safeMode: T + 99 }), nuke(), rampart('r', [20, 20], { hits: 6000000 }), storage('st', [20, 20], { store: { energy: 90 } }), extension('e', [22, 20]), wall('w', [21, 21], { hits: 9000000 }),
    creep('a', 'rival', [40, 10], 'move'), site('s', 'owner', 'road', [5, 5], 9, 300), pile('p', [6, 6], 'energy', 500), spawn('sp', [30, 30], busy), Object.assign({}, baby, at(30, 30))], null, { ticks: 3 });
add('observeRoom', [controller(8), observer('o', [10, 10])], { o: { observeRoom: { roomName: NEXT } } });
add('processPower', [controller(8), powerSpawn('p', [10, 10])], { p: { processPower: {} } });
add('processPower boosted', [controller(8), powerSpawn('p', [10, 10], effect(16, 2))], { p: { processPower: {} } });

// ---- terminals and market ----
const far = more => Object.assign(terminal('u', [10, 10, NEXT]), { user: 'rival' }, more);
const market = [controller(6), terminal('t', [10, 10], { store: { energy: 20000, H: 5000 } }), far({ store: { energy: 20000, O: 5000 } }),
    Object.assign(controller(6), { _id: 'ctrl2', user: 'rival', room: NEXT })];
const rich = { owner: { money: 1000000 }, rival: { money: 1000000 } };
add('send', market, { t: { send: { targetRoomName: NEXT, resourceType: 'H', amount: 1000, description: 'a <b>' } } });
add('send energy', market, { t: { send: { targetRoomName: NEXT, resourceType: 'energy', amount: 1000, description: '' } } });
add('send too much', market, { t: { send: { targetRoomName: NEXT, resourceType: 'H', amount: 6000, description: '' } } });
add('send to nowhere', market, { t: { send: { targetRoomName: 'E3N1', resourceType: 'H', amount: 600, description: '' } } });
add('send to a full terminal', [market[0], market[1], far({ store: { energy: 299500 } }), market[3]], { t: { send: { targetRoomName: NEXT, resourceType: 'H', amount: 1000, description: '' } } });
add('createOrder', market, null, Object.assign({ users: rich, ticks: 3 }, globalOrder('createOrder', { type: 'sell', resourceType: 'H', price: 1500, totalAmount: 900, roomName: HOME })));
add('createOrder without a terminal', [controller(6)], null, Object.assign({ users: rich }, globalOrder('createOrder', { type: 'sell', resourceType: 'H', price: 1500, totalAmount: 900, roomName: HOME })));
add('createOrder twice', market, null, Object.assign({ users: rich, ticks: 3 }, globalOrder('createOrder', { type: 'buy', resourceType: 'O', price: 1500, totalAmount: 900, roomName: HOME }, { type: 'buy', resourceType: 'K', price: 100, totalAmount: 90000, roomName: HOME })));
add('cancelOrder', market, null, Object.assign({ users: rich, orders: [order('q', 'owner', 'sell', 'H', 1500, 900), order('r', 'rival', 'sell', 'O', 1500, 900)] }, globalOrder('cancelOrder', { orderId: 'q' }, { orderId: 'r' })));
add('changeOrderPrice', market, null, Object.assign({ users: rich, orders: [order('q', 'owner', 'sell', 'H', 1500, 900)] }, globalOrder('changeOrderPrice', { orderId: 'q', newPrice: 2500 })));
add('extendOrder', market, null, Object.assign({ users: rich, orders: [order('q', 'owner', 'sell', 'H', 1500, 900)] }, globalOrder('extendOrder', { orderId: 'q', addAmount: 300 })));
add('deal with a seller', market, null, Object.assign({ users: rich, orders: [order('r', 'rival', 'sell', 'O', 1500, 900)] }, globalOrder('deal', { orderId: 'r', amount: 400, targetRoomName: HOME })));
add('deal with a buyer', market, null, Object.assign({ users: rich, orders: [order('r', 'rival', 'buy', 'H', 1500, 900)] }, globalOrder('deal', { orderId: 'r', amount: 4000, targetRoomName: HOME })));
add('deal without the money', market, null, Object.assign({ users: { owner: { money: 100000 } }, orders: [order('r', 'rival', 'sell', 'O', 1500, 900)] }, globalOrder('deal', { orderId: 'r', amount: 400, targetRoomName: HOME })));
add('deal in pixels', market, null, Object.assign({ users: { owner: { money: 1000000 }, rival: { money: 0, resources: { pixel: 9 } } }, orders: [order('r', 'rival', 'sell', 'pixel', 1500, 9, { roomName: undefined })] }, globalOrder('deal', { orderId: 'r', amount: 4, targetRoomName: '' })));
add('order expires', market, null, { users: rich, orders: [order('q', 'owner', 'sell', 'H', 1500, 900, { createdTimestamp: 1600000000000 })] });

// ---- power creeps ----
const strong = { owner: { power: 100000 } };
add('createPowerCreep', [controller(8)], null, Object.assign({ users: strong }, globalOrder('createPowerCreep', { name: 'Op1', className: 'operator' }, { name: 'Op1', className: 'operator' }, { name: 'Op2', className: 'wizard' })));
add('createPowerCreep without power', [controller(8)], null, globalOrder('createPowerCreep', { name: 'Op1', className: 'operator' }));
add('deletePowerCreep', [controller(8)], null, Object.assign({ powerCreeps: [pc('p1', {}, resting)] }, globalOrder('deletePowerCreep', { id: 'p1', cancel: false })));
add('deletePowerCreep cancelled', [controller(8)], null, Object.assign({ powerCreeps: [pc('p1', {}, Object.assign({ deleteTime: 1800000000000 }, resting))] }, globalOrder('deletePowerCreep', { id: 'p1', cancel: true })));
add('renamePowerCreep', [controller(8)], null, Object.assign({ powerCreeps: [pc('p1', {}, resting)] }, globalOrder('renamePowerCreep', { id: 'p1', name: 'Other' })));
add('spawnPowerCreep', [controller(8), powerSpawn('ps', [10, 10])], null, Object.assign({ powerCreeps: [pc('p1', { 1: 1 }, resting)] }, globalOrder('spawnPowerCreep', { id: 'ps', name: 'Opp1' })));
add('spawnPowerCreep too soon', [controller(8), powerSpawn('ps', [10, 10])], null, Object.assign({ powerCreeps: [pc('p1', { 1: 1 }, Object.assign({}, resting, { spawnCooldownTime: 1800000000000 }))] }, globalOrder('spawnPowerCreep', { id: 'ps', name: 'Opp1' })));
const op = pc('p1', { 1: 2 });
add('suicidePowerCreep', [controller(8), inRoom(op, [11, 10])], null, Object.assign({ powerCreeps: [op] }, globalOrder('suicidePowerCreep', { id: 'p1' })));
add('upgradePowerCreep', [controller(8), inRoom(op, [11, 10])], null, Object.assign({ users: strong, powerCreeps: [op] }, globalOrder('upgradePowerCreep', { id: 'p1', power: 2 })));
add('upgradePowerCreep too early', [controller(8), inRoom(op, [11, 10])], null, Object.assign({ users: strong, powerCreeps: [op] }, globalOrder('upgradePowerCreep', { id: 'p1', power: 1 })));
add('power creep dies of age', [controller(8), inRoom(op, [11, 10], { ageTime: T + 2 })], null, { powerCreeps: [op], ticks: 3 });
const powered = controller(8, { isPowerEnabled: true });
add('enableRoom', [controller(8), inRoom(op, [39, 40])], { p1: { enableRoom: { id: 'ctrl' } } }, { powerCreeps: [op] });
add('renew', [controller(8), inRoom(op, [11, 10]), powerSpawn('ps', [10, 10])], { p1: { renew: { id: 'ps' } } }, { powerCreeps: [op] });
add('power creep moves and carries', [controller(8), inRoom(op, [11, 10]), storage('s', [12, 10])], { p1: { move: { direction: 1 }, withdraw: { id: 's', resourceType: 'energy', amount: 40 }, say: { message: 'yo', isPublic: false } } }, { powerCreeps: [op] });
add('power creep leaves the room', [controller(8), inRoom(op, [48, 10])], { p1: { move: { direction: 3 } } }, { powerCreeps: [op], ticks: 3 });
const use = (name, power, level, target, more = {}) => {
    const who = pc('p1', { [power]: level });
    add('usePower ' + name, [more.controller || powered, inRoom(who, [11, 10]), ...(target ? [target] : []), ...(more.others || [])],
        { p1: { usePower: { power, id: target ? target._id : '' } } }, { powerCreeps: [who], ticks: 3 });
};
use('generate ops', 1, 3);
use('operate spawn', 2, 2, spawn('x', [12, 10]));
use('operate tower', 3, 1, tower('x', [12, 10]));
use('operate storage', 4, 1, storage('x', [12, 10]));
use('operate lab', 5, 1, lab('x', [12, 10]));
use('operate extension', 6, 1, storage('x', [12, 10], { store: { energy: 900 } }), { others: [1, 2, 3, 4, 5].map(i => extension('e' + i, [20, 10 + i], { store: { energy: 20 }, storeCapacityResource: { energy: 200 } })) });
use('operate observer', 7, 1, observer('x', [12, 10]));
use('operate terminal', 8, 1, terminal('x', [12, 10]));
use('disrupt spawn', 9, 1, spawn('x', [12, 10], { user: 'rival' }));
use('disrupt tower', 10, 1, tower('x', [12, 10], { user: 'rival' }));
use('disrupt source', 11, 1, source('x', [12, 10], { energy: 100, nextRegenerationTime: T + 2 }));
use('shield', 12, 1);
use('regen source', 13, 1, source('x', [12, 10], { energy: 100, nextRegenerationTime: T + 200 }));
use('regen mineral', 14, 1, mineral('x', [12, 10]));
use('disrupt terminal', 15, 1, terminal('x', [12, 10]));
use('operate power', 16, 1, powerSpawn('x', [12, 10]));
use('fortify', 17, 1, rampart('x', [12, 10]));
use('operate controller', 18, 1, Object.assign({}, powered, at(12, 10)), { controller: road('q', [30, 30]) });
use('operate factory', 19, 2, factory('x', [12, 10]));
use('in a room without power', 2, 2, spawn('x', [12, 10]), { controller: controller(8) });
add('attack a fortified rampart', [creep('a', 'owner', [10, 10], '2attack move'), rampart('r', [11, 10], Object.assign({ user: 'rival' }, effect(17, 1)))], { a: { attack: { id: 'r' } } });
add('a shield runs out', [controller(8), rampart('r', [10, 10], Object.assign({ hitsMax: 0, nextDecayTime: T + 1 }, effect(12, 1, T + 1)))], null);
add('a disrupted spawn waits', [controller(3), spawn('s', [10, 10], Object.assign({}, busy, effect(9, 1, T + 2))), baby], null, { ticks: 7 });
add('an operated controller takes more', [controller(8, effect(18, 1)), upgrader('30work carry')], { a: { upgradeController: { id: 'ctrl' } } });
add('an operated storage holds more', [controller(8), storage('s', [10, 10], effect(4, 1, T + 2))], null, { ticks: 4 });

// ---- what the room does by itself ----
add('source refills', [controller(3), source('s', [11, 10], { energy: 10, nextRegenerationTime: T + 2 })], null, { ticks: 3 });
add('mineral refills', [controller(6), mineral('m', [11, 10], { mineralAmount: 0, nextRegenerationTime: T + 2 })], null, { ticks: 3 });
add('mineral runs out', [controller(6), mineral('m', [11, 10], { mineralAmount: 0 })], null);
add('extractor cools', [controller(6), extractor('x', [11, 10], { cooldown: 2 })], null, { ticks: 3 });
add('decay', [controller(3), road('r', [10, 10], { nextDecayTime: T + 1 }), road('q', [11, 10], { nextDecayTime: T + 1 }), rampart('m', [12, 10], { hitsMax: 1000000, nextDecayTime: T + 1 }),
    container('c', [13, 10], { nextDecayTime: T + 1 }), container('d', [14, 10], { hits: 5000, nextDecayTime: T + 1, store: { energy: 300, H: 2 } }), rampart('n', [15, 10], { hits: 200, nextDecayTime: T + 1 })], null, { terrain: tile([[11, 10, '2']]) });
add('tombstone and ruin decay', [Object.assign({ _id: 'g', type: 'tombstone', deathTime: T - 9, decayTime: T + 1, store: { energy: 40 } }, at(10, 10)), Object.assign({ _id: 'h', type: 'ruin', destroyTime: T - 9, decayTime: T + 1, structure: { type: 'road' }, store: { H: 40 } }, at(12, 10))], null);
add('deposit decays', [Object.assign({ _id: 'd', type: 'deposit', depositType: 'mist', harvested: 0, decayTime: T + 1 }, at(11, 10)), Object.assign({ _id: 'b', type: 'powerBank', hits: 2000000, hitsMax: 2000000, store: { power: 900 }, decayTime: T + 1 }, at(15, 10))], null);
add('structures above the level', [controller(3), spawn('s', [10, 10]), spawn('t', [30, 30], { name: 'Spawn2' }), storage('g', [12, 10]), terminal('h', [13, 10]), factory('i', [14, 10]), extension('e', [20, 20], { storeCapacityResource: { energy: 200 } }), rampart('r', [15, 15]), wall('w', [16, 16])], null);
add('spawn earns energy', [controller(3), spawn('s', [10, 10], { store: { energy: 100 } }), extension('e', [20, 20])], null, { ticks: 3 });
add('spawn earns nothing beside full extensions', [controller(3), spawn('s', [10, 10], { store: { energy: 260 } }), extension('e', [20, 20])], null);
add('keeper lair', [Object.assign({ _id: 'k', type: 'keeperLair' }, at(20, 20))], null);
add('keeper is born', [Object.assign({ _id: 'k', type: 'keeperLair', nextSpawnTime: T + 1 }, at(20, 20))], null, { ticks: 1 });
add('portal closes', [Object.assign({ _id: 'p', type: 'portal', destination: { room: NEXT, x: 5, y: 5 }, decayTime: T }, at(10, 10))], null);
add('collapse', [wall('w', [10, 10], { effects: [{ effect: 1002, endTime: T + 1 }] })], null);

// ---- what the fast path of native bots handles ----
const on = { off: false, store: { energy: 200 } };
const miner = (id, pos, more) => creep(id, 'owner', pos, '2work carry move', more);
add('fast harvest', [controller(3), spawn('s', [20, 20], on), miner('a', [10, 10]), source('o', [11, 10])], { a: { harvest: { id: 'o' } } }, { ticks: 3 });
add('fast harvest of the last energy', [controller(3), miner('a', [10, 10]), miner('b', [10, 11]), source('o', [11, 10], { energy: 5, nextRegenerationTime: T + 2 })], { a: { harvest: { id: 'o' } }, b: { harvest: { id: 'o' } } }, { ticks: 3 });
add('fast harvest and transfer', [controller(3), spawn('s', [11, 11], on), miner('a', [10, 10], { store: { energy: 30 } }), source('o', [11, 10])], { a: { harvest: { id: 'o' }, transfer: { id: 's', resourceType: 'energy', amount: 30 } } });
add('fast transfer of too much', [controller(3), spawn('s', [11, 11], on), miner('a', [10, 10], { store: { energy: 30 } })], { a: { transfer: { id: 's', resourceType: 'energy', amount: 31 } } });
add('fast transfer into a nearly full spawn', [controller(3), spawn('s', [11, 11], { off: false, store: { energy: 290 } }), miner('a', [10, 10], { store: { energy: 30 } })], { a: { transfer: { id: 's', resourceType: 'energy', amount: 30 } } });
add('fast spawn earns energy', [controller(3), spawn('s', [20, 20], { off: false, store: { energy: 298 } }), miner('a', [10, 10])], { a: { move: { direction: 3 } } }, { ticks: 4 });
add('fast upgrade', [controller(3), miner('a', [38, 40], { store: { energy: 30 } }), miner('b', [40, 38], { store: { energy: 1 } })], { a: { upgradeController: { id: 'ctrl' } }, b: { upgradeController: { id: 'ctrl' } } });
add('fast upgrade to the next level', [controller(2, { progress: 44999, downgradeTime: T + 9990 }), miner('a', [38, 40], { store: { energy: 30 } })], { a: { upgradeController: { id: 'ctrl' } } });
add('fast upgrade of a neglected controller', [controller(2, { progress: 44999, downgradeTime: T + 500 }), miner('a', [38, 40], { store: { energy: 30 } })], { a: { upgradeController: { id: 'ctrl' } } });
add('fast upgrade of a kept controller', [controller(3, { downgradeTime: T + 19980 }), miner('a', [38, 40], { store: { energy: 30 } })], { a: { upgradeController: { id: 'ctrl' } } });
add('fast train', [controller(3), miner('a', [10, 10]), miner('b', [11, 10], { store: { energy: 50 } }), miner('c', [12, 10])], { a: { move: { direction: 3 } }, b: { move: { direction: 3 } }, c: { move: { direction: 3 } } }, { ticks: 5 });
add('fast train behind a stop', [controller(3), miner('a', [10, 10]), miner('b', [11, 10]), miner('c', [12, 10])], { a: { move: { direction: 3 } }, b: { move: { direction: 3 } } });
add('fast swap', [controller(3), miner('a', [10, 10]), miner('b', [11, 10])], { a: { move: { direction: 3 } }, b: { move: { direction: 7 } } }, { terrain: tile([[11, 10, '2']]), ticks: 3 });
add('fast contested tile', [controller(3), creep('a', 'owner', [10, 10], 'move 4work'), creep('b', 'owner', [12, 10], 'move work')], { a: { move: { direction: 3 } }, b: { move: { direction: 7 } } });
add('fast step to the edge', [controller(3), miner('a', [48, 10])], { a: { move: { direction: 3 } } }, { ticks: 3 });
add('fast death of age', [controller(3), miner('a', [10, 10], { ageTime: T + 2 })], { a: { move: { direction: 3 } } }, { ticks: 3 });
add('fast refill', [controller(3), miner('a', [10, 10]), source('o', [30, 30], { energy: 10, nextRegenerationTime: T + 3 })], { a: { move: { direction: 3 } } }, { ticks: 4 });

module.exports = cases;
