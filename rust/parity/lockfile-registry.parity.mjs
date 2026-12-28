/**
 * Parity: Rust ↔ JS-копии для lib/lockfile-registry.mjs.
 *
 * Запуск: node rust/parity/lockfile-registry.parity.mjs   (требует cargo build)
 *
 * Входы псевдослучайные с фиксированным seed: строки lockfile из кусков с кавычками, слэшами,
 * схемами, хостами и управляющими символами — для источников важны как раз стыки.
 * Rust-owned, во входы не попадает: непарный суррогат (`"\ud800"` в Rust — U+FFFD); git-адрес, путь
 * которого начинается с цифры (`git@host:22/x`, JS его пропускает).
 *
 * Счётчики веток держат от совпадения двух пустых ответов: PARITY_HITS=1 их печатает.
 */

import { existsSync } from 'node:fs';
import { defaultRustBin } from '../../lib/rust-bin.mjs';
import {
  classifyLockfileValue, parseLockfileRegistries, scanLockfileRegistries, tokenizeLockfileLine,
} from '../../lib/lockfile-registry.mjs';

if (!existsSync(defaultRustBin('lockfile_registry'))) {
  console.error('нет бинаря lockfile_registry — сначала cargo build');
  process.exit(1);
}

const failures = [];
let compared = 0;
const hits = {};
const hit = (name, on = true) => { hits[name] = (hits[name] || 0) + (on ? 1 : 0); };

/** Одно и то же через обёртку: JS-копией и бинарём. Возвращает ответ JS. */
function check(label, fn) {
  process.env.AI_REVIEWER_LOCKFILE_REGISTRY_FORCE_JS = '1';
  const js = fn();
  delete process.env.AI_REVIEWER_LOCKFILE_REGISTRY_FORCE_JS;
  const rust = fn();
  compared += 1;
  const [a, b] = [JSON.stringify(js), JSON.stringify(rust)];
  if (a !== b) failures.push(`${label}\n    js:   ${a?.slice(0, 900)}\n    rust: ${b?.slice(0, 900)}`);
  return js;
}

let state = 20261228;
const rnd = () => {
  state = (state + 0x6d2b79f5) | 0;
  let t = Math.imul(state ^ (state >>> 15), 1 | state);
  t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
  return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
};
const pick = (list) => list[Math.floor(rnd() * list.length)];
const many = (min, max, fn) => Array.from({ length: min + Math.floor(rnd() * (max - min + 1)) }, fn);

const SCHEMES = ['https://', 'http://', 'HTTPS://', 'git+ssh://', 'git+https://', 'ssh://', 'file://', 'ftp://', 'https:', 'http:/', 'x+y.z-1://'];
const HOSTS = ['registry.npmjs.org', 'REGISTRY.yarnpkg.com', 'evil.example', 'my.registry', '127.0.0.1', '[::1]', '0x7f.1', 'пример.рф',
  'xn--e1afmkfd.xn--p1ai', 'registry.npmjs.org.', '', 'a b', 'registry.npmjs.org:443', 'registry.npmjs.org:8443', 'u@evil.example', 'evil%2eexample', 'ſ.example', '1.2.3.4.5', 'a..b', 'a_b.example'];
const PATHS = ['', '/', '/a/-/a-1.0.0.tgz', '/x?y=1#z', '#https://evil.example/y', '\\x', '/я', '/a@1', '?a@b'];
const SPECS = ['github:o/r', 'GITLAB:o/r', 'bitbucket:a/b', 'gist:1', 'git:x', 'git+x:y', 'exec:./b.js', 'patch:left-pad@npm%3A1', 'npm:1.2.3',
  'file:../a', 'file:../../a', 'link:/etc/x', 'link:~/x', 'portal:./x/../../..', 'file:', 'link:a%2e', 'file:.', 'file:a//b/../..', 'ssh:x', 'HTTPS:x',
  'git@github.com:org/repo.git', 'git@github.com:', 'g_1.-@a.b:я', 'git@host:path', '^1.3.0', 'sha512-abc+/==', 'registry.npmjs.org/x'];
const NAMES = ['left-pad@', '@s/x@', '@s/x@npm:', 'a b@', 'имя@', 'resolved', '', '@', '@@', '/left-pad@'];
const url = () => pick(SCHEMES) + pick(HOSTS) + pick(PATHS);
const value = () => (rnd() < 0.4 ? pick(NAMES) : '') + (rnd() < 0.6 ? url() : pick(SPECS)) + (rnd() < 0.05 ? pick(['\u2028x', '\u0085', '\uFEFF', '\u007f', ' ']) : '');
const QUOTES = ['"', '"', '"', "'", ''];
const token = () => {
  const q = pick(QUOTES);
  return q + value() + (rnd() < 0.95 ? q : '');
};
const NOISE = ['"', "'", "''", '\\', '\\"', '\\\\', '\\u002e', '\\/', '\\x', '\u0001', '\t', ',', ':', '{', '}', '[', ']', ' ', 'a', 'я', '😀', '\u2028', '\uFEFF', '\u0085', 'https://evil.example', 'git:'];
const line = () => (rnd() < 0.3
  ? many(0, 14, () => pick(NOISE)).join('')
  : `${pick(['  ', '', '\t'])}${pick(['"resolved": ', 'resolved ', 'resolution: {tarball: ', '"x": ', ''])}${many(1, 3, token).join(pick([', ', ' ', ': ']))}${pick(['', ',', ':', '}', '\r'])}`);
