/**
 * Parity: Rust ↔ JS-копии для lib/benchmark.mjs.
 *
 * Запуск: node rust/parity/benchmark.parity.mjs   (требует cargo build)
 *
 * Входы: разметка всех кейсов gold/ и gold-public/ и псевдослучайные записи прогонов (seed
 * фиксирован). Rust-owned, во входы не попадает: списки разметки не массивами — JS падает либо
 * перебирает строку посимвольно.
 *
 * Счётчики веток держат от совпадения двух пустых ответов: PARITY_HITS=1 их печатает.
 */

import { existsSync, readFileSync, readdirSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { defaultRustBin } from '../../lib/rust-bin.mjs';
import * as B from '../../lib/benchmark.mjs';

if (!existsSync(defaultRustBin('benchmark'))) {
  console.error('нет бинаря benchmark — сначала cargo build');
  process.exit(1);
}

const failures = [];
let compared = 0;
const hits = {};
const hit = (name, on = true) => { hits[name] = (hits[name] || 0) + (on ? 1 : 0); };

/** Одно и то же через обёртку: JS-копией и бинарём. Возвращает ответ JS. */
function check(label, fn) {
  process.env.AI_REVIEWER_BENCHMARK_FORCE_JS = '1';
  const js = JSON.stringify(fn());
  delete process.env.AI_REVIEWER_BENCHMARK_FORCE_JS;
  const rust = JSON.stringify(fn());
  compared += 1;
  if (js !== rust) failures.push(`${label}\n    js:   ${js?.slice(0, 700)}\n    rust: ${rust?.slice(0, 700)}`);
  return js === undefined ? undefined : JSON.parse(js);
}

let state = 20261228;
const rnd = () => {
  state = (state + 0x6d2b79f5) | 0;
  let t = Math.imul(state ^ (state >>> 15), 1 | state);
  t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
  return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
};
const pick = (list) => list[Math.floor(rnd() * list.length)];
const many = (max, fn) => Array.from({ length: Math.floor(rnd() * (max + 1)) }, fn);

const TITLES = ['SQL injection', ' sql INJECTION риск ', 'Гонка в кэше', 'гонка', 'İstanbul', 'ΟΔΟΣ', '', null, undefined, 42];
const FILES = ['src/a.ts', './src/a.ts', ' src/a.ts ', 'имя.py', '', null, undefined];
const LINES = [1, 5, 8, 9, '12', 0, 2.5, null, undefined, 'нет', true];
const finding = () => ({ file: pick(FILES), line: pick(LINES), title: pick(TITLES), severity: 'major' });
const location = () => pick([
  () => ({ file: pick(FILES), lines: [pick(LINES), pick(LINES)] }),
  () => ({ file: pick(FILES), lines: many(1, () => pick(LINES)) }),
  () => ({ file: pick(FILES), line: pick(LINES) }),
  () => ({ file: pick(FILES) }),
])();
const maybe = (p, make) => (rnd() < p ? make() : {});
// Разметка приходит из JSON-файла: undefined в её списках не бывает.
const expectation = () => JSON.parse(JSON.stringify({
  ...maybe(0.7, () => ({ wouldBlock: pick([true, false, null]) })),
  ...maybe(0.7, () => ({ mustFindTitles: many(3, () => pick(TITLES)) })),
  ...maybe(0.5, () => ({ mustNotFindTitles: many(2, () => pick(TITLES)) })),
  ...maybe(0.7, () => ({ mustFindLocations: many(3, location) })),
  ...maybe(0.3, () => ({ locationTolerance: pick([0, 1, 10, 2.5, null, '5']) })),
}));
const record = () => ({
  ...maybe(0.8, () => ({ id: pick(['case-1', 'case-2', '', 7]) })),
  ...maybe(0.6, () => ({ type: pick(['tp', 'fp', '', null]) })),
  ...maybe(0.15, () => ({ error: pick(['timeout', '']) })),
  ...maybe(0.15, () => ({ unmeasured: pick(['degraded', null]) })),
  ...pick([
    () => ({ meta: { id: pick(['m', undefined]), type: pick(['tp', undefined]), expect: pick([undefined, null, expectation()]) } }),
    () => ({ expect: expectation() }),
    () => ({}),
  ])(),
  ...maybe(0.8, () => ({ findings: many(4, finding) })),
  ...maybe(0.6, () => ({ wouldBlock: pick([true, false, null, 'true']) })),
  ...maybe(0.3, () => ({ code: pick([0, 1, '1']) })),
});

for (let i = 0; i < 300; i += 1) {
  const findings = pick([many(4, finding), many(4, finding), null]);
  const target = pick([location(), location(), location(), null]);
  const tolerance = pick([undefined, null, 0, 1, 3.5, Infinity, '9']);
  hit('попадание в место', check(`locationMatches #${i}`, () => B.locationMatches(findings, target, tolerance)));

  const meta = pick([{ expect: expectation() }, { expect: expectation() }, {}, null]);
  const wouldBlock = pick([true, false]);
  const score = check(`scoreGoldCase #${i}`, () => B.scoreGoldCase(meta, { wouldBlock, findings }));
  for (const key of ['ok', 'wouldBlockMatch']) hit(`оценка: ${key}`, score[key]);
  for (const key of ['mustFindHits', 'mustNotFindViolations', 'locationHits', 'locationMisses']) hit(`оценка: ${key}`, score[key].length);

  const records = many(8, record);
  const scored = records.map((r, n) => check(`scoreFromRecord #${i}.${n}`, () => B.scoreFromRecord(r)));
  hit('запись: прогон упал', scored.some((s) => s.score?.precisionHints[0]?.startsWith('прогон упал')));
  hit('запись: не измерена', scored.some((s) => s.unmeasured));
  const sum = check(`aggregateBenchmark #${i}`, () => B.aggregateBenchmark(scored));
  for (const key of ['recall', 'locationRecall', 'locationCaseRecall', 'wouldBlock', 'precision']) hit(`сводка: ${key}`, sum[key].rate > 0 && sum[key].rate < 1);

  const detailed = pick([null, undefined, { degraded: pick([true, false]), routed: pick([true, false, undefined]), reason: pick(['LLM', '', undefined]) }]);
  hit('прогон не измерен', check(`unmeasuredReason #${i}`, () => B.unmeasuredReason(detailed)));
}

const root = join(dirname(fileURLToPath(import.meta.url)), '../..');
for (const dir of ['gold', 'gold-public']) {
  if (!existsSync(join(root, dir))) continue;
  const runs = [];
  for (const id of readdirSync(join(root, dir)).sort()) {
    const path = join(root, dir, id, 'meta.json');
    if (!existsSync(path)) continue;
    const meta = JSON.parse(readFileSync(path, 'utf8'));
    // Находки по самой разметке: точное попадание и промах на пять строк.
    const findings = (meta.expect?.mustFindLocations || []).map((l, n) => ({ file: l.file, line: (l.lines?.[0] ?? l.line ?? 1) + (n % 2 ? 5 : 0), title: meta.expect.mustFindTitles?.[0] }));
    const score = check(`${dir}/${id}`, () => B.scoreGoldCase(meta, { wouldBlock: true, findings }));
    runs.push({ id, type: meta.type, expect: meta.expect, wouldBlock: true, score });
    hit('разметка gold');
  }
  check(`${dir}: сводка`, () => B.aggregateBenchmark(runs));
}
check('пустые входы', () => [B.aggregateBenchmark(null), B.scoreFromRecord(null), B.locationMatches(null, null)]);

const idle = Object.entries(hits).filter(([, n]) => !n).map(([name]) => name);
if (process.env.PARITY_HITS === '1') console.log(hits);
if (idle.length) failures.push(`ветки не сработали ни разу: ${idle.join(', ')}`);
if (failures.length) {
  console.error(`✗ benchmark: расхождений ${failures.length} из ${compared}`);
  for (const f of failures.slice(0, 15)) console.error(`  ${f}`);
  process.exit(1);
}
console.log(`✓ benchmark: ${compared} сверок, расхождений нет`);
