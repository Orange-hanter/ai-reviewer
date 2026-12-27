/**
 * Parity: Rust ↔ JS-копии для lib/cues.mjs и lib/brief.mjs.
 *
 * Запуск: node rust/parity/cues.parity.mjs   (требует cargo build)
 *
 * Входы псевдослучайные с фиксированным seed: диффы из строк с рискованными конструкциями, факты
 * prescan и графа, перебивки весов, бюджеты окон.
 * Rust-owned, во входы не попадает: содержимое, начинающееся с `++` и `--` (в диффе это `+++` и
 * `---`, JS-копия такие строки пропускает), номер строки в заголовке хунка больше 2^32.
 * Плотность сверяется с допуском 1e-12: `Math.pow` в V8 и `powf` расходятся в последнем бите.
 *
 * Счётчики веток держат от совпадения двух пустых ответов: PARITY_HITS=1 их печатает.
 */

import { existsSync } from 'node:fs';
import { defaultRustBin } from '../../lib/rust-bin.mjs';
import { collectSpans, collectCues, rankSpans, DEFAULT_WEIGHTS, HYPOTHESIS_ROLE, LEXICON } from '../../lib/cues.mjs';
import { buildBriefs, formatBrief, rolesForHypotheses } from '../../lib/brief.mjs';

if (!existsSync(defaultRustBin('cues'))) {
  console.error('нет бинаря cues — сначала cargo build');
  process.exit(1);
}

const failures = [];
let compared = 0;
const hits = {};
const hit = (name, on = true) => { hits[name] = (hits[name] || 0) + (on ? 1 : 0); };

/** Одно и то же через обёртку: JS-копией и бинарём. Возвращает ответ JS. */
function check(label, fn, same = (a, b) => JSON.stringify(a) === JSON.stringify(b)) {
  process.env.AI_REVIEWER_CUES_FORCE_JS = '1';
  const js = fn();
  delete process.env.AI_REVIEWER_CUES_FORCE_JS;
  const rust = fn();
  compared += 1;
  if (!same(js, rust)) {
    failures.push(`${label}\n    js:   ${JSON.stringify(js)?.slice(0, 700)}\n    rust: ${JSON.stringify(rust)?.slice(0, 700)}`);
  }
  return js;
}
const sameRank = (a, b) => a.length === b.length && a.every((x, i) => {
  const { density: dx, ...restX } = x;
  const { density: dy, ...restY } = b[i];
  return Math.abs(dx - dy) <= 1e-12 * Math.max(1, Math.abs(dx)) && JSON.stringify(restX) === JSON.stringify(restY);
});

let state = 20261228;
const rnd = () => {
  state = (state + 0x6d2b79f5) | 0;
  let t = Math.imul(state ^ (state >>> 15), 1 | state);
  t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
  return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
};
const pick = (list) => list[Math.floor(rnd() * list.length)];
const many = (min, max, fn) => Array.from({ length: min + Math.floor(rnd() * (max - min + 1)) }, fn);

const FILES = ['src/a.ts', './src/b.ts', 'tests/test_a.py', 'web/x.spec.js', 'docs/readme.md', 'conf/app.yaml', 'имя/файл.go', 'ops/deploy.sh', 'conftest.py'];
// Строки-приманки для лексикона: их только разбирают регексами, ничего не выполняется.
const LINES = [
  '', '  ', '}', 'const total = items.length - 1;', '  if (user == null) {', '    return res.status(403).end();',
  'try { await run(); } catch (e) { }', 'throw new Error("нет прав")', 'db.execute("SELECT * FROM t")', 'eval(input)',
  'def handler(self, request):', 'export async function load(id) {', 'func Close(w io.Writer) error {', 'export { a, b }',
  'for i in range(len(xs)):', 'items[ i + 1 ]', 'API_KEY = os.environ["TOKEN"]', 'with open(path) as f:', 'unless user.is_staff',
  'SetTimeout(() => {}, 0)', 'data?.value!.x', 'raise PermissionDenied', 'yaml.load(text)', 'привет, мир 😀', 'abort 401 unless allowed_to?',
  'class Order(Base):', 'переменная = None', '\treturn nil, err', 'x'.repeat(300), `if (${'условие && '.repeat(30)}ok) {`, 'if (x) throw e;\r', '} else {',
];
const line = () => pick(LINES);

function section(file) {
  const out = [`diff --git a/${file} b/${file}`, `--- a/${file}`, `+++ b/${file}`];
  for (const at of many(1, 3, () => pick([0, 1, 7, 120]))) {
    out.push(`@@ -${at}${rnd() < 0.5 ? ',3' : ''} +${at}${rnd() < 0.5 ? ',9' : ''} @@${rnd() < 0.5 ? ' func main() {' : ''}`);
    if (rnd() < 0.15) {
      // Перемещённый код: одни и те же строки в «-» и «+».
      const moved = many(2, 5, line);
      out.push(...moved.map((l) => `-${l}`), ...moved.map((l) => `+${l}`));
      continue;
    }
    out.push(...many(0, 9, () => `${pick(['+', '+', '+', ' ', '-'])}${line()}`));
    if (rnd() < 0.2) out.push('\\ No newline at end of file');
  }
  return out.join('\n') + (rnd() < 0.3 ? '\n' : '');
}

