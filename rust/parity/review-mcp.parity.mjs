/**
 * Parity: Rust ↔ JS-копии для lib/review-mcp.mjs, lib/review-mcp-handshake.mjs и каталога
 * lib/review-mcp-tools.mjs.
 *
 * Запуск: node rust/parity/review-mcp.parity.mjs   (требует cargo build)
 *
 * Входы псевдослучайные с фиксированным seed: артефакты прогонов с находками, бюджеты, страницы,
 * диффы со сдвинутыми строками.
 * Rust-owned, во входы не попадает: ключи со значением undefined внутри артефакта (JS вписывает их
 * в отпечаток прогона, поэтому он менялся после чтения того же прогона с диска).
 *
 * Счётчики веток держат от совпадения двух пустых ответов: PARITY_HITS=1 их печатает.
 */

import { existsSync } from 'node:fs';
import { defaultRustBin } from '../../lib/rust-bin.mjs';
import { parseDiff } from '../../lib/diff.mjs';
import { findingFingerprint } from '../../lib/findings.mjs';
import { handleReviewMcpHandshake } from '../../lib/review-mcp-handshake.mjs';
import {
  computeReviewJobId, findingsPage, fingerprintCheck, fitPrescan, fitPreview, headShaPrefixMatch,
} from '../../lib/review-mcp.mjs';

if (!existsSync(defaultRustBin('review_mcp'))) {
  console.error('нет бинаря review_mcp — сначала cargo build');
  process.exit(1);
}

const failures = [];
let compared = 0;
const hits = {};
const hit = (name, on = true) => { hits[name] = (hits[name] || 0) + (on ? 1 : 0); };

