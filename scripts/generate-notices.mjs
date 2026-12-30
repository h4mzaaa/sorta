#!/usr/bin/env node
// Generates THIRD_PARTY_NOTICES.txt for Sorta from the locked dependency graph.
//
// The canonical generator for this file is `cargo-about` with `about.toml` and
// `about.hbs` (see README.md). When cargo-about is not installed, this plain
// Node.js script produces an equivalent plain-text notice file from the same
// inputs, with no third-party packages and no network access:
//
//   * `cargo metadata --locked --offline --filter-platform x86_64-pc-windows-msvc`
//     resolves the exact crate versions pinned in Cargo.lock.
//   * Each crate's own license files are read from the local cargo registry
//     (`~/.cargo/registry/src/.../<crate>/LICENSE*`), classified by their text,
//     and deduplicated so every license text appears once, followed by the list
//     of crates that use it.
//   * The bundled UI assets with their own licenses (Lucide icons, ISC; Cairo
//     font, SIL OFL 1.1) are appended from the copies kept in `ui/`.
//
// Usage: node scripts/generate-notices.mjs [--report]
//   --report  also print which license texts had more than one distinct variant

import fs from 'node:fs';
import path from 'node:path';
import crypto from 'node:crypto';
import { spawnSync } from 'node:child_process';
import { fileURLToPath } from 'node:url';

const ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
const TARGET = 'x86_64-pc-windows-msvc';
const OUTPUT = path.join(ROOT, 'THIRD_PARTY_NOTICES.txt');
const REPORT = process.argv.includes('--report');
const dumpIndex = process.argv.indexOf('--dump');
const DUMP_ID = dumpIndex > 0 ? process.argv[dumpIndex + 1] : null;

// License ids that must never be used (not GPL-3.0-or-later compatible, or not
// acceptable for a free software project). If one of these shows up, stop.
const FORBIDDEN = [
  'AGPL-3.0-only',
  'AGPL-3.0-or-later',
  'SSPL-1.0',
  'BUSL-1.1',
  'Commons-Clause',
  'Elastic-2.0',
  'OpenSSL',
  'CPAL-1.0',
  'EUPL-1.2',
];

function sha256(text) {
  return crypto.createHash('sha256').update(text).digest('hex');
}

