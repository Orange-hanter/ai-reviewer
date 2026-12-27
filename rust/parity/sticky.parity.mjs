/**
 * Parity: Rust ↔ JS-копии решений над комментариями PR — lib/github.mjs и
 * `extractStickyFooterRaw` из lib/constants.mjs.
 *
 * Запуск: node rust/parity/sticky.parity.mjs   (требует cargo build)
 *
 * Входы псевдослучайные с фиксированным seed: тела с настоящими, процитированными, обрезанными и
 * перенесёнными футерами, комментарии от своих и чужих авторов, узлы нитей.
 * Rust-owned, во входы не попадает: непарный суррогат (в Rust — U+FFFD).
 *
 * Счётчики веток держат от совпадения двух пустых ответов: PARITY_HITS=1 их печатает.
 */

import { existsSync } from 'node:fs';
import { defaultRustBin } from '../../lib/rust-bin.mjs';
import { MARKERS, extractStickyFooterRaw } from '../../lib/constants.mjs';
import {
  carryPrior, findOwnSticky, openReviewThreads, planStaleInline, priorDataFromSticky,
} from '../../lib/github.mjs';

if (!existsSync(defaultRustBin('sticky'))) {
  console.error('нет бинаря sticky — сначала cargo build');
  process.exit(1);
}

const failures = [];
let compared = 0;
const hits = {};
const hit = (name, on = true) => { hits[name] = (hits[name] || 0) + (on ? 1 : 0); };