const fact = () => ({
  file: pick([...FILES, undefined, null]),
  line: pick([1, 3, 8, 121, '7', null, undefined, 'нет']),
  title: pick(['eslint: no-x', '', undefined, 'т'.repeat(250)]),
  ruleId: pick(['no-x', undefined]),
  caller: pick(['run', '', undefined]),
  symbol: pick(['sym', undefined]),
  crossCommunity: pick([true, false, undefined]),
});
const CLASS = { ts: 'logic', py: 'logic', js: 'logic', go: 'logic', md: 'docs', yaml: 'config', sh: 'skip' };
const fileClass = (f) => CLASS[f.split('.').pop()];

for (let i = 0; i < 400; i += 1) {
  const files = FILES.filter(() => rnd() < 0.4);
  const sections = new Map(files.map((f) => [f, section(f)]));
  const spans = check(`collectSpans #${i}`, () => collectSpans(sections));
  hit('спан с добавленным и удалённым', spans.some((s) => s.added && s.removed));

  const facts = {
    ...(rnd() < 0.7 ? { fileClass } : {}),
    ...(rnd() < 0.5 ? { sensitive: /(?:^|\/)ops\// } : {}),
    addedPaths: rnd() < 0.5 ? new Set(['src/a.ts']) : ['tests/test_a.py'],
    ...(rnd() < 0.5 ? { priorPaths: ['src/a.ts'] } : {}),
    prescan: many(0, 4, fact),
    blast: many(0, 4, fact),
    ...(rnd() < 0.3 ? { weights: { 'shape:guard-insert': 0, 'lex:secret': 0.5, 'lex:authz': NaN, 'prescan:hit': NaN, 'api:exported-changed': -2 } } : {}),
    ...(rnd() < 0.3 ? { factors: { 'path:test': 1, 'path:docs': 0.0625, 'path:config': NaN } } : {}),
  };
  const cued = check(`collectCues #${i}`, () => collectCues(spans, facts));
  for (const s of cued) for (const c of s.cues) hit(`признак ${c.key}`);
  hit('дробный скор', cued.some((s) => !Number.isInteger(s.score)));

  const effortExponent = pick([undefined, 0, 0.5, 1]);
  const ranked = check(`rankSpans #${i}`, () => rankSpans(cued, { effortExponent }), sameRank);

  const opts = {
    ...(rnd() < 0.6 ? { baseMargin: pick([10, 40, 7.5]) } : {}),
    ...(rnd() < 0.4 ? { minMargin: pick([0, 8, 20]) } : {}),
    ...(rnd() < 0.3 ? { maxMargin: pick([25, 60]) } : {}),
    ...(rnd() < 0.3 ? { budget: pick([0, 33, 500]) } : {}),
    ...(rnd() < 0.3 ? { maxCues: pick([0, 2]) } : {}),
    ...(rnd() < 0.7 ? { fileClass } : {}),
    ...(rnd() < 0.5 ? { sensitive: /(?:^|\/)ops\// } : {}),
  };
  const briefs = check(`buildBriefs #${i}`, () => buildBriefs(ranked, opts));
  hit('наряд blocking', briefs.some((b) => b.stakes === 'blocking'));
  hit('наряд без окна', briefs.some((b) => b.contextMargin === 0));
  hit('окна разные', new Set(briefs.map((b) => b.contextMargin)).size > 2);
  if (i % 8 === 0) for (const b of briefs) check(`formatBrief #${i}`, () => formatBrief(b));
}

const names = [...Object.keys(HYPOTHESIS_ROLE), 'неизвестная', 'toString'];
for (let i = 0; i < 40; i += 1) {
  const list = names.filter(() => rnd() < 0.2);
  hit('роли', check(`rolesForHypotheses ${list}`, () => rolesForHypotheses(list)).length > 1);
}
// Точная половина в округлении: 1/√1024 = 0.03125 → 0.0313, как у Number.toFixed.
for (const [score, effort] of [[1, 1024], [3, 1024], [5, 1024], [1, 256]]) {
  const span = { file: 'a.ts', startLine: 1, endLine: effort, effort, score, density: score / Math.sqrt(effort), index: 0, cues: [] };
  check(`toFixed ${score}/${effort}`, () => buildBriefs([span]));
}
check('пустые входы', () => [collectSpans(new Map()), collectCues([], {}), rankSpans([]), buildBriefs([])]);

for (const key of [...Object.keys(DEFAULT_WEIGHTS), ...LEXICON.map((e) => `lex:${e.key}`),
  'path:test', 'path:docs', 'path:config', 'path:sensitive', 'shape:move-symmetry']) hit(`признак ${key}`, false);
const idle = Object.entries(hits).filter(([, n]) => !n).map(([name]) => name);
if (process.env.PARITY_HITS === '1') console.log(hits);
if (idle.length) failures.push(`ветки не сработали ни разу: ${idle.join(', ')}`);
if (failures.length) {
  console.error(`✗ cues: расхождений ${failures.length} из ${compared}`);
  for (const f of failures.slice(0, 15)) console.error(`  ${f}`);
  process.exit(1);
}
console.log(`✓ cues: ${compared} сверок, расхождений нет`);
