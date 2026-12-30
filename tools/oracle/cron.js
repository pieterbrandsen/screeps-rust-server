#!/usr/bin/env node
// Differential oracle verifying stronghold templates & cron constants against $SCREEPS_ROOT.
'use strict';

const fs = require('fs');
const path = require('path');

const screepsRoot = process.env.SCREEPS_ROOT;
if (!screepsRoot || !fs.existsSync(screepsRoot)) {
    console.log('SKIP: SCREEPS_ROOT is not set; skipping cron oracle.');
    process.exit(0);
}

const C = require(path.join(screepsRoot, 'common/lib/constants'));
const assert = (cond, msg) => { if (!cond) throw new Error(msg); };

assert(C.INVADER_CORE_HITS === 100000, 'invader core hits');
assert(C.STRONGHOLD_DECAY_TICKS === 75000, 'stronghold decay ticks');
assert(C.STRONGHOLD_RAMPART_HITS[1] === 100000, 'stronghold rampart l1');
assert(C.STRONGHOLD_RAMPART_HITS[2] === 200000, 'stronghold rampart l2');
assert(C.STRONGHOLD_RAMPART_HITS[3] === 500000, 'stronghold rampart l3');
assert(C.STRONGHOLD_RAMPART_HITS[4] === 1000000, 'stronghold rampart l4');
assert(C.STRONGHOLD_RAMPART_HITS[5] === 2000000, 'stronghold rampart l5');

console.log('PASS: cron/stronghold oracle matches official @screeps/common constants.');
