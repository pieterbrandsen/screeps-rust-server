#!/usr/bin/env node
// Writes the official game's larger rule tables, which the room processor reads.
// Usage: SCREEPS_ROOT=/path/to/@screeps node tools/oracle/tables.js [out.json]
'use strict';

const fs = require('fs');
const path = require('path');

const root = process.env.SCREEPS_ROOT;
if (!root) {
    console.error('ERROR: SCREEPS_ROOT must point to the @screeps directory.');
    process.exit(1);
}
const C = require(path.join(path.resolve(root), 'common/lib/constants'));
const names = [
    'BOOSTS', 'REACTIONS', 'REACTION_TIME', 'COMMODITIES', 'POWER_INFO', 'RESOURCES_ALL',
    'INTERSHARD_RESOURCES', 'RUIN_DECAY_STRUCTURES', 'MINERAL_DENSITY', 'MINERAL_DENSITY_PROBABILITY',
];
const S = require(path.join(path.resolve(root), 'common/lib/strongholds'));
const strongholds = {
    STRONGHOLDS: S.templates, STRONGHOLD_CORE_REWARDS: S.coreRewards, STRONGHOLD_CORE_AMOUNTS: S.coreAmounts,
    STRONGHOLD_CORE_DENSITIES: S.coreDensities, STRONGHOLD_CONTAINER_REWARDS: S.containerRewards,
    STRONGHOLD_CONTAINER_AMOUNTS: S.containerAmounts,
};
const out = process.argv[2] || path.resolve(__dirname, '../../crates/engine/src/processor/rules.json');
const tables = Object.assign({}, ...names.map((n) => ({ [n]: C[n] })), strongholds);
const lines = Object.entries(tables).map(([n, t]) => `${JSON.stringify(n)}:${JSON.stringify(t)}`);
fs.writeFileSync(out, `{\n${lines.join(',\n')}\n}\n`);