const FUNDING = ['"funding": [', '"funding": {', '{', '}', '},', ']', '],', '"type": "github",', '"url": "https://github.com/sponsors/x"',
  '"https://opencollective.com/x",', '"funding": "https://opencollective.com/x",', '"resolved": "https://evil.example/z.tgz"', '"url": "https://a.b", "resolved": "https://evil.example/y"', '\uFEFF{ '];

const allowed = new Set(['registry.npmjs.org', 'registry.yarnpkg.com', 'my.registry']);
for (let i = 0; i < 2500; i += 1) {
  const v = value();
  const c = check(`classify ${JSON.stringify(v)}`, () => classifyLockfileValue(v, { allowed, lockDir: ['.', 'app', 'a/b', '/'][i % 4] }));
  hit(`класс ${c?.kind ?? 'нет'}`);
}
for (let i = 0; i < 1200; i += 1) {
  const text = line();
  const t = check(`tokenize ${JSON.stringify(text)}`, () => tokenizeLockfileLine(text));
  hit('кавычка без пары', t.unpaired);
  hit('не декодируется', t.values.some((x) => x.value === null));
}
for (let i = 0; i < 400; i += 1) {
  const file = pick(['package-lock.json', 'app/Package-Lock.json', 'yarn.lock', 'pnpm-lock.yaml', 'a/b/pnpm-lock.yaml', 'my-package-lock.json', 'notes.md']);
  const body = many(1, 12, () => `${pick(['+', '+', '+', ' ', '-', '\\'])}${rnd() < 0.3 ? pick(FUNDING) : line()}`);
  const text = [`diff --git a/${file} b/${file}`, `--- a/${file}`, `+++ b/${file}`, `@@ -${i} +${i},9 @@`, ...body, '@@ -90 +95 @@ x', `+${line()}`].join('\n');
  const registries = pick([[], ['Evil.Example'], ['evil.example', 'registry.npmjs.org']]);
  const found = check(`scan #${i}`, () => scanLockfileRegistries(text, { registries }));
  for (const f of found) hit(`находка: ${f.title.split(' — ')[0]}`);
  hit('без находок', !found.length);
  if (i % 10 === 0) check(`scan по секциям #${i}`, () => scanLockfileRegistries('', { registries, sections: new Map([[file, text]]) }));
}
// Предел в 20 находок и записи funding подряд.
const lock = (rows) => ['diff --git a/package-lock.json b/package-lock.json', '@@ -1 +1,99 @@', ...rows.map((r) => `+${r}`)].join('\n');
hit('предел находок', check('предел', () => scanLockfileRegistries(lock(Array.from({ length: 30 }, (_, n) => `"resolved": "https://h${n}.example/x"`)))).length === 20);
for (let i = 0; i < 300; i += 1) {
  const rows = many(1, 9, () => pick(FUNDING));
  hit('funding пропущен', !check(`funding #${i}`, () => scanLockfileRegistries(lock(rows))).length);
}
for (let i = 0; i < 200; i += 1) {
  const raw = many(0, 4, () => pick([...HOSTS, url(), ' ', '\uFEFF'])).join(pick([',', ' , ', ',,']));
  hit('хосты из env', check(`registries ${JSON.stringify(raw)}`, () => parseLockfileRegistries(raw)).length);
}
check('пустые входы', () => [scanLockfileRegistries(''), scanLockfileRegistries(null), parseLockfileRegistries(undefined), tokenizeLockfileLine('')]);

for (const kind of ['ambiguous', 'foreign', 'http', 'scheme', 'git', 'local']) hit(`класс ${kind}`, false);
const idle = Object.entries(hits).filter(([, n]) => !n).map(([name]) => name);
if (process.env.PARITY_HITS === '1') console.log(hits);
if (idle.length) failures.push(`ветки не сработали ни разу: ${idle.join(', ')}`);
if (failures.length) {
  console.error(`✗ lockfile-registry: расхождений ${failures.length} из ${compared}`);
  for (const f of failures.slice(0, 15)) console.error(`  ${f}`);
  process.exit(1);
}
console.log(`✓ lockfile-registry: ${compared} сверок, расхождений нет`);
