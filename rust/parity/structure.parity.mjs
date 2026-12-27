/**
 * Parity: Rust ↔ JS-копии сборки фактов structure-контура (lib/structure.mjs): свежесть графа,
 * границы сущностей и рёбер, список тест-файлов.
 *
 * Запуск: node rust/parity/structure.parity.mjs   (требует cargo build)
 *
 * Входы псевдослучайные с фиксированным seed. Счётчики веток держат от совпадения двух пустых
 * ответов: PARITY_HITS=1 их печатает.
 */

import { existsSync } from 'node:fs';
import { defaultRustBin } from '../../lib/rust-bin.mjs';
import { applyBoundaries, graphStatus, testSources } from '../../lib/structure.mjs';

if (!existsSync(defaultRustBin('structure'))) {
  console.error('нет бинаря structure — сначала cargo build');
  process.exit(1);
}

const failures = [];
let compared = 0;
const hits = {};
const hit = (name, on) => { hits[name] = (hits[name] || 0) + (on ? 1 : 0); };

/** Одно и то же через обёртку: JS-копией и бинарём. Возвращает ответ JS. */
function check(label, fn) {
  process.env.AI_REVIEWER_STRUCTURE_FORCE_JS = '1';
  const js = fn();
  delete process.env.AI_REVIEWER_STRUCTURE_FORCE_JS;
  const rust = fn();
  compared += 1;
  const [a, b] = [JSON.stringify(js), JSON.stringify(rust)];
  if (a !== b) failures.push(`${label}\n    js:   ${a?.slice(0, 700)}\n    rust: ${b?.slice(0, 700)}`);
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
const many = (max, fn) => Array.from({ length: Math.floor(rnd() * (max + 1)) }, fn);

const SHAS = ['abcdef1', 'abcdef1234567890', 'ABCDEF1', '1234567', 'abc', ''];
for (let i = 0; i < 300; i += 1) {
  const report = pick([
    `# Отчёт\n${pick(['Built from commit:', 'built FROM commit:', 'Built from commit'])}${pick([' ', '', '\n', '\u00a0\uFEFF', '\u0085'])}${pick(['`', ''])}${pick(SHAS)}${pick(['`', ''])}`,
    '', null, 'ничего',
  ]);
  hit(check(`graphStatus #${i} ${JSON.stringify(report)}`, () => graphStatus(report, SHAS[i % 4])), true);
}

const PATHS = ['test/a.mjs', 'src/a.ts', 'src/a.test.ts', 'src/__tests__/b.ts', 'E2E/x.py', 'src/A.Spec.tsx', 'src/latest/x.ts', 'src/ſpec.test', 'имя.test.ts', '😀/test/x', '\uFFFD/test/x', 'tests', 'a.test.b.c', 'a.test.', 'x.teſt.ts', 'x.test.t\ns'];
const ids = ['a', 'b', 'c', 'd', 'нет'];
const entity = () => ({
  observedId: pick(ids), path: pick(PATHS), label: pick(['f()', '', null, undefined]),
  boundaryId: pick(['x', 'y', '', null, undefined]), community: pick([0, 1, '1', null, undefined]),
});
for (let i = 0; i < 600; i += 1) {
  // Факты — JSON: поля со значением undefined в них нет.
  const facts = JSON.parse(JSON.stringify({
    boundaries: pick([undefined, [], [{ kind: 'module', id: 'm' }, { kind: 'repository', id: pick(['repo', '']) }]]),
    entities: many(6, entity),
    dependencies: many(6, () => ({ from: pick(ids), to: pick(ids), crossCommunity: pick([true, false, undefined]), crossBoundary: pick([undefined, true]) })),
    contracts: pick([undefined, many(4, () => ({ entityRef: pick(ids), label: pick([undefined, 'старое']) }))]),
    testCases: pick([undefined, many(4, () => ({ path: pick(PATHS), id: 't' }))]),
    capabilities: { topology: true },
  }));
  const bounded = check(`boundaries #${i}`, () => applyBoundaries(facts));
  hit('ребро через границу', bounded.dependencies.some((d) => d.crossBoundary));
  hit('ребро через сообщество', bounded.dependencies.some((d, n) => d.crossCommunity && !facts.dependencies[n].crossCommunity));
  hit('граница по умолчанию', bounded.entities.some((e) => e.boundaryId === 'boundary:repository'));
  const sources = check(`testSources #${i}`, () => testSources(facts));
  hit('тест-файлы', sources.paths.length);
  hit('имя контракта', sources.contracts.some((c) => c.label === 'f()'));
}
const crowd = { entities: Array.from({ length: 1200 }, (_, i) => ({ observedId: `e${i}`, path: `test/${i}.ts` })) };
hit('предел файлов', check('предел файлов', () => testSources(crowd)).paths.length === 1000);

for (const status of ['fresh', 'stale', 'unknown']) hit(status, false);
const idle = Object.entries(hits).filter(([, n]) => !n).map(([name]) => name);
if (process.env.PARITY_HITS === '1') console.log(hits);
if (idle.length) failures.push(`ветки не сработали ни разу: ${idle.join(', ')}`);
if (failures.length) {
  console.error(`✗ structure: расхождений ${failures.length} из ${compared}`);
  for (const f of failures.slice(0, 15)) console.error(`  ${f}`);
  process.exit(1);
}
console.log(`✓ structure: ${compared} сверок, расхождений нет`);
