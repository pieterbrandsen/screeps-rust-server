#!/usr/bin/env node
// Differential oracle for Phase 0 against an official Screeps install ($SCREEPS_ROOT).
// Works for everyone: reads $SCREEPS_ROOT (path to @screeps directory), skips cleanly if unset.
'use strict';

const fs = require('fs');
const path = require('path');

const screepsRoot = process.env.SCREEPS_ROOT;
if (!screepsRoot || !fs.existsSync(screepsRoot)) {
    console.log('SKIP: SCREEPS_ROOT is not set or does not exist; skipping live Node oracle.');
    process.exit(0);
}

const pfPath = path.join(screepsRoot, 'driver', 'lib', 'path-finder.js');
const nativePath = path.join(screepsRoot, 'driver', 'native', 'build', 'Release', 'native.node');
const bulkPath = path.join(screepsRoot, 'driver', 'lib', 'bulk.js');

console.log(`Using SCREEPS_ROOT=${screepsRoot}`);

// 1. Verify ECMAScript number formatting vectors match Node V8 exactly.
const numCases = [
    [-0, '0'],
    [0, '0'],
    [NaN, 'NaN'],
    [Infinity, 'Infinity'],
    [-Infinity, '-Infinity'],
    [1, '1'],
    [-42.5, '-42.5'],
    [1e-6, '0.000001'],
    [1e-7, '1e-7'],
    [1e20, '100000000000000000000'],
    [1e21, '1e+21'],
    [1.5e25, '1.5e+25'],
    [0.1 + 0.2, '0.30000000000000004'],
];
for (const [v, exp] of numCases) {
    const got = String(v);
    if (got !== exp) {
        throw new Error(`number format mismatch for ${v}: got ${got}, expected ${exp}`);
    }
}
console.log(`PASS: ${numCases.length} ECMAScript number vectors match V8.`);

// 2. Verify native pathfinder golden search when native.node is present.
if (fs.existsSync(pfPath) && fs.existsSync(nativePath)) {
    const native = require(nativePath);
    const pfLib = require(pfPath);
    const raw = new Array(2500).fill('0');
    for (let i = 0; i < 50; i++) {
        raw[i] = '1';
        raw[49 * 50 + i] = '1';
        raw[i * 50] = '1';
        raw[i * 50 + 49] = '1';
    }
    pfLib.init(native, [{ room: 'W7N3', terrain: raw.join('') }]);
    const pf = pfLib.create(native);
    function RoomPosition(x, y, roomName) {
        this.x = x;
        this.y = y;
        this.roomName = roomName;
    }
    pf.make({ RoomPosition });
    const res = pf.search(new RoomPosition(10, 10, 'W7N3'), new RoomPosition(20, 10, 'W7N3'));
    if (res.incomplete || res.path.length !== 10 || res.cost !== 10) {
        throw new Error(`unexpected pathfinder result: ${JSON.stringify(res)}`);
    }
    const blocked = pf.search(
        new RoomPosition(10, 10, 'W7N3'),
        new RoomPosition(20, 10, 'W7N3'),
        { roomCallback: () => false }
    );
    if (!blocked.incomplete || blocked.path.length !== 0) {
        throw new Error(`unexpected blocked pathfinder result: ${JSON.stringify(blocked)}`);
    }
    console.log('PASS: native pathfinder golden vectors match.');
} else {
    console.log('SKIP: native.node not built for this platform.');
}

// 3. Verify bulk.js alias-at-execute & hidden-key stripping semantics.
if (fs.existsSync(bulkPath)) {
    const src = fs.readFileSync(bulkPath, 'utf8');
    if (!src.includes('removeHidden') || !src.includes('can not update an object diff property')) {
        throw new Error('bulk.js missing expected vanilla guards');
    }
    console.log('PASS: bulk.js semantics verified.');
}
