/**
 * Parity: Rust ↔ JS-копии для модулей вокруг гейта — fp-patterns, absent-path, FP-фильтр
 * (lib/findings.mjs), blast-findings, context-window, triage, cost, icons, prompt-layout, swarm.
 *
 * Запуск: node rust/parity/gate-modules.parity.mjs   (требует cargo build)
 *
 * Сравнение идёт через обёртки: AI_REVIEWER_<MOD>_FORCE_JS читается на каждый вызов. Сверяется
 * JSON.stringify результата — и порядок ключей тоже: находки и снимки уходят в артефакт.
 *
 * Корпус: строковые литералы тестов движка и fixtures (в них живые тексты находок, под которые
 * писались паттерны), исходники самого репозитория и псевдослучайные входы с фиксированным seed.
 */
import assert from 'node:assert/strict';
import { existsSync, readdirSync, readFileSync } from 'node:fs';
import { dirname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { defaultRustBin, rustModule } from '../../lib/rust-bin.mjs';
import { getFpPatterns, matchFpPatterns, parseFpPatternsText } from '../../lib/fp-patterns.mjs';
import { buildRepoPathIndex, findAbsentButExistingPath, resolveMentionedPath } from '../../lib/absent-path.mjs';
import { filterFalsePositiveFindings } from '../../lib/findings.mjs';
import { emitBlastRadiusFindings, parseBlastDependents } from '../../lib/blast-findings.mjs';
import {
  anyExportsUnderOtherName, buildVerifierFileContents, exportedUnderOtherName, findCallLines, symbolMention,
  windowChunkFileContents, windowFileEntry,
} from '../../lib/context-window.mjs';
import { buildTriageContext, decideAutoTriage } from '../../lib/triage.mjs';
import { createCostTracker, efficiencyMetrics, estimateCost, loadPriceMap, usageEventFields } from '../../lib/cost.mjs';
import { ICON_FILES, iconize } from '../../lib/icons.mjs';
import { sharedPrefixAdvisor, sharedPrefixAggregator, sharedPrefixChars } from '../../lib/prompt-layout.mjs';
import { buildSwarmVerdict, suggestedScopeFiles } from '../../lib/swarm.mjs';
import { MARKERS } from '../../lib/constants.mjs';

const ROOT = resolve(dirname(fileURLToPath(import.meta.url)), '../..');
const MODULES = ['fp_filter', 'blast_findings', 'context_window', 'triage', 'cost', 'icons', 'prompt_layout', 'export'];
for (const name of MODULES) {
  if (!existsSync(defaultRustBin(name))) {
    console.error(`нет бинаря ${name} — сначала cargo build`);
    process.exit(1);
  }
}

function side(forceJs, fn) {
  for (const name of MODULES) {
    const key = `AI_REVIEWER_${name.toUpperCase()}_FORCE_JS`;
    if (forceJs) process.env[key] = '1'; else delete process.env[key];
  }
  try {
    return { value: JSON.stringify(fn(), (_, v) => (v instanceof Set || v instanceof Map ? [...v] : v)) };
  } catch (error) {
    return { error: error.message };
  }
}

let compared = 0;
const failures = [];
/** Сколько раз правило сработало: совпадение двух пустых ответов ничего не проверяет. */
const hits = {};
function check(label, fn) {
  compared += 1;
  const js = side(true, fn);
  const rust = side(false, fn);
  try {
    assert.deepEqual(rust, js);
  } catch {
    const a = js.value ?? `ошибка: ${js.error}`;
    const b = rust.value ?? `ошибка: ${rust.error}`;
    let at = 0;
    while (at < a.length && a[at] === b[at]) at += 1;
    failures.push(`${label}\n    js:   …${a.slice(Math.max(0, at - 80), at + 160)}\n    rust: …${b.slice(Math.max(0, at - 80), at + 160)}`);
  }
  return js.value === undefined ? undefined : JSON.parse(js.value);
}
const hit = (name, n = 1) => { hits[name] = (hits[name] || 0) + n; };

function rng(seed) {
  // Соседние seed разводятся множителем: иначе первые числа у них почти одинаковы.
  let x = Math.imul(seed, 2654435761) >>> 0;
  const next = () => { x = (Math.imul(x, 1664525) + 1013904223) >>> 0; return x / 2 ** 32; };
  const int = (n) => Math.floor(next() * n);
  return { next, int, pick: (list) => list[int(list.length)], some: (list, p) => list.filter(() => next() < p) };
}

const read = (path) => readFileSync(join(ROOT, path), 'utf8');
const files = (dir, re) => readdirSync(join(ROOT, dir)).filter((f) => re.test(f)).sort().map((f) => `${dir}/${f}`);

// ---------------------------------------------------------------------------
// FP-паттерны, семейство 7, фильтр
// ---------------------------------------------------------------------------
const texts = [...new Set([
  ...files('test', /\.test\.mjs$/).flatMap((f) => [...read(f).matchAll(/'((?:[^'\\\n]|\\.){12,400})'|`([^`$\\]{12,600})`/g)]
    .map((m) => m[1] ?? m[2])),
  ...readdirSync(join(ROOT, 'fixtures')).flatMap((id) => {
    const p = `fixtures/${id}/findings.json`;
    if (!existsSync(join(ROOT, p))) return [];
    return [JSON.parse(read(p))].flat().flatMap((f) => [f?.title, f?.body]).filter((t) => typeof t === 'string');
  }),
])];
const starter = read('feedback/fp-patterns.jsonl');
const broken = [
  '# комментарий', '', '{', '{"id":"a"}', '{"id":"b","regex":"("}', '{"id":"c","regex":"(?:a+)+"}', '{"id":7,"regex":"x/y\\\\b"}',
  '{"id":"d","regex":"x","requiresPath":"["}', '{"id":"e","regex":"я\\\\w","requiresPath":0,"matchChangedBasename":"да"}',
  `{"id":"long","regex":"${'я'.repeat(513)}"}`, `\uFEFF{"id":"bom","regex":"x"}`,
].join('\n');
const parsed = (text) => parseFpPatternsText(text).map((p) => [p.id, String(p.regex), String(p.requiresPath), p.matchChangedBasename]);
hit('parsePatterns', check('паттерны: стартовый набор', () => parsed(starter)).length);
check('паттерны: битые строки', () => parsed(broken));