/** Одно и то же через обёртку: JS-копией и бинарём. Возвращает ответ JS. */
function check(label, fn) {
  process.env.AI_REVIEWER_STICKY_FORCE_JS = '1';
  const js = fn();
  delete process.env.AI_REVIEWER_STICKY_FORCE_JS;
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

const PRIOR_KEY = `${MARKERS.ns}-prior-data:`;
const finding = () => pick([
  () => ({ file: pick(['src/a.ts', 'имя.py', '']), line: pick([1, 2.5, null, 1e21]), title: pick(['гонка', '--> конец', '<!-- начало', '😀 " \\ \n\t\u0001']), fp: 'ab' }),
  () => ({ file: 5 }), () => null, () => 'мусор', () => [], () => ({}),
])();
const run = () => pick([{ sha: 'abc', blocked: true, n: rnd() }, { sha: 1 }, null, 'x', { sha: '' }]);
const data = () => pick([
  () => ({ findings: many(6, finding), runs: many(9, run), sha: pick(['abc', 5, null]), runIndex: pick([1, 7, 0, -1, 2.5, '3', null, 2 ** 53, 2 ** 53 - 1]) }),
  () => ({ findings: Array.from({ length: 230 }, (_, i) => ({ file: `f${i}` })), sha: 'много' }),
  () => ({ findings: {}, runs: 'x' }), () => null, () => [], () => 5, () => 'строка', () => ({}),
])();
const json = () => {
  const text = JSON.stringify(data()).replace(/-->/g, '--\\u003e');
  return pick([text, text, text, text.replaceAll('1', '1.0'), text.slice(0, Math.floor(rnd() * text.length)), `${text} -->{"junk"}`, '{битый', '']);
};
const space = () => pick(['', ' ', '\n', '\t \uFEFF', '\u00a0', '\u0085']);
const footer = () => `<!--${space()}${pick([MARKERS.dataKey, MARKERS.dataKey, PRIOR_KEY, 'другой-data:'])}${json()}${space()}${pick(['-->', '-->', '-->', ''])}`;
const TEXT = ['отчёт\n', ' --> ', '<!--', '-->', '`', '\n\n', 'я😀', '\u0085', ' '];
const body = () => many(5, () => (rnd() < 0.5 ? footer() : pick(TEXT))).join('') + pick(['', '', '\n', ' дописано', '\uFEFF']);

for (let i = 0; i < 1500; i += 1) {
  const text = body();
  const raw = check(`footer #${i} ${JSON.stringify(text).slice(0, 300)}`, () => extractStickyFooterRaw(text));
  hit('футер есть', raw != null);
  hit('футера нет', raw == null);
  const prior = check(`prior #${i} ${JSON.stringify(text).slice(0, 300)}`, () => priorDataFromSticky(text));
  hit('прошлые находки', Boolean(prior?.findings.length));
  hit('находок не больше 200', prior?.findings.length === 200);
  hit('история урезана', prior?.runs.length === 5);
  hit('номер прогона', Boolean(prior?.runIndex));
  hit('футер не починить', raw != null && prior === null);
  const note = pick(['сбой', 'сбой', footer(), 'я'.repeat(64_900), `${'x'.repeat(64_000)}`]);
  const carried = check(`carry #${i}`, () => carryPrior(note, text));
  hit('история перенесена', carried.body != null);
  hit('история не поместилась', carried.dropped);
}
for (const odd of [undefined, null, 5, {}, '']) check(`футер из ${odd}`, () => extractStickyFooterRaw(odd));
check('нет sticky', () => priorDataFromSticky(undefined));
check('чужой namespace', () => extractStickyFooterRaw('<!-- x-data:{} -->', { dataKey: 'x-data:' }));

const BOT = 'github-actions[bot]';
const user = () => pick([{ login: BOT, type: 'Bot' }, { login: BOT, type: 'Bot' }, { login: 'GitHub-Actions[bot]' }, { login: BOT, type: 'User' }, { login: 'evil', type: 'User' }, { login: '' }, null, undefined]);
const id = () => pick([1, 2, 3, 4, 5, 12345678901]);
const comment = () => ({
  id: id(),
  user: user(),
  body: pick([MARKERS.review, MARKERS.inline, MARKERS.inline, `> ${MARKERS.review}`, '', null]) + pick(['', '\nтекст']),
  in_reply_to_id: pick([undefined, undefined, null, 0, id()]),
  pull_request_review_id: pick([10, 11, null]),
});
for (let i = 0; i < 500; i += 1) {
  const comments = many(8, comment);
  const trusted = pick([[BOT], [BOT], [], ['evil', BOT]]);
  const own = check(`own #${i}`, () => findOwnSticky(comments, trusted));
  hit('свой sticky', own.index != null);
  hit('чужой маркер', own.foreign.length);
  const plan = check(`stale #${i}`, () => planStaleInline(comments, trusted, [null, 10, 0, '10'][i % 4]));
  hit('инлайн удалить', plan.remove.length);
  hit('инлайн с ответами', plan.kept);
  hit('инлайн чужой', plan.foreign);

  const author = () => pick([{ login: 'github-actions', __typename: 'Bot' }, { login: BOT, __typename: 'Bot' }, { login: 'github-actions', __typename: 'User' }, { login: '', __typename: 'Bot' }, { login: null }, {}, null]);
  const nodes = many(4, () => ({
    id: pick(['T1', undefined]), isResolved: pick([true, false, null, undefined]), path: pick(['a.ts', null]), line: pick([3, null, undefined]),
    comments: pick([undefined, null, { nodes: null }, { nodes: many(3, () => ({ body: pick(['x', undefined, null]), author: author() })) }]),
  }));
  hit('открытая нить', check(`threads #${i}`, () => openReviewThreads(nodes)).length);
}

const idle = Object.entries(hits).filter(([, n]) => !n).map(([name]) => name);
if (process.env.PARITY_HITS === '1') console.log(hits);
if (idle.length) failures.push(`ветки не сработали ни разу: ${idle.join(', ')}`);
if (failures.length) {
  console.error(`✗ sticky: расхождений ${failures.length} из ${compared}`);
  for (const f of failures.slice(0, 15)) console.error(`  ${f}`);
  process.exit(1);
}
console.log(`✓ sticky: ${compared} сверок, расхождений нет`);
