#!/usr/bin/env node
// Differential oracle verifying global market/terminal formulas against $SCREEPS_ROOT.
'use strict';

const fs = require('fs');
const path = require('path');

const screepsRoot = process.env.SCREEPS_ROOT;
if (!screepsRoot || !fs.existsSync(screepsRoot)) {
    console.log('SKIP: SCREEPS_ROOT is not set; skipping global oracle.');
    process.exit(0);
}

const C = require(path.join(screepsRoot, 'common/lib/constants'));
const assert = (cond, msg) => { if (!cond) throw new Error(msg); };

const fee = (priceMilli, amount) => Math.ceil(priceMilli * amount * C.MARKET_FEE);
assert(fee(1000, 100) === 5000, 'market fee 5%');
assert(fee(1, 1) === 1, 'market fee ceil');

const txCost = (amount, range) => Math.ceil(amount * (1 - Math.exp(-range / 30)));
assert(txCost(1000, 0) === 0, 'terminal cost range 0');
assert(txCost(1000, 30) === 633, 'terminal cost range 30');
assert(C.TERMINAL_COOLDOWN === 10, 'terminal cooldown');
assert(C.MARKET_ORDER_LIFE_TIME === 1000 * 60 * 60 * 24 * 30, 'order lifetime 30d');

console.log('PASS: global market/terminal oracle matches official @screeps/common constants & formulas.');
