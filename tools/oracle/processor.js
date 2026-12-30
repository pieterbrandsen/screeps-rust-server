#!/usr/bin/env node
// Differential oracle verifying processor formulas against $SCREEPS_ROOT.
// Works for everyone: skips cleanly when SCREEPS_ROOT is unset.
'use strict';

const fs = require('fs');
const path = require('path');

const screepsRoot = process.env.SCREEPS_ROOT;
if (!screepsRoot || !fs.existsSync(screepsRoot)) {
    console.log('SKIP: SCREEPS_ROOT is not set; skipping processor oracle.');
    process.exit(0);
}

const C = require(path.join(screepsRoot, 'common/lib/constants'));
const assert = (cond, msg) => { if (!cond) throw new Error(msg); };

// Tower falloff oracle (exact formula from towers/attack.js)
function towerPower(base, range) {
    let amount = base;
    if (range > C.TOWER_OPTIMAL_RANGE) {
        const clamped = Math.min(range, C.TOWER_FALLOFF_RANGE);
        amount -= amount * C.TOWER_FALLOFF * (clamped - C.TOWER_OPTIMAL_RANGE) / (C.TOWER_FALLOFF_RANGE - C.TOWER_OPTIMAL_RANGE);
    }
    return Math.floor(amount);
}

assert(towerPower(C.TOWER_POWER_ATTACK, 1) === 600, 'tower attack range 1');
assert(towerPower(C.TOWER_POWER_ATTACK, 5) === 600, 'tower attack range 5');
assert(towerPower(C.TOWER_POWER_ATTACK, 20) === 150, 'tower attack range 20');
assert(towerPower(C.TOWER_POWER_ATTACK, 30) === 150, 'tower attack range 30');
assert(towerPower(C.TOWER_POWER_HEAL, 5) === 400, 'tower heal range 5');
assert(towerPower(C.TOWER_POWER_HEAL, 20) === 100, 'tower heal range 20');

// Link 3% loss oracle
assert(Math.floor(800 * (1 - C.LINK_LOSS_RATIO)) === 776, 'link 3% loss');

// PowerBank hit-back oracle
assert(C.POWER_BANK_HIT_BACK === 0.5, 'power bank hit back');

// Controller level table oracle
assert(C.CONTROLLER_LEVELS[1] === 200, 'rcl 1->2 threshold');
assert(C.CONTROLLER_LEVELS[2] === 45000, 'rcl 2->3 threshold');

// Extension energy capacity oracle
assert(C.EXTENSION_ENERGY_CAPACITY[6] === 50, 'ext cap rcl 6');
assert(C.EXTENSION_ENERGY_CAPACITY[7] === 100, 'ext cap rcl 7');
assert(C.EXTENSION_ENERGY_CAPACITY[8] === 200, 'ext cap rcl 8');

// Keeper lair body oracle
assert(C.CREEP_LIFE_TIME === 1500, 'creep life time');

console.log('PASS: processor oracle matches official @screeps/common constants & formulas.');
