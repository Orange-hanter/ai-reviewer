/**
 * Parity: Rust ↔ JS-копии для lib/feedback.mjs и lib/feedback-schema.mjs.
 *
 * Запуск: node rust/parity/feedback.parity.mjs   (требует cargo build)
 *
 * Входы псевдослучайные с фиксированным seed: строки журнала разных версий с полями чужих типов,
 * инлайны старого и нового формата, реакции, метки, футеры sticky, в том числе обрезанные.
 * Rust-owned, во входы не попадает: два футера в одном sticky (JS берёт первый, даже если это
 * цитата в тексте находки) и футер без `-->` (JS его не читает), непарный суррогат (в Rust это
 * U+FFFD), запись без `ts` и заголовок находки не строкой (JS падает на рендере), сбор без `repo`
 * (harvest без него не запускается).
 *
 * Счётчики веток держат от совпадения двух пустых ответов: PARITY_HITS=1 их печатает.
 */

import { existsSync } from 'node:fs';
import { mkdtemp, readFile, readdir, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { defaultRustBin } from '../../lib/rust-bin.mjs';
import { MARKERS } from '../../lib/constants.mjs';
import * as F from '../../lib/feedback.mjs';
import { migrateFeedbackText, normalizeFeedbackEntry } from '../../lib/feedback-schema.mjs';

if (!existsSync(defaultRustBin('feedback'))) {
  console.error('нет бинаря feedback — сначала cargo build');
  process.exit(1);
}
const forceJs = (on) => {
  if (on) process.env.AI_REVIEWER_FEEDBACK_FORCE_JS = '1'; else delete process.env.AI_REVIEWER_FEEDBACK_FORCE_JS;
};

const failures = [];
let compared = 0;
const hits = {};
const hit = (name, on = true) => { hits[name] = (hits[name] || 0) + (on ? 1 : 0); };

function compare(label, rust, js) {
  compared += 1;
  // Метка времени — часы процесса; порядок ключей сверяется: он попадает в журнал.
  const flat = (v) => JSON.stringify(v)?.replace(/"ts":"20\d\d-[^"]+Z"/g, '"ts":"now"');
  if (flat(js) !== flat(rust)) failures.push(`${label}\n    js:   ${flat(js)?.slice(0, 700)}\n    rust: ${flat(rust)?.slice(0, 700)}`);
}
/** Одно и то же через обёртку: JS-копией и бинарём. Возвращает ответ JS. */
function check(label, fn) {
  forceJs(true);
  const js = fn();
  forceJs(false);
  compare(label, fn(), js);
  return js;
}
async function checkAsync(label, fn) {
  forceJs(true);
  const js = await fn();
  forceJs(false);
  compare(label, await fn(), js);
  return js;
}

let state = 20261226;
const rnd = () => {
  state = (state + 0x6d2b79f5) | 0;
  let t = Math.imul(state ^ (state >>> 15), 1 | state);
  t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
  return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
};
const pick = (list) => list[Math.floor(rnd() * list.length)];
const many = (max, fn) => Array.from({ length: Math.floor(rnd() * (max + 1)) }, fn);
/** Обычно значение верного вида, изредка — чужое. */
const mostly = (good, odd, p = 0.12) => (rnd() < p ? pick(odd) : pick(good));

const ODD = [undefined, null, '', 0, false, true, 'x', 1.5, {}, []];
const TITLES = ['гонка', 'SQL injection risk', 'Unsafe  eval()!', '  a — b  ', 'İx', 'a'.repeat(70), '😀😀', '-', 'x|y', 'no', 'K=1'];
const FILES = ['server/a.ts', 'app/x y.ts', 'имя.ts', '../a.ts'];
const LINES = [1, 2, 42, '7', 0, -3, 2.5, 1e21, null, undefined, '/../../x', '😀', '9'.repeat(70), true];
const USERS = ['dev', 'eve', 'Ünï'];
const finding = () => ({
  file: mostly(FILES, ['', null, undefined]),
  line: pick(LINES),
  severity: mostly(['critical', 'major', 'minor', 'nit'], ['blocker', null, undefined, 1]),
  title: mostly(TITLES, ['', null, undefined]),
  model: pick([undefined, '', 'glm-5.2', 'm (v2)']),
  body: pick([undefined, 'текст\nв две строки \u2028 "q"']),
});
const entry = () => ({
  schemaVersion: mostly([undefined, 1], [null, '1', 2, 'x', [1]]),
  ts: pick(['2026-07-05T00:00:00.000Z', '2026-07-05']),
  repo: mostly(['o/r', 'o/r2'], ODD),
  pr: mostly([1, 2, '7'], [0, -1, 1.5, 'x', null, undefined, [3]]),
  source: mostly(['label', 'reaction'], ODD),
  signal: mostly(['fp', 'tp'], ODD),
  label: pick([undefined, 'ai-review-fp', '']),
  reaction: pick([undefined, '+1', '-1']),
  user: mostly([undefined, ...USERS], ['', null, 5]),
  commentId: mostly([undefined, 9, 10], ['12', 'x', null, 0]),
  extra: pick([undefined, undefined, { a: 1 }]),
  finding: rnd() < 0.08 ? pick([null, undefined, 'text', []]) : finding(),
});
/** Массив в шаблонной строке общий js_to_string пишет иначе, чем JS; в журнале его не бывает. */
const rendered = (e) => !['repo', 'pr', 'source', 'signal'].some((key) => Array.isArray(e[key]));
const HEADS = ['**major: гонка**', '**critical (m (v2)): leak**', '**nit(m):\u00a0a\nb **', '🟠 **minor \ufeff(a): b): c**', '**blocker: x**', '**major:**',
  '**major (m\u2028n): x**', '**major (m\rn): x**', '**major (): x**', '** major: x**', '**critical: a** (b): **nit: c**', '**major (a): b**(c): d**'];
const comment = () => ({
  id: mostly([1, 2, 3], ['4', undefined, null]),
  path: mostly(FILES, ['', null, undefined]),
  line: pick(LINES),
  original_line: pick(LINES),
  body: rnd() < 0.1
    ? pick([undefined, null, '', 5, `> ${MARKERS.inline}\n**major: x**`])
    : `${MARKERS.inline}\n${many(4, () => pick(HEADS)).join(pick(['\n\n---\n\n', ' ', '']))}`,
  user: rnd() < 0.1 ? pick([undefined, null, {}]) : { login: pick(['github-actions[bot]', 'GitHub-Actions[bot]', 'eve']), type: pick(['Bot', 'Bot', 'User', undefined]), id: 1 },
  html_url: 'не для моста',
});
const reaction = () => ({ content: pick(['+1', '-1', '-1', 'eyes', undefined]), user: pick([undefined, null, {}, { login: 'dev' }, { login: 'eve' }]) });

for (let i = 0; i < 260; i += 1) {
  const rows = many(5, entry);
  for (const row of rows) {
    const n = check(`normalize #${i}`, () => normalizeFeedbackEntry(row));
    hit('запись принята', n);
    hit('запись отвергнута', !n);
  }
  check(`normalize мусор #${i}`, () => normalizeFeedbackEntry(pick([...ODD])));

  const lines = rows.map((r) => JSON.stringify(r));
  if (rnd() < 0.4) lines.splice(Math.floor(rnd() * lines.length), 0, pick(['not-json', '', '  ', 'null', '[]', '{"pr":1']));
  const text = lines.join(pick(['\n', '\n', '\r\n'])) + pick(['', '\n', '\n\n']);
  const migrated = check(`migrate #${i}`, () => migrateFeedbackText(text));
  hit('migrate: есть переписанные', migrated.stats.migrated);
  hit('migrate: есть битые', migrated.stats.invalid);
  hit('migrate: повторный прогон ничего не меняет', check(`migrate×2 #${i}`, () => migrateFeedbackText(migrated.text)).text === migrated.text);

  const c = comment();
  hit('несколько находок в инлайне', check(`commentFindings #${i} ${JSON.stringify(c.body)}`, () => F.parseReviewCommentFindings(c)).length > 1);

  const footer = JSON.stringify({ findings: rnd() < 0.1 ? pick([null, {}, 'x']) : many(4, finding), sha: 'abc' });
  const cut = rnd() < 0.3 ? footer.slice(0, Math.floor(rnd() * footer.length)) : footer;
  // Разрезанный эмодзи — непарный суррогат, см. Rust-owned.
  const body = pick(['', `${MARKERS.review}\nтекст\n`]) + (rnd() < 0.05 ? '' : `<!-- ${MARKERS.dataKey}${cut.replace(/[\ud800-\udbff]$/, '')} -->`);
  const sticky = check(`stickyFindings #${i} ${body}`, () => F.parseStickyFindings(body));
  hit('футер отремонтирован', sticky.length && cut !== footer);

  const comments = many(4, comment);
  const input = {
    repo: 'o/r',
    pr: pick([7, '7']),
    labels: pick([undefined, [], ['ai-review-fp'], [{ name: 'x' }, { name: 'ai-review-fp' }], [{ name: 'свой' }]]),
    inlineComments: comments,
    stickyFindings: pick([undefined, sticky]),
    reactionsByCommentId: new Map(comments.map((x) => [String(x.id), many(3, reaction)])),
    fpLabel: pick([undefined, 'свой']),
    trustedAuthors: pick([undefined, [], ['github-actions[bot]'], ['github-actions[bot]', 'eve']]),
  };
  const collected = check(`collect #${i}`, () => F.collectFeedbackEntries(input));
  hit('записи по реакциям', collected.some((e) => e.source === 'reaction'));
  hit('записи по метке', collected.some((e) => e.source === 'label'));

  const incoming = [...collected, ...rows.filter(rendered), ...(collected.length ? [pick(collected)] : [])];
  const existing = pick([undefined, [], incoming.filter(() => rnd() < 0.5)]);
  const merged = check(`dedupe #${i}`, () => F.dedupeFeedbackEntries(existing, incoming));
  hit('дубль отброшен', merged.length < (existing?.length ?? 0) + incoming.length);

  for (const e of incoming) {
    const id = check(`candidate #${i}`, () => F.buildFixtureCandidate(e))?.suggestedId;
    hit('кандидат с хэшем', /-h[0-9a-f]{8}-/.test(id));
    hit('id обрезан до 64', id?.length === 64);
    check(`dedupeKey #${i}`, () => F.feedbackDedupeKey(e));
    hit('markdown без кандидата', check(`markdown #${i}`, () => F.formatFeedbackMarkdown(e, pick(['dir']))).includes('no fixture'));
  }
  check(`findingKey #${i}`, () => F.findingKey(rows[0]?.finding || {}));
  const report = {
    pr: 7, repo: 'o/r', newEntries: merged.slice(0, 3), persistedEntries: pick([undefined, null, 0, 2]), totalInLog: merged.length,
    candidatesWritten: 1, warnings: pick([undefined, [], ['w1', 'w2']]), writeErrors: pick([undefined, [], ['JSONL: x']]),
  };
  hit('отчёт с предупреждениями', check(`report #${i}`, () => F.formatHarvestReport(report)).includes('Warnings:'));
}

// Файлы: журнал, кандидаты и markdown после одного и того же harvest.
for (let i = 0; i < 25; i += 1) {
  const comments = many(5, comment).map((c, n) => ({ ...c, id: n + 1 }));
  const reactions = comments.map(() => many(2, reaction));
  const stickyBody = `${MARKERS.review}\n<!-- ${MARKERS.dataKey}${JSON.stringify({ findings: many(3, finding) })} -->`;
  const old = many(3, entry).map((e) => JSON.stringify(e)).concat(pick([[], ['{bad}']])).join('\n');
  const login = pick(['github-actions[bot]', 'github-actions[bot]', 'eve']);
  const labels = pick([[], [{ name: 'ai-review-fp' }]]);
  const r = await checkAsync(`harvest #${i}`, async () => {
    const dir = await mkdtemp(join(tmpdir(), 'feedback-parity-'));
    try {
      await writeFile(join(dir, 'log.jsonl'), old);
      const logs = [];
      const result = await F.harvestFeedback({
        github: { repo: 'o/r', prNumber: 7 },
        feedback: {
          trustedAuthors: 'github-actions[bot]', label: 'ai-review-fp', write: true, writeCandidates: true, appendMarkdown: true,
          logFile: join(dir, 'log.jsonl'), candidatesDir: join(dir, 'cand'), mdPath: join(dir, 'fp.md'),
        },
      }, {
        listIssueLabels: async () => labels,
        listInlineComments: async () => comments,
        readStickyReview: async () => ({ body: stickyBody, user: { login, type: 'Bot' } }),
        listPullCommentReactions: async (id) => reactions[id - 1],
      }, { log: (s) => logs.push(s) });
      const read = (name) => readFile(join(dir, name), 'utf8').catch(() => null);
      const names = (await readdir(join(dir, 'cand')).catch(() => [])).sort();
      const now = (s) => s?.replaceAll(dir, 'DIR').replaceAll(new Date().toISOString().slice(0, 10), 'сегодня').replace(/сегодняT[\d:.]+Z/g, 'now');
      return {
        result,
        // Текст ошибки разбора — от serde, а не от V8.
        logs: logs.map((s) => s.replace(/(corrupt line \d+: ).*/s, '$1…')),
        log: now(await read('log.jsonl')),
        md: now(await read('fp.md')),
        candidates: await Promise.all(names.map(async (n) => [n, now(await read(`cand/${n}`))])),
      };
    } finally {
      await rm(dir, { recursive: true });
    }
  });
  hit('harvest: кандидаты записаны', r.candidates.length);
  hit('harvest: битая строка журнала', r.logs.some((s) => s.includes('corrupt')));
  hit('harvest: предупреждение', r.result.warnings.length);
}

const idle = Object.entries(hits).filter(([, n]) => !n).map(([name]) => name);
if (process.env.PARITY_HITS === '1') console.log(hits);
if (idle.length) failures.push(`ветки не сработали ни разу: ${idle.join(', ')}`);
if (failures.length) {
  console.error(`✗ feedback: расхождений ${failures.length} из ${compared}`);
  for (const f of failures.slice(0, 15)) console.error(`  ${f}`);
  process.exit(1);
}
console.log(`✓ feedback: ${compared} сверок, расхождений нет`);