const patterns = getFpPatterns();
const requiredPaths = [
  'app/server/a.ts', 'app/e2e/foo.spec.ts', 'ops/observability/hermes/prometheus.yml', 'lib/structure-mcp.mjs',
  'docs/a.md', '.github/workflows/ci.yml', 'proposals/01.md',
  ...['lib', 'bin', 'test', 'docs', 'rust/src', 'schemas', 'examples/ci', 'feedback'].flatMap((dir) => files(dir, /\.\w+$/)),
];
const REPO = [
  ...requiredPaths, 'src/a.ts', 'src/helpers.ts', 'src/lib/db.ts', 'src/ui/index.tsx', 'src/x/dup.ts', 'src/y/dup.ts',
  './src/odd.ts', 'pkg/mod.py', 'pkg/sub/__init__.py', 'config/data.json', 'src/яз/модуль.ts',
];
const index = buildRepoPathIndex(REPO, []);
const asFindings = (list, file) => list.map((t, i) => (i % 2 ? { title: t, body: '', file } : { title: 'x', body: t, file }));
const runFilter = (findings, paths, repoIndex) => {
  const log = [];
  const kept = filterFalsePositiveFindings(findings, paths, (m) => log.push(m), { repoIndex });
  return { log, kept: kept.map((f) => findings.indexOf(f)) };
};
for (const paths of [requiredPaths, [], ['server/auth.ts'], requiredPaths.slice(0, 2), requiredPaths.slice(5)]) {
  hit('filter', check(`фильтр по текстам, пути ${paths}`, () => runFilter(asFindings(texts, 'src/a.ts'), paths, index)).log.length);
}
{
  // По одному тексту на каждый сработавший паттерн и немного без совпадений.
  const byId = new Map(texts.map((t) => [JSON.parse(side(true, () => matchFpPatterns(t, requiredPaths, patterns)).value), t]));
  for (const t of [...byId.values(), ...texts.slice(0, 40)]) {
    if (check('паттерн: id', () => matchFpPatterns(t, requiredPaths, patterns))) hit('matchPatterns');
  }
}