/** Одно и то же через обёртку: JS-копией и бинарём. Возвращает ответ JS. */
function check(label, fn) {
  process.env.AI_REVIEWER_REVIEW_MCP_FORCE_JS = '1';
  const js = fn();
  delete process.env.AI_REVIEWER_REVIEW_MCP_FORCE_JS;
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

for (const extra of [{ env: {} }, { env: { REVIEW_MCP_EXTRA: '1' } }]) {
  for (const method of ['initialize', 'notifications/initialized', 'ping', 'tools/list', 'resources/list',
    'prompts/list', 'logging/setLevel', 'tools/call', 'нет такого', undefined, 7]) {
    for (const id of [1, 'a', null, undefined, 0]) {
      for (const params of [undefined, {}, { protocolVersion: '2024-11-05' }, { protocolVersion: '' }]) {
        check(`handshake ${method}`, () => {
          const answer = handleReviewMcpHandshake({ id, method, params }, extra);
          return { handled: answer !== undefined, answer };
        });
      }
    }
  }
}
check('handshake: пустой запрос', () => [handleReviewMcpHandshake(null), handleReviewMcpHandshake({})]);

const SHAS = ['abcdef1', 'ABCDEF1234', 'abcdef', 'abcdef1234567890', '', null, undefined, '1234567'];
for (const a of SHAS) for (const b of SHAS) hit('sha совпал', check(`sha ${a} ${b}`, () => headShaPrefixMatch(a, b)));
for (const uncommitted of [true, false, undefined]) {
  check('jobId', () => computeReviewJobId({ headSha: 'abcdef1', uncommitted, diffPath: 'каталог/d.patch', diffHash: 'ff' }));
}

const finding = () => ({
  file: pick(['src/a.ts', 'имя.py', '', null]),
  line: pick([1, 20, '7', 0, null, 'нет', 2.5]),
  severity: pick(['critical', 'major', 'minor', 'nit', 'blocker', null]),
  title: pick(['гонка', 'x'.repeat(260), '', null, 42, 'кавычки " и \\ и \n', '😀'.repeat(20)]),
  body: 'тело не должно попасть в превью',
  fp: pick(['0a1b2c3d4e5f', 'ffeeddccbbaa', null, '']),
  verifierStatus: pick(['confirmed', null]),
  actionabilityScore: pick([0, 3, -1, 2.5, null, '4']),
  prescan: pick([true, false, 'eslint', { rule: 'no-x' }]),
  consensusBlock: pick([true, false]),
});
const artifact = () => pick([
  () => null,
  () => ({}),
  () => ({
    headSha: 'abcdef1', wouldBlock: pick([true, false, null]), swarm: pick([{ strong: true }, {}, null]),
    router: pick([{ route: 'full' }, { route: '' }, null]), counts: pick([{ major: 2, minor: 0 }, null, { note: 'y'.repeat(2000) }]),
    blockers: many(5, finding), findings: many(60, finding),
  }),
])();

for (let i = 0; i < 400; i += 1) {
  const run = artifact();
  const tokenBudget = pick([256, 300, 600, 4000, 32000]);
  const result = pick([
    undefined,
    { degraded: true, reason: pick(['LLM недоступна', '', undefined]), wouldBlock: true },
    { degraded: false, wouldBlock: pick([true, false]), exportResult: { written: pick([[], ['a.sarif', 'r-swarm.json', 'r.json'], ['r-swarm.json']]) } },
  ]);
  const p = check(`fitPreview #${i}`, () => fitPreview({
    artifact: run, result, headSha: 'abcdef1', tokenBudget, jobId: 'j',
  }));
  hit('превью обрезано', p.truncated);
  hit('превью целиком', !p.truncated && p.findingsPreview.length);
  hit('превью с блокерами', p.blockers.length);
  hit('бюджет меньше шапки', Boolean(run?.blockers?.length) && !p.blockers.length);

  const entry = {
    jobId: pick(['j', '']), runFingerprint: 'f', headSha: 'abcdef1', status: pick(['completed', 'degraded', 'running', '']),
    artifact: run ?? undefined,
  };
  const args = {
    offset: pick([undefined, 0, 3, -5, 1e9, '2', 1.5, null]), limit: pick([undefined, 1, 5, 1000, 0, null]),
    file: pick([undefined, 'src/a.ts', '']), severity: pick([undefined, 'major']),
  };
  hit('страница находок', check(`findingsPage #${i}`, () => findingsPage(entry, args)).findings.length);

  const base = {
    kind: 'review_prescan', protocolVersion: 1, status: 'completed', headSha: 'abcdef1', scanned: 3, lintableTotal: 4,
    truncated: pick([true, false]), skipped: 0, byTool: pick([{ eslint: 1 }, undefined]), error: undefined, findings: [],
  };
  const scan = check(`fitPrescan #${i}`, () => fitPrescan(base, run?.findings ?? [], tokenBudget));
  hit('prescan обрезан', scan.truncated && !base.truncated);

  const lines = Array.from({ length: 12 }, () => pick(['+const a = 1;', '+  return x;', '+', '+   ', ' контекст', '+const  a =  1;']));
  const { files } = parseDiff(['diff --git a/m.ts b/m.ts', '--- a/m.ts', '+++ b/m.ts', '@@ -1,2 +1,12 @@', ...lines].join('\n'));
  const at = 1 + Math.floor(rnd() * 14);
  const priorFp = pick([findingFingerprint(files.get('m.ts'), at) || '0123', findingFingerprint(files.get('m.ts'), 3) || 'ff', 'нет']);
  const ask = { file: pick(['m.ts', 'm.ts', 'm.ts', 'другой.ts']), line: at, priorFp };
  const answer = check(`fingerprintCheck #${i}`, () => fingerprintCheck(files, ask));
  hit(`отпечаток: ${answer.status}`);
  hit('отпечаток: строка сдвинулась', answer.status === 'still_present' && answer.line !== at);
}
for (const status of ['still_present', 'stale', 'unknown_line']) hit(`отпечаток: ${status}`, false);

const idle = Object.entries(hits).filter(([, n]) => !n).map(([name]) => name);
if (process.env.PARITY_HITS === '1') console.log(hits);
if (idle.length) failures.push(`ветки не сработали ни разу: ${idle.join(', ')}`);
if (failures.length) {
  console.error(`✗ review-mcp: расхождений ${failures.length} из ${compared}`);
  for (const f of failures.slice(0, 15)) console.error(`  ${f}`);
  process.exit(1);
}
console.log(`✓ review-mcp: ${compared} сверок, расхождений нет`);
