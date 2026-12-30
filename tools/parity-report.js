#!/usr/bin/env node
// Scans `crates/` for `// mirror:` and `// parity:` headers and prints a parity report.
// Usage: node tools/parity-report.js [--strict]
'use strict';

const fs = require('fs');
const path = require('path');

const ROOT = path.resolve(__dirname, '..');
const CRATES_DIR = path.join(ROOT, 'crates');
const EXTS = new Set(['.rs', '.js']);

function walk(dir, out = []) {
    if (!fs.existsSync(dir)) return out;
    for (const ent of fs.readdirSync(dir, { withFileTypes: true })) {
        const full = path.join(dir, ent.name);
        if (ent.isDirectory()) {
            if (ent.name === 'target' || ent.name === 'node_modules') continue;
            walk(full, out);
        } else if (EXTS.has(path.extname(ent.name))) {
            out.push(full);
        }
    }
    return out;
}

const files = walk(CRATES_DIR).sort();
const rows = [];
const counts = { FAITHFUL: 0, MISSING: 0, DIVERGENT: 0, OTHER: 0 };

for (const file of files) {
    const head = fs.readFileSync(file, 'utf8').split(/\r?\n/, 20);
    const mirrors = [];
    let parity = null;
    for (const line of head) {
        const mm = line.match(/^\/\/\s*mirror:\s*(.+)$/);
        if (mm) mirrors.push(mm[1].trim());
        const pm = line.match(/^\/\/\s*parity:\s*(.+)$/);
        if (pm) parity = pm[1].trim();
    }
    if (mirrors.length === 0 && parity === null) continue;
    const status = parity || 'MISSING';
    if (status === 'FAITHFUL') counts.FAITHFUL++;
    else if (status === 'MISSING') counts.MISSING++;
    else if (status.startsWith('DIVERGENT(')) counts.DIVERGENT++;
    else counts.OTHER++;
    rows.push({
        file: path.relative(ROOT, file).replace(/\\/g, '/'),
        status,
        mirrors: mirrors.join(', '),
    });
}

console.log(`Parity Report (${rows.length} mirrored files)`);
console.log(`  FAITHFUL: ${counts.FAITHFUL}  MISSING: ${counts.MISSING}  DIVERGENT: ${counts.DIVERGENT}  OTHER: ${counts.OTHER}`);
for (const r of rows) {
    console.log(`  [${r.status}] ${r.file} <- ${r.mirrors}`);
}

if (process.argv.includes('--strict') && counts.OTHER > 0) {
    process.exit(1);
}