const CLAIMS = [
  'не существует', 'не найден', 'НЕ НАЙДЕНА в репозитории', 'отсутствует в проекте', 'нет в дереве', 'не резолвится',
  'не разрешается', 'does not exist', 'doesn’t exist in the repo', 'is missing', 'is missing the directive', 'not found',
  'cannot be resolved', 'несуществующий файл', 'non-existent module', 'не найден в списке провайдеров', 'exists', 'удалён',
];
const BEFORE = [
  '', 'Импорт ', 'несуществующий модуль ', 'Cannot find module ', 'module not found: ', 'unresolved import of ', 'missing file ',
  'Если файл ', 'when ', 'отсутствующий импорт ', 'No such file ', 'вызывает несуществующую функцию из ', 'xне существует ',
];
const TOKENS = [
  './helpers', './helpers.js', '../src/a', 'src/helpers.ts', '@/lib/db', '~/src/a.ts', 'dup', 'x/dup', 'helpers.ts', './ui', 'mod.py',
  './sub', 'data.json', './odd', '../../../etc/passwd', 'src/helpers.ts:12', 'src/helpers.ts:12–14', '1.5.2', 'https://a.b/src/a.ts',
  'nope/none.ts', 'src/яз/модуль.ts', 'v1.2/a', 'a.b.c.d', 'src//helpers.ts', '/src/a.ts',
];
const TAILS = ['', '.', ', поэтому упадёт', ' — падение', '; проверьте', ' - так', '!', ' (см. ниже)', ' в PR', ' in the codebase.', '\u00A0'];
const s7 = rng(7);
const claims = Array.from({ length: 2500 }, () => {
  const q = s7.pick(['`', "'", '"', '', '`']);
  const link = s7.pick([' ', ' — ', ' указывает на ', ' refers to a ', ': ', '\u00A0', ' которого ']);
  const text = `${s7.pick(BEFORE)}${q}${s7.pick(TOKENS)}${q}${link}${s7.pick(CLAIMS)}${s7.pick(TAILS)}`;
  return s7.next() < 0.2 ? `${text} ${s7.pick(CLAIMS)}. ${s7.pick(TOKENS)}` : text;
});
for (const file of ['src/a.ts', 'pkg/mod.py', 'src/x/b.vue', 'docs/a.md', '']) {
  const findings = claims.map((title) => ({ title, body: '', file }));
  hit('absentPath', check(`семейство 7, файл «${file}»`, () => runFilter(findings, ['zzz.none'], index)).log
    .filter((l) => l.includes('путь есть')).length);
}
check('семейство 7: prescan, blast и пустые поля', () => runFilter([
  { title: '`./helpers` не существует', body: '', file: 'src/a.ts', prescan: true },
  { title: '`./helpers` не существует', body: '', file: 'src/a.ts', source: 'blast-radius' },
  { title: '`./helpers` не существует', file: 'src/a.ts' }, { body: null }, {},
], [], index));
check('непарный суррогат в тексте', () => runFilter([
  { title: `обрезано ${'🔴'.slice(0, 1)}`, body: '\\ud83d — текст', file: 'src/a.ts' },
], [], index).log);
for (const t of claims.slice(0, 60)) {
  if (check('findAbsentButExistingPath', () => findAbsentButExistingPath({ title: t, file: 'src/a.ts' }, index))) hit('findExisting');
}
for (const token of [...TOKENS, 'a', '', '()', "'./helpers',", 'src/ui/', 'ui/index', './', '..', 'x'.repeat(301)]) {
  for (const file of ['src/a.ts', 'pkg/mod.py', null]) {
    if (check(`resolveMentionedPath ${token} ${file}`, () => resolveMentionedPath(token, file, index))) hit('resolvePath');
  }
}
for (const [repo, changed] of [[REPO, ['src/a.ts']], [REPO, ['x', 'y', 'src/a.ts']], [REPO, ['x', './src/a.ts', '']], [['a//b/../c', './d/', '/abs', '..', 'a/./b'], []]]) {
  check(`индекс дерева ${changed}`, () => buildRepoPathIndex(repo, changed));
}