function leafLicenses(expression) {
  // Older crates write dual licenses as "MIT/Apache-2.0" or "BSD-3-Clause/MIT";
  // a slash is not valid SPDX syntax but means the same as OR.
  const tokens = expression
    .replace(/\//g, ' OR ')
    .replace(/\(/g, ' ( ')
    .replace(/\)/g, ' ) ')
    .split(/\s+/)
    .filter(Boolean);
  const ids = new Set();
  for (let i = 0; i < tokens.length; i++) {
    const token = tokens[i];
    if (token === '(' || token === ')' || token === 'OR' || token === 'AND' || token === 'WITH') continue;
    if (tokens[i + 1] === 'WITH' && tokens[i + 2]) {
      ids.add(`${token} WITH ${tokens[i + 2]}`);
      i += 2;
    } else {
      ids.add(token);
    }
  }
  return [...ids];
}

// Lowercased text with comment markers removed, for classification only.
function searchable(text) {
  return text
    .replace(/\/\*+/g, ' ')
    .replace(/\*\//g, ' ')
    .replace(/^\s*(\/\/+|#+|;+|\*+)\s?/gm, '')
    .replace(/\s+/g, ' ')
    .toLowerCase();
}

// Which SPDX license texts does this file contain?
function classify(text) {
  const s = searchable(text);
  const ids = new Set();

  const apache = s.includes('apache license') && s.includes('version 2.0, january 2004');
  if (apache) ids.add('Apache-2.0');
  if (apache && (s.includes('llvm exceptions to the apache 2.0 license') || s.includes('llvm exception'))) {
    ids.add('Apache-2.0 WITH LLVM-exception');
  }
  if (s.includes('gnu general public license') && s.includes('version 3, 29 june 2007')) {
    ids.add('GPL-3.0-or-later');
  }
  if (s.includes('mozilla public license version 2.0') || s.includes('mozilla public license, v. 2.0')) {
    ids.add('MPL-2.0');
  }
  if (s.includes('boost software license - version 1.0') || s.includes('boost software license version 1.0')) {
    ids.add('BSL-1.0');
  }
  if (s.includes('cc0 1.0 universal')) ids.add('CC0-1.0');
  if (s.includes('community data license agreement') && s.includes('permissive') && s.includes('version 2.0')) {
    ids.add('CDLA-Permissive-2.0');
  }
  if (s.includes('unicode license v3') || (s.includes('unicode, inc. license agreement') && s.includes('data files and software'))) {
    ids.add('Unicode-3.0');
  }
  if (s.includes('free and unencumbered software released into the public domain')) ids.add('Unlicense');

  const mitGrant = s.includes('permission is hereby granted, free of charge, to any person obtaining a copy');
  if (mitGrant && !s.includes('boost software license')) {
    if (s.includes('above copyright notice and this permission notice shall be included')) {
      ids.add('MIT');
    } else if (s.includes('without restriction') || s.includes('mit no attribution')) {
      ids.add('MIT-0');
    }
  }

  const bsdGrant = s.includes('redistribution and use in source and binary forms, with or without modification, are permitted');
  if (bsdGrant && (s.includes('neither the name') || s.includes('may not be used to endorse or promote'))) {
    ids.add('BSD-3-Clause');
  }

  const iscGrant = s.includes('permission to use, copy, modify, and/or distribute this software for any purpose with or without fee is hereby granted');
  if (iscGrant && s.includes('provided that the above copyright notice')) ids.add('ISC');
  if (iscGrant && !s.includes('provided that the above copyright notice')) ids.add('0BSD');

  const zlibGrant =
    s.includes("altered source versions must be plainly marked") ||
    (s.includes("this software is provided 'as-is', without any express or implied warranty") &&
      s.includes('permission is granted to anyone to use this software for any purpose'));
  if (zlibGrant) ids.add('Zlib');

  return ids;
}

// Copyright lines of one crate's license file, kept so each crate's notice
// still names its copyright holder even though the license body is printed once.
function copyrightLines(text) {
  const out = [];
  for (const line of text.replace(/\r\n?/g, '\n').split('\n')) {
    const trimmed = line.replace(/^\s*(\/\/+|#+|\*+)\s?/, '').trim();
    // Only real copyright notices: "Copyright (c) ...", "Copyright © ...",
    // "Copyright 2024 ..." or "Copyright HolderName ...". This rejects
    // license-body prose such as "copyright on the Program", "copyright
    // notice that is included ..." or "copyright holder, and you cure ...".
    const notice = /^copyright\s*(\(c\)|©|\d{4})/i.test(trimmed) || /^Copyright\s+[A-Z]/.test(trimmed);
    if (!notice) continue;
    const clean = trimmed.replace(/\s+/g, ' ');
    if (clean.length < 8 || clean.length > 160) continue;
    if (/copyright (notice|license|holder|owner|law|statement)/i.test(clean)) continue;
    if (/\[yyyy\]|\[name of|your name|free software foundation/i.test(clean)) continue;
    if (!out.includes(clean)) out.push(clean);
  }
  return out;
}

// Normalized form used to deduplicate texts that differ only in copyright
// lines (the MIT/BSD/Zlib/ISC grants are identical apart from the holder).
function normalize(text) {
  return text
    .replace(/\r\n?/g, '\n')
    .split('\n')
    .filter((line) => !/^\s*(copyright\b|\(c\)\s|©|portions copyright)/i.test(line))
    .map((line) => line.trimEnd())
    .join('\n')
    .replace(/\n{3,}/g, '\n\n')
    .trim();
}

// Chooses which crate's copy of a license text is printed when several crates
// ship slightly different renderings of the same license. Preference order:
//   1. the widely used SPDX/choosealicense line wrapping for MIT, ISC and Zlib
//      (purely cosmetic: the same grant, wrapped the way most people read it);
//   2. a file that contains only this license (not a combined file that also
//      carries other licenses or unrelated notices);
//   3. a file without comment markers (`//`, `#`, leading `*`);
//   4. the text shipped by the most crates;
//   5. the shorter text, then the hash, so the choice is deterministic.
function textQuality(id, text) {
  const flat = text.replace(/\r\n?/g, '\n');
  const pure = classify(flat).size === 1 ? 1 : 0;
  const clean = !/^\s*(\/\/|#|\*)/m.test(flat) && !flat.includes('/*') ? 1 : 0;
  let canonical = 0;
  if (id === 'MIT') {
    canonical = flat.includes(
      'of this software and associated documentation files (the "Software"), to deal\n' +
        'in the Software without restriction, including without limitation the rights\n' +
        'to use, copy, modify, merge, publish, distribute, sublicense, and/or sell\n' +
        'copies of the Software, and to permit persons to whom the Software is\n' +
        'furnished to do so, subject to the following conditions:\n\n' +
        'The above copyright notice and this permission notice shall be included in all\n' +
        'copies or substantial portions of the Software.',
    )
      ? 1
      : 0;
  } else if (id === 'ISC') {
    canonical = /^(ISC License|Copyright)/.test(flat.trim()) ? 1 : 0;
  } else if (id === 'Zlib') {
    canonical = flat.includes(
      "This software is provided 'as-is', without any express or implied\n" +
        'warranty. In no event will the authors be held liable for any damages\n' +
        'arising from the use of this software.',
    )
      ? 1
      : 0;
  }
  return { canonical, pure, clean };
}

// Best text for a license id: [hash, entry].
function pickWinner(id, bucket) {
  const ranked = [...bucket.entries()].map(([hash, entry]) => ({ hash, entry, q: textQuality(id, entry.text) }));
  ranked.sort((a, b) => {
    if (b.q.canonical !== a.q.canonical) return b.q.canonical - a.q.canonical;
    if (b.q.pure !== a.q.pure) return b.q.pure - a.q.pure;
    if (b.q.clean !== a.q.clean) return b.q.clean - a.q.clean;
    if (b.entry.crates.size !== a.entry.crates.size) return b.entry.crates.size - a.entry.crates.size;
    if (a.entry.text.length !== b.entry.text.length) return a.entry.text.length - b.entry.text.length;
    return a.hash.localeCompare(b.hash);
  });
  return ranked[0];
}

function listLicenseFiles(dir, licenseFile) {
  let names = [];
  try {
    names = fs.readdirSync(dir, { withFileTypes: true });
  } catch {
    return [];
  }
  const files = [];
  for (const entry of names) {
    if (!entry.isFile()) continue;
    if (/^(licen[cs]e|copying|unlicense)/i.test(entry.name)) {
      files.push(entry.name);
    }
  }
  if (licenseFile && !files.includes(licenseFile)) {
    const candidate = path.join(dir, licenseFile);
    if (fs.existsSync(candidate)) files.push(licenseFile);
  }
  return files;
}

function runCargoMetadata() {
  const result = spawnSync(
    'cargo',
    ['metadata', '--format-version', '1', '--locked', '--offline', '--filter-platform', TARGET],
    { cwd: ROOT, encoding: 'utf8', maxBuffer: 96 * 1024 * 1024 },
  );
  if (result.status !== 0) {
    throw new Error(`cargo metadata failed:\n${result.stderr || result.stdout}`);
  }
  return JSON.parse(result.stdout);
}

function main() {
  const meta = runCargoMetadata();
  const byId = new Map(meta.packages.map((pkg) => [pkg.id, pkg]));
  const packages = meta.resolve.nodes
    .map((node) => byId.get(node.id))
    .filter(Boolean)
    .sort((a, b) => a.name.localeCompare(b.name) || a.version.localeCompare(b.version));

  // id -> hash -> { text, crates: Set<name> } and crate -> ids (for reporting)
  const variants = new Map();
  // id -> every crate that declares this license id in its SPDX expression
  const users = new Map();
  const unresolved = [];
  const extraDeclared = new Map();
  const notices = [];
  // crateKey -> copyright lines from the crate's own license files
  const crateCopyright = new Map();

  for (const pkg of packages) {
    const expression = pkg.license || '';
    const ids = leafLicenses(expression);
    if (ids.length === 0) {
      unresolved.push(`${pkg.name} ${pkg.version}: no license expression`);
      continue;
    }
    for (const id of ids) {
      if (FORBIDDEN.includes(id)) {
        throw new Error(`forbidden license ${id} used by ${pkg.name} ${pkg.version}`);
      }
      if (!variants.has(id)) variants.set(id, new Map());
      if (!users.has(id)) users.set(id, new Set());
      users.get(id).add(`${pkg.name} ${pkg.version}`);
    }
    const dir = path.dirname(pkg.manifest_path);
    const files = listLicenseFiles(dir, pkg.license_file);
    const crateKey = `${pkg.name} ${pkg.version}`;
    const found = new Set();
    let rawTexts = 0;
    for (const file of files) {
      if (/^notice/i.test(file)) {
        notices.push(`${pkg.name} ${pkg.version}: ${file}`);
        continue;
      }
      let text;
      try {
        text = fs.readFileSync(path.join(dir, file), 'utf8');
      } catch {
        continue;
      }
      rawTexts++;
      const detected = classify(text);
      for (const id of ids) {
        if (!detected.has(id)) continue;
        const holderKey = `${id}|${crateKey}`;
        if (!crateCopyright.has(holderKey)) crateCopyright.set(holderKey, []);
        const holder = crateCopyright.get(holderKey);
        if (pkg.name === 'sorta') {
          // The workspace crate: the GPL text carries the FSF's own notices,
          // not Sorta's copyright, so state Sorta's notice explicitly.
          const own = 'Copyright (C) 2026 h4mza';
          if (!holder.includes(own)) holder.push(own);
        } else {
          for (const line of copyrightLines(text)) {
            if (holder.length < 3 && !holder.includes(line)) holder.push(line);
          }
        }
        const norm = normalize(text);
        if (norm.length < 20) continue;
        const hash = sha256(norm);
        const bucket = variants.get(id);
        if (!bucket.has(hash)) bucket.set(hash, { text: text.replace(/\r\n?/g, '\n').trim() + '\n', crates: new Set() });
        bucket.get(hash).crates.add(crateKey);
        found.add(id);
      }
      // Other licenses present in the file that the crate does not declare.
      for (const id of detected) {
        if (!ids.includes(id)) extraDeclared.set(`${pkg.name} ${pkg.version}`, `${file}: ${id}`);
      }
    }
    if (rawTexts === 0) {
      // Some crates rely on their repository for license files; their license
      // text comes from another crate with the same SPDX id.
      extraDeclared.set(`${pkg.name} ${pkg.version}`, 'no license file in the crate package');
    }
    for (const id of ids) {
      if (!found.has(id)) unresolved.push(`${pkg.name} ${pkg.version} (${id}): no matching license text in its files`);
    }
  }

  const sections = [...variants.keys()].sort((a, b) => a.localeCompare(b));
  if (DUMP_ID) {
    const bucket = variants.get(DUMP_ID);
    if (!bucket) throw new Error(`unknown license id ${DUMP_ID}`);
    for (const [hash, entry] of bucket) {
      const ids = [...classify(entry.text)].join(',');
      console.log(`--- ${hash.slice(0, 10)} crates=${entry.crates.size} len=${entry.text.length} ids=${ids} first=${[...entry.crates][0]}`);
      for (const line of entry.text.split('\n').filter((l) => l.trim()).slice(0, 8)) {
        console.log('    | ' + line.slice(0, 110));
      }
    }
    return;
  }
  for (const id of sections) {
    const bucket = variants.get(id);
    if (bucket.size === 0) {
      throw new Error(`no license text found for ${id}`);
    }
    if (REPORT && bucket.size > 1) {
      console.error(`[variants] ${id}: ${bucket.size} distinct texts`);
      for (const [hash, entry] of bucket) {
        console.error(`   ${hash.slice(0, 10)} x${entry.crates.size}: ${[...entry.crates].slice(0, 5).join(', ')}`);
      }
    }
  }

  // Every license section needs at least one crate, and every crate must be
  // represented under at least one of its declared licenses.
  const covered = new Set();
  for (const bucket of variants.values()) {
    for (const entry of bucket.values()) for (const crate of entry.crates) covered.add(crate);
  }
  const uncovered = packages
    .map((pkg) => `${pkg.name} ${pkg.version}`)
    .filter((crate) => !covered.has(crate));
  if (uncovered.length > 0) {
    console.error('crates with no license text attached:\n  ' + uncovered.join('\n  '));
  }

  const pkgCount = packages.length;
  const lines = [];
  const rule = '='.repeat(80);
  const thin = '-'.repeat(80);

  lines.push('THIRD-PARTY SOFTWARE NOTICES FOR SORTA');
  lines.push('=======================================');
  lines.push('');
  lines.push(`Sorta ${meta.packages.find((p) => p.name === 'sorta')?.version || ''} - Copyright (C) 2026 h4mza`);
  lines.push('Sorta is free software under the GNU General Public License, version 3 or later.');
  lines.push('The full license text is in LICENSE.txt and is also reproduced in the GPL-3.0-or-later');
  lines.push('section below.');
  lines.push('');
  lines.push('This file lists the third-party software included in or distributed with Sorta,');
  lines.push('with the license text for each license. It is generated from the locked dependency');
  lines.push(`graph (Cargo.lock, target ${TARGET}; ${pkgCount} packages including sorta itself).`);
  lines.push('Each license section lists every crate that declares that license (with the');
  lines.push('copyright notice from its license files), followed by the license text once.');
  lines.push('');
  lines.push('Regenerate with:');
  lines.push('  cargo about generate --locked about.hbs -o THIRD_PARTY_NOTICES.txt   (cargo-about)');
  lines.push('  node scripts/generate-notices.mjs                                    (fallback, no extra tools)');
  lines.push('');

  // Short index first so the file stays navigable.
  lines.push('Index of licenses');
  lines.push(thin);
  const table = sections.map((id) => ({ id, count: users.get(id).size }));
  for (const row of table) {
    lines.push(`  ${row.id.padEnd(38)} ${String(row.count).padStart(3)} crate${row.count === 1 ? '' : 's'}`);
  }
  lines.push('  Lucide icons (ui/icons)                ISC');
  lines.push('  Cairo font (ui/assets/fonts)           SIL OFL 1.1');
  lines.push('');

  for (const id of sections) {
    const { entry: winner } = pickWinner(id, variants.get(id));
    // Every crate that declares this license id is listed, not only the
    // crates whose license file happened to be the printed copy.
    const crates = [...users.get(id)].sort((a, b) => a.localeCompare(b));
    lines.push(rule);
    lines.push(`${id}  (${crates.length} crate${crates.length === 1 ? '' : 's'})`);
    lines.push(rule);
    lines.push('');
    for (const crate of crates) {
      const holder = crateCopyright.get(`${id}|${crate}`);
      lines.push(holder && holder.length > 0 ? `  ${crate} - ${holder.join('; ')}` : `  ${crate}`);
    }
    lines.push('');
    lines.push(winner.text.replace(/\n+$/, ''));
    lines.push('');
  }

  // Bundled non-Rust assets with their own licenses.
  const lucide = fs.readFileSync(path.join(ROOT, 'ui', 'icons', 'LICENSE'), 'utf8').replace(/\r\n?/g, '\n').trim();
  const cairo = fs.readFileSync(path.join(ROOT, 'ui', 'assets', 'fonts', 'OFL-Cairo.txt'), 'utf8').replace(/\r\n?/g, '\n').trim();
  lines.push(rule);
  lines.push('Bundled UI assets');
  lines.push(rule);
  lines.push('');
  lines.push('Lucide icons (static SVG files in ui/icons/), ISC License');
  lines.push('');
  lines.push(lucide);
  lines.push('');
  lines.push(thin);
  lines.push('');
  lines.push('Cairo font (ui/assets/fonts/Cairo-Regular.ttf), SIL Open Font License 1.1');
  lines.push('');
  lines.push(cairo);
  lines.push('');

  const output = lines.join('\n');
  fs.writeFileSync(OUTPUT, output, 'utf8');

  console.log(`wrote ${path.relative(ROOT, OUTPUT)}: ${Buffer.byteLength(output, 'utf8')} bytes, ${output.split('\n').length} lines`);
  console.log(`packages: ${pkgCount}; license sections: ${sections.length}`);
  for (const row of table) console.log(`  ${String(row.count).padStart(3)}  ${row.id}`);
  if (unresolved.length > 0) {
    console.log(`\nnotes (${unresolved.length}) - license text supplied by another crate with the same license:`);
    for (const item of unresolved) console.log('  - ' + item);
  }
  if (extraDeclared.size > 0) {
    console.log(`\npackage notes (${extraDeclared.size}):`);
    for (const [crate, note] of [...extraDeclared.entries()].sort()) console.log(`  - ${crate}: ${note}`);
  }
}

main();