// ---------------------------------------------------------------------------
// blast-findings
// ---------------------------------------------------------------------------
const LAYOUTS = [
  { appDir: 'app', layerDirs: ['server', 'server/routes', 'web'] }, { appDir: '', layerDirs: [] }, { appDir: './app/', layerDirs: ['ui'] },
];
for (let seed = 1; seed <= 60; seed += 1) {
  const s = rng(seed);
  const path = () => s.pick(['app/server/a.ts', 'app/web/b.tsx', 'web/b.tsx', 'server/routes/r.js', 'codˍdoc/x.py', 'ui/Éa.vue', 'ui/ea.vue',
    './app/ui/c.svelte', 'StockTab/index.tsx', 'x.unknown', 'main.go']);
  const entry = () => [
    s.next() < 0.6 ? `\`${s.pick(['load()', 'index.tsx', 'StockTab/index.tsx', 'getˍx', 'a∗b'])}\` @ ` : '', path(), ':', s.pick(['', 'L']), s.pick([0, 7, 42]),
    s.next() < 0.7 ? ` [${s.pick(['calls', 'importsˍfrom', 'imports_from', 'USES', 'inherits', 'weird'])}]` : '',
    s.next() < 0.6 ? `[${s.pick(['EXTRACTED', 'INFERRED', 'AMBIGUOUS', 'extracted'])}]` : '',
    s.next() < 0.4 ? ' cross-community' : '',
  ].join('');
  const blocks = Array.from({ length: 1 + s.int(4) }, () => {
    const head = s.next() < 0.85 ? `- \`${s.pick(['get_x', 'getˍx', 'Panel', 'a`b', 'toString'])}\` — зависят: ` : 'зависят: ';
    return head + Array.from({ length: 1 + s.int(6) }, entry).join(s.pick([', ', '\n  ', '; ']));
  });
  const opts = {
    symbols: s.pick([[], ['first'], ['']]), changes: s.pick([undefined, { get_x: 'body', Panel: 'signature' }, { Panel: 'unknown' }]),
    model: s.pick([undefined, 'm']), dropAmbiguous: s.pick([undefined, false, true]), layout: s.pick(LAYOUTS),
  };
  const changed = new Set(s.pick([['app/server/a.ts'], ['web/b.tsx', 'main.go']]));
  hit('blast', check(`blast #${seed}`, () => emitBlastRadiusFindings(blocks, changed, opts)).length);
  hit('parseDependents', check(`blast: разбор #${seed}`, () => parseBlastDependents(blocks)).length);
}
check('blast: пусто', () => [emitBlastRadiusFindings([], ['a.ts'], { layout: LAYOUTS[0] }), parseBlastDependents(null), parseBlastDependents([null])]);

// ---------------------------------------------------------------------------
// context-window
// ---------------------------------------------------------------------------
const entryOf = (path, body) => `### ${path}\n\`\`\`\n${body}\n\`\`\``;
const sources = [...files('lib', /\.mjs$/), 'pipeline.mjs', 'index.mjs'].map((f) => [f, entryOf(f, read(f).split('\n').slice(0, 1500).join('\n'))]);
const SNIPPETS = [
  "import { S } from './s';\nexport const a = 1;", "import { S as T } from './s';\nT(1);", "import S from './S';\n<S a={1} />;\n<S>x</S>",
  "export { S } from './s';", "from pkg.s import S\nprint(S(1))", 'from pkg.s import (\n  S,\n  T,\n)\n', 'import S', 'import pkg.S as S\n',
  'const x: S = y as S;\nclass A extends S implements S {}', 'type S = string;\nlet T = S;', 'function S() {}\nexport default S;',
  'const S = 1;\nmodule.exports = { T: S };', 'export function S() {}\nS();', 'export const S = () => 1;\nconst T = wrap(S);',
  'interface S {}\nexport type T = S;', 'interface S {}\nconst a: S = {};', 'S < x || y > (z);\nS<T>(1);\nS<A & B>(2);\nS<A && B>(3);',
  "import type { S } from './s'; app.use(S);", "import {\n  S,\n} from './s';\nexport {\n  S,\n};", "import './S';", 'a.S(1);\n$S(2);\nS$(3);\nS\u00A0(4);',
  'def S():\n  pass\nT = S\n', 'enum S { A }\nexport { S as Q };', "// from './s' import S\nconst y = 1;", "import { S } from './s'\r\nS()\r\n", '',
];
const names = ['S', '$S', 'S$', ' S ', '', 'a-b', 'Число', 'getProfile', 'rustModule', 'findCallLines', 'MARKERS', 'log', 'Map', 'constructor'];
for (const body of SNIPPETS) {
  for (const name of ['S', '$S', 'T']) {
    const entry = entryOf('x.ts', body);
    hit(`mention:${check(`упоминание ${name}: ${body.slice(0, 40)}`, () => symbolMention(entry, name))}`);
    hit('callLines', check(`вызовы ${name}: ${body.slice(0, 40)}`, () => findCallLines(entry, name)).length);
    hit(`exported:${check(`другое имя ${name}: ${body.slice(0, 40)}`, () => exportedUnderOtherName(body, name))}`);
  }
}
for (const name of names) {
  check(`несколько модулей: ${name}`, () => anyExportsUnderOtherName(SNIPPETS.slice(0, 9), name));
  for (const [path, entry] of sources.filter((_, i) => i % 9 === 0)) {
    hit(`mention:${check(`упоминание ${name} в ${path}`, () => symbolMention(entry, name))}`);
    hit('callLines', check(`вызовы ${name} в ${path}`, () => findCallLines(entry, name)).length);
  }
}
check('запись не разобрана', () => [symbolMention('### new.ts (added)', 'S'), findCallLines(undefined, 'S'), exportedUnderOtherName(null, 'S')]);

const contentMap = new Map([...sources.slice(0, 25), ['new.ts', '### new.ts (added)'], ['эмодзи.ts', entryOf('эмодзи.ts', '🔴\n'.repeat(3000))], ['empty', undefined]]);
for (let seed = 1; seed <= 25; seed += 1) {
  const s = rng(seed);
  const parsedFiles = new Map([...contentMap.keys()].filter(() => s.next() < 0.8).map((p) => [p, {
    validLines: new Set(Array.from({ length: s.int(6) }, () => 1 + s.int(1600))),
  }]));
  const opts = s.pick([{}, { margin: 5, minChars: 0 }, { margin: 0 }, { margin: 2.5, minChars: 100 }, { margin: Infinity }, { margin: NaN }]);
  hit('chunks', check(`окна чанка #${seed}`, () => windowChunkFileContents(contentMap, parsedFiles, opts)).windowed.length);
  const candidates = Array.from({ length: s.int(6) }, () => ({
    file: s.pick([...contentMap.keys(), 'outside.ts', '', undefined, 5]), line: s.pick([1, 40, 1400, 9999, '12', 0, null, undefined, NaN, Infinity, 3.7]),
  }));
  const outside = new Map([['outside.ts', sources[30][1]], [sources[0][0], sources[1][1]]]);
  const verifierOpts = s.pick([{}, { outside }, { margin: 3, outside, outsideMargin: 1 }]);
  check(`контекст verifier'а #${seed}`, () => buildVerifierFileContents(contentMap, candidates, verifierOpts));
  const lines = Array.from({ length: s.int(5) }, () => s.pick([1, 7, 90, 1500, -3, '15', NaN, Infinity, null, 4.4]));
  const [entry, windowOpts] = [s.pick([sources[seed][1], sources[seed][1], undefined, 'текст']), s.pick([{}, { margin: 0 }, { margin: 3 }])];
  check(`окно записи #${seed}`, () => windowFileEntry(entry, lines, windowOpts));
}
check('пустая карта', () => [windowChunkFileContents(null, null), buildVerifierFileContents(null, null)]);

// ---------------------------------------------------------------------------
// triage
// ---------------------------------------------------------------------------
for (let seed = 1; seed <= 60; seed += 1) {
  const s = rng(seed);
  const finding = () => ({
    file: s.pick(['a.ts', 'b.ts', 'c.ts', undefined]), line: s.pick([1, 3, 4, 90, null, undefined, 'x', '7']),
    severity: s.pick(['critical', 'major', 'minor', 'nit']), actionabilityPromoted: s.pick([undefined, undefined, true]), title: 'т',
  });
  const all = Array.from({ length: s.int(8) }, finding);
  const input = {
    allFindings: all, blockers: s.some(all, 0.2), changedPaths: s.pick([undefined, requiredPaths]), headSha: s.pick([undefined, 'abcdef0123', '']),
    trustedAuthors: s.pick([undefined, [], ['Me', 'github-actions[bot]']]), blockOn: s.pick([undefined, ['critical'], [], ['major', 'major', 'critical']]),
  };
  check(`triage: контекст #${seed}`, () => buildTriageContext(input));
  const threads = Array.from({ length: 6 }, () => ({
    id: 't', path: s.pick(['a.ts', 'b.ts', 'c.ts', '', undefined]), line: s.pick([1, 3, 4, 90, null, undefined]),
    comments: s.pick([undefined, [], [{
      body: s.pick([MARKERS.inline, MARKERS.inline, MARKERS.inline, '', 'текст']) + s.pick([
        '\n🟠 **major (3 models): Ошибка** — x', '\n**minor: нет e2e теста на удаление**', '\n> **CRITICAL: a** b**\nещё', '', `\n${s.pick(texts)}`,
      ]),
      author: s.pick(['github-actions[bot]', 'GitHub-Actions[bot]', 'me', 'eve', undefined, '']),
      user: s.pick([undefined, null, { type: 'Bot' }, { type: 'User' }]),
    }]]),
  }));
  for (const t of threads) hit(`triage:${check(`triage: решение #${seed}`, () => decideAutoTriage(t, buildTriageContext(input))).reason}`);
}

// ---------------------------------------------------------------------------
// cost, icons, prompt-layout, swarm
// ---------------------------------------------------------------------------
// Две функции обёртки считают в JS; их Rust-копии сверяются напрямую.
const direct = (name, op, js) => {
  const call = rustModule(name);
  return (args, ...jsArgs) => (process.env[`AI_REVIEWER_${name.toUpperCase()}_FORCE_JS`] ? js(...jsArgs) : call(op, args));
};
const usageFields = direct('cost', 'usageEventFields', usageEventFields);
const prefixChars = direct('prompt_layout', 'prefixChars', sharedPrefixChars);
const PRICES = [null, {}, { a: { in: 0.15, out: 0.6 }, '*': { in: '1.1' } }, { default: { out: 3 } }, { a: 5, default: { in: 'x' } }, { a: { in: null, out: 0 } }, []];
for (let seed = 1; seed <= 60; seed += 1) {
  const s = rng(seed);
  const n = () => s.pick([0, 1, 17, 1234, 99999, 1234567, undefined, null]);
  const usage = () => s.pick([
    { prompt_tokens: n(), completion_tokens: n(), total_tokens: n(), cached_tokens: s.pick([undefined, null, 0, 5, '7', -1, 'x']) }, null, undefined, {},
  ]);
  const prices = s.pick(PRICES);
  const calls = Array.from({ length: s.int(12) }, () => [usage(), s.pick(['a', 'b/c:free', '', undefined]), s.pick(['advisor', 'aggregator', undefined])]);
  const snap = check(`cost: снимок #${seed}`, () => {
    const t = createCostTracker(prices);
    for (const c of calls) t.record(...c);
    return t.snapshot();
  });
  if (snap.cost_known) hit('cost');
  const outcome = s.pick([{}, undefined, { total: 3, inline: 0, blockers: 2 }, { total: '7', inline: null }]);
  check(`cost: эффективность #${seed}`, () => efficiencyMetrics(snap, outcome));
  const [u, model] = [usage(), s.pick(['a', 'b', '', undefined])];
  check(`cost: поля события #${seed}`, () => usageFields({ usage: u ?? null }, u));
  check(`cost: оценка #${seed}`, () => estimateCost(u, model, prices));
}
check('cost: эффективность без снимка', () => [efficiencyMetrics(null), efficiencyMetrics({})]);
for (const raw of [undefined, '', '  ', '{', '1', 'null', '[]', '{"m":{"in":0.150,"out":1e-1}}']) check(`cost: цены ${raw}`, () => loadPriceMap({ REVIEW_PRICE_JSON: raw }));

const BASE = ' https://icons.example/v1// ';
const parts = [
  ...Object.keys(ICON_FILES), '⚖', '\uFE0F', '`', '``', '```', '~~~', '````', '\n```\n', '\n````\n', '\n  ~~~ \n', '\n', '\n', '\n', '\r\n', '\u2028', ' ', '    ', '> ', '# ', '###### ', '####### ',
  '<!--', '-->', 'текст', '```suggestion\n', '\t', '```  \n',
];
for (let seed = 1; seed <= 400; seed += 1) {
  const s = rng(seed);
  const md = Array.from({ length: 4 + s.int(28) }, () => s.pick(parts)).join('');
  if (check(`иконки #${seed}: ${JSON.stringify(md)}`, () => iconize(md, BASE)) !== md) hit('icons');
}
check('иконки: пусто', () => [iconize('', BASE), iconize('🔴', ''), iconize(undefined, BASE)]);

const msg = (role, content) => ({ role, content });
const SHAPES = [
  [], undefined, null, [msg('system', 'правила'), msg('user', 'контекст')], [msg('user', 'контекст'), msg('system', 'правила')], [msg('system', ''), msg('user', 'к')],
  [msg('system', 'правила')], [msg('system', 'правила'), msg('user', null)], [msg('system', 'правила '), msg('user', 'мнения\n\nконтекст')],
  [msg('system', 'правила'), msg('user', 'контекст'), msg('assistant', 'x'), msg('user', '\n\u00A0контекст')], [null, msg('user', 'a')],
];
for (const [i, base] of SHAPES.entries()) {
  if (check(`раскладка советника ${i}`, () => sharedPrefixAdvisor(base))) hit('layout');
  for (const [j, agg] of SHAPES.entries()) if (check(`раскладка жюри ${i}/${j}`, () => sharedPrefixAggregator(base, agg))) hit('layout');
}

for (const list of [...SHAPES, [msg('system', '🔴a'), msg('user', 5), msg('user')], [msg('system'), msg('user', null), {}]]) {
  check('раскладка: длина префикса', () => prefixChars({ messages: list }, list));
}

for (const input of [
  undefined, {}, { wouldBlock: true, blockers: [{ file: 'a.ts', line: '3', severity: 'major', title: 'я'.repeat(300), verifierStatus: 'verified', confidence: 0.9 }] },
  {
    wouldBlock: true, blockers: [{ prescan: true }, { source: 'blast-radius', blastCaller: true }], changedPaths: new Set(['b.ts']), headSha: 'f'.repeat(50),
    pr: { number: 5, title: 't', html_url: 'u' }, blastMetrics: { affected_files: ['b.ts', 'я.ts', 'Z.ts', 'a.ts', 'a.ts', ''], symbols_total: 3, skip_reason: 'x' },
    sourceHint: 'blast-radius', verdict: { a: 1 },
  },
]) check('swarm', () => ({ ...buildSwarmVerdict(input), generatedAt: '' }));
check('swarm: scope', () => [suggestedScopeFiles(['b', 'a', 'a', ''], new Set(['b'])), suggestedScopeFiles(null, null)]);

const EXPECTED_HITS = [
  'parsePatterns', 'matchPatterns', 'filter', 'absentPath', 'findExisting', 'resolvePath', 'blast', 'parseDependents', 'callLines', 'mention:absent',
  'mention:import', 'mention:used', 'exported:true', 'exported:false', 'chunks', 'triage:not_ai_inline', 'triage:untrusted_author', 'triage:active_blocker',
  'triage:known_fp', 'triage:advisory_only', 'triage:superseded', 'triage:still_active', 'cost', 'icons', 'layout',
];
for (const name of EXPECTED_HITS) if (!hits[name]) failures.push(`корпус не задел ветку «${name}»`);

if (failures.length) {
  console.error(`gate-modules parity: ${failures.length} расхождений из ${compared}`);
  for (const f of failures.slice(0, 15)) console.error(`  ✗ ${f}`);
  process.exit(1);
}
console.log(`gate-modules parity: ${compared} сравнений, расхождений нет`);
if (process.env.PARITY_HITS) console.log(hits);
