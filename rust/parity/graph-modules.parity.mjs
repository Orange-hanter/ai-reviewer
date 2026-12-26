/**
 * Parity: Rust ↔ JS-копии для модулей поверх графа кода — lib/graphify.mjs и lib/symbol-cards.mjs.
 *
 * Запуск: node rust/parity/graph-modules.parity.mjs   (требует cargo build)
 *
 * symbol-cards. Корпус — весь JS/TS репозитория: лексеры и линейные замены регулярок сверяются на
 * реальном коде, плюс враждебные строки (ReDoS-кейсы, литералы, шаблоны, CRLF, не-ASCII). Отдельные
 * функции идут одним вызовом моста (`batch`), сборка и отбор карточек — через обёртки: на
 * синтетическом графе по экспортам lib/*.mjs, где каждая строка файла — «добавленная».
 *
 * graphify. Клиент целиком на псевдослучайных графах с фиксированным seed: процессы и файлы
 * подменены, сверяются blocks и metrics.
 */

import { existsSync, readFileSync, readdirSync, statSync } from 'node:fs';
import { dirname, join, posix, relative, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { defaultRustBin, execRustBin } from '../../lib/rust-bin.mjs';
import * as SC from '../../lib/symbol-cards.mjs';
import * as G from '../../lib/graphify.mjs';

const { buildGraphIndex } = G;

const here = dirname(fileURLToPath(import.meta.url));
const REPO = resolve(here, '../..');
const MODULES = ['graphify', 'symbol_cards'];
for (const name of MODULES) {
  if (!existsSync(defaultRustBin(name))) {
    console.error(`нет бинаря ${name} — сначала cargo build`);
    process.exit(1);
  }
}
const forceJs = (on) => {
  for (const name of MODULES) {
    const key = `AI_REVIEWER_${name.toUpperCase()}_FORCE_JS`;
    if (on) process.env[key] = '1'; else delete process.env[key];
  }
};
const failures = [];
let compared = 0;
function compare(label, rust, js) {
  compared += 1;
  const [a, b] = [JSON.stringify(js), JSON.stringify(rust)];
  if (a === b) return;
  let at = 0;
  while (at < a?.length && a[at] === b?.[at]) at += 1;
  failures.push(`${label}\n    js:   …${a?.slice(Math.max(0, at - 100), at + 200)}\n    rust: …${b?.slice(Math.max(0, at - 100), at + 200)}`);
}
/** Одно и то же через обёртку: JS-копией и бинарём. Возвращает ответ JS. */
function check(label, fn) {
  forceJs(true);
  const js = fn();
  forceJs(false);
  compare(label, fn(), js);
  return js;
}
/** Сколько раз ветка сработала: совпадение двух пустых ответов ничего не проверяет. */
const hits = {};
const hit = (name, n = 1) => { hits[name] = (hits[name] || 0) + n; };

forceJs(true);
// ── корпус ──
const SKIP_DIRS = new Set(['node_modules', '.git', 'target', '.claude', '.ai-review', '.graphify']);
function walk(dir, out) {
  for (const name of readdirSync(dir)) {
    if (SKIP_DIRS.has(name)) continue;
    const p = join(dir, name);
    const st = statSync(p);
    if (st.isDirectory()) walk(p, out);
    else if (/\.(?:mjs|js|ts|tsx|cjs)$/.test(name) && st.size < 400_000) out.push(p);
  }
  return out;
}
const roots = ['lib', 'bin', 'test', 'rust/parity', 'cursor-plugin', 'examples'].map((d) => resolve(REPO, d)).filter(existsSync);
const files = [...roots.flatMap((r) => walk(r, [])), resolve(REPO, 'pipeline.mjs'), resolve(REPO, 'index.mjs')]
  .filter(existsSync)
  .map((abs) => ({ rel: relative(REPO, abs), lines: readFileSync(abs, 'utf8').split('\n') }));

const ADVERSARIAL = [
  `"${'\\\\'.repeat(500)}x(1)`, `x${' '.repeat(1990)}`, `.${' '.repeat(1990)}a b c`,
  `${' '.repeat(3000)}${'/*'.repeat(900)}`, `import a${' '.repeat(3000)}x`, `a${'/a'.repeat(3000)}`,
  "const s = 'unterminated(call)", 'const t = `tpl ${inner(x)} more` + after(y);', 'f(a) /* c(1) */ g(b) // h(c)',
  'return /[}(]/.test(s) ? ok(s) : no(s);', 'x = a / b / c(d);', 'const re = /\\/(x)/g; run(re);',
  "import { a as b, type C, d: e } from './m.js'", "import type { T } from 'pkg'", 'import*as ns from "./ns"',
  "const { readFile: rf, stat } = require('fs');", "let x require('./a')", 'new  Foo(1); new\tBar; newer(2)',
  '$fn(1) _x(2) a$b(3) 9z(4)', 'obj . method(1); obj?.call(2); arr[0](3)', 'get(x) { return 1 }', 'async run(a, b) {',
  'private build<T>(x: T): void {', 'static async (x) {}', 'public get value(): number {', 'foo<T,>(x)',
  'ü(1) ünïcode(2) 名前(3) emoji😀(4)', 'line\rwith\rcr(x)', 'a\u2028b(c)', '  12: +added(x)', '\u00a0call(x)',
  'function* gen(a) {', 'const h = async x => x + 1;', 'export default function () {}', 'x: async function () {}',
  'class A { constructor(a) {} }', 'enum Color { Red }', 'interface I { m(): void }', 'type T = { a: (x) => void }',
];

const lineSets = [];
for (const f of files) lineSets.push(f.lines);
lineSets.push(ADVERSARIAL);

// ── вызовы: [label, jsFn, rustCall] ──
const cases = [];
const add = (label, js, call) => cases.push({ label, js, call });
const ent = (m) => [...m.entries()];

for (const [i, lines] of lineSets.entries()) {
  const tag = files[i]?.rel ?? 'adversarial';
  const ref = i; // linesRef/textRef → lineSets[i]
  add(`maskNonCode ${tag}`, () => SC.maskNonCode(lines), { op: 'maskNonCode', lines });
  add(`extractUsedIdentifiers ${tag}`, () => ent(SC.extractUsedIdentifiers(lines)), { op: 'extractUsedIdentifiers', lines });
  const masked = SC.maskNonCode(lines);
  add(`extractUsedIdentifiers(masked) ${tag}`, () => ent(SC.extractUsedIdentifiers(masked)), { op: 'extractUsedIdentifiers', lines: masked });
  add(`packageImportedNames ${tag}`, () => [...SC.packageImportedNames(lines)], { op: 'packageImportedNames', lines });
  const bindings = SC.relativeImportBindings(lines);
  add(`relativeImportBindings ${tag}`, () => ent(SC.relativeImportBindings(lines)), { op: 'relativeImportBindings', lines });
  const namespaces = [...new Set([...[...bindings].filter(([, b]) => b.imported === '*').map(([l]) => l), 'assert', 'path', 'JSON', 'Object'])];
  add(`extractNamespaceCalls ${tag}`, () => ent(SC.extractNamespaceCalls(lines, new Set(namespaces))), { op: 'extractNamespaceCalls', lines, namespaces });
  const section = lines.map((l, k) => `${String(k + 1).padStart(5)}: ${k % 3 ? '+' : ' '}${l}`).join('\n');
  add(`addedEntriesOfSection ${tag}`, () => SC.addedEntriesOfSection(section), { op: 'addedEntriesOfSection', section });
  // объявления: строки, похожие на начало объявления, и каждая 7-я
  let scans = 0;
  for (let k = 0; k < lines.length && scans < 150; k++) {
    if (!(/^\s*(?:export|function|const|let|var|class|async|static|public|private|interface|type|enum|[\w$]+\s*[(:=])/.test(lines[k]) || k % 7 === 0)) continue;
    scans++;
    add(`scanDeclaration ${tag}:${k}`, () => SC.scanDeclaration(lines, k), { op: 'scanDeclaration', linesRef: ref, startIdx: k, maxLines: 2000 });
    const m = /([A-Za-z_$][\w$]*)\s*[(=<]/.exec(lines[k]);
    const name = m?.[1] ?? '';
    add(`cardDeclaration ${tag}:${k}`, () => SC.cardDeclaration(lines, k, name), { op: 'cardDeclaration', linesRef: ref, startIdx: k, name });
  }
  const text = lines.join('\n');
  const names = [...SC.extractUsedIdentifiers(lines).keys()].slice(0, 60);
  for (const n of [...names, 'foo', 'get', 'static', 'export', 'type']) {
    add(`declarationTest ${tag}:${n}`, () => SC.declarationRegex(n).test(text), { op: 'declarationTest', name: n, textRef: ref });
    add(`hasLocalBinding ${tag}:${n}`, () => SC.hasLocalBinding(lines, n), { op: 'hasLocalBinding', linesRef: ref, name: n });
  }
}

// кейсы test/symbol-cards.test.mjs, которые не покрыты корпусом напрямую
for (const d of ['function foo(a) {', 'export async function foo() {', 'class foo {', 'const foo = (x) => x', '  async foo(a, b) {',
  '  foo: async (x) => x,', 'let foo = function () {', 'const r = foo(1);', 'foodle(1)', 'function foo$ (', 'x.foo: function',
  '\n\n  static get foo() {', 'export  foo(a): T {', 'foo(\n) {', 'foo\t(a)\t:\tT\t{']) {
  add(`declarationTest ${JSON.stringify(d)}`, () => SC.declarationRegex('foo').test(d), { op: 'declarationTest', name: 'foo', text: d });
}
for (const [lines, name] of [[['const { log, warn: w } = deps;'], 'log'], [['items.forEach((item, log) => {'], 'log'], [['} catch (log) {'], 'log'],
  [['const f = log => log + 1;'], 'log'], [['logger.info(dialog);', 'import { log } from "./logger.mjs";'], 'log'],
  [['const [a, log ] = x;'], 'log'], [['let {log}= y'], 'log'], [['fn(a): (log) => void {'], 'log']]) {
  add(`hasLocalBinding ${JSON.stringify(lines)}`, () => SC.hasLocalBinding(lines, name), { op: 'hasLocalBinding', lines, name });
}
for (const [caller, spec] of [['src/x.ts', './a.js'], ['src/x.ts', './lib/b.mjs'], ['src/x.ts', './util'], ['src/x.ts', '../shared/c'],
  ['src/x.ts', './missing'], ['x.ts', '../../escape'], ['src/x.ts', './a.m.js'], ['src/x.ts', './/a']]) {
  const fl = ['src/a.ts', 'src/lib/b.mjs', 'src/util/index.ts', 'shared/c.tsx', 'src/a.m.ts', 'src/a'];
  add(`resolveImportPath ${caller} ${spec}`, () => ({ path: SC.resolveImportPath(caller, spec, (f) => fl.includes(f)) }),
    { op: 'resolveImportPath', caller, spec, files: fl });
}
for (const p of ['a.ts', 'a.TSX', 'a.b.mjs', 'README.md', 'x', '.ts', 'dir.ts/file', 'a.ts.bak', 'a.d.ts']) {
  add(`isSymbolCardPath ${p}`, () => SC.isSymbolCardPath(p), { op: 'isSymbolCardPath', path: p });
}
for (const f of [{ title: 'Функция `parseLimits` не определена' }, { body: 'В модуле `x.ts` экспорт `foo` is not exported' },
  { title: '`isCurrentUser` не защищён от null' }, { body: 'Отсутствует обработка случая отсутствия OrganizationMapping' },
  { title: 'НЕ   ОПРЕДЕЛЕНА функция `X`' }, { title: '`a.b` DOES NOT EXIST' }, { title: null, body: 5 }, {},
  { title: 'is undefined, see `q`' }, { title: '`x`; is not defined' }]) {
  add(`isAbsenceClaim ${JSON.stringify(f)}`, () => SC.isAbsenceClaim(f), { op: 'isAbsenceClaim', finding: f });
}

// resolveCardNode — граф аудита
const AUDIT_NODES = [
  { id: 'var', label: 'dup', source_file: 'lib/a.mjs', source_location: 'L1' },
  { id: 'fn', label: 'dup()', source_file: 'lib/b.mjs', source_location: 'L1' },
  { id: 'P', label: 'Parser', source_file: 'lib/parser.mjs', source_location: 'L1' },
  { id: 'p', label: 'parser()', source_file: 'lib/parse.mjs', source_location: 'L1' },
  { id: 'm', label: '.method()', source_file: 'lib/m.mjs', source_location: 'L1' },
  { id: 2, label: ' spaced()() ', source_file: 'x.mjs' },
];
const auditIdx = buildGraphIndex({ nodes: AUDIT_NODES, links: [] });
for (const n of ['dup', 'Parser', 'parser', 'method', 'spaced', '', 'none']) {
  add(`resolveCardNode ${n}`, () => { const r = SC.resolveCardNode(auditIdx, n); return { id: r.node ? String(r.node.id) : null, reason: r.reason }; },
    { op: 'resolveCardNode', graph: G.graphPayload(auditIdx), name: n });
}

// ── buildSymbolCards на синтетическом графе lib/ ──
const libFiles = files.filter((f) => /^lib\/[^/]+\.mjs$/.test(f.rel));
const nodes = [];
for (const f of libFiles) {
  f.lines.forEach((l, k) => {
    const m = /^export\s+(?:async\s+)?function\*?\s+([A-Za-z_$][\w$]*)|^export\s+(?:const|class)\s+([A-Za-z_$][\w$]*)/.exec(l);
    if (m) nodes.push({ id: `${f.rel}#${m[1] || m[2]}`, label: `${m[1] || m[2]}${m[1] ? '()' : ''}`, source_file: f.rel, source_location: `L${k + 1}` });
  });
}
// пара намеренно битых узлов: устаревшая строка, абсолютный путь, тест-источник
nodes.push({ id: 'stale', label: 'loadReviewConfig()', source_file: 'lib/util.mjs', source_location: 'L1' });
nodes.push({ id: 'abs', label: 'absFn()', source_file: resolve(REPO, 'lib/util.mjs'), source_location: 'L2' });
const graph = { nodes, links: [] };
const graphIndex = buildGraphIndex(graph);
const fileMap = Object.fromEntries(files.map((f) => [f.rel, f.lines]));
const callerFiles = files.filter((f) => /^(?:lib|bin|test)\/[^/]+\.mjs$/.test(f.rel) || f.rel === 'pipeline.mjs');
const sectionOf = (lines) => lines.map((l, k) => `${String(k + 1).padStart(5)}: +${l}`).join('\n');
const sections = Object.fromEntries(callerFiles.map((f) => [f.rel, sectionOf(f.lines)]));
// окна — первые 30 строк файла: часть объявлений становится «видимой»
const windows = Object.fromEntries(callerFiles.map((f) => [f.rel, f.lines.slice(0, 30).join('\n')]));
const paths = callerFiles.map((f) => f.rel);
const cardsOf = (r) => ({ byPath: [...r.byPath], metrics: r.metrics });
for (const bodyMaxLines of [0, 5]) {
  const opts = {
    graphIndex, sections: new Map(Object.entries(sections)), windows: new Map(Object.entries(windows)),
    readLines: (p) => fileMap[p] ?? null, limits: { bodyMaxLines }, root: REPO,
  };
  const { byPath: pairs, metrics } = check(`buildSymbolCards body=${bodyMaxLines}`, () => cardsOf(SC.buildSymbolCards(paths, opts)));
  hit('cards', metrics.cards);
  hit('viaImport', metrics.via_import);
  for (const reason of Object.keys(metrics.skip_reasons)) hit(`skip:${reason}`, metrics.skip_reasons[reason]);
  const byPath = new Map(pairs);
  check(`symbolCardsHashInputs body=${bodyMaxLines}`, () => [...SC.symbolCardsHashInputs(byPath)]);
  forceJs(true);
  for (const c of pairs.flatMap(([, cards]) => cards).slice(0, 40)) add(`renderSymbolCard ${c.path}:${c.line}`, () => SC.renderSymbolCard(c), { op: 'renderSymbolCard', card: c });
  for (let k = 0; k < paths.length; k += 5) {
    const chunk = paths.slice(k, k + 4);
    const visibleText = chunk.map((p) => windows[p]).join('\n');
    for (const [max, maxChars] of [[20, 3000], [3, 400], [Infinity, Infinity]]) {
      const sel = check(`selectChunkCards ${chunk.join(',')} ${max}/${maxChars}`, () => SC.selectChunkCards(byPath, chunk, { max, maxChars, visibleText }));
      hit('chunkCards', sel.cards.length);
      hit('chunkDropped', sel.dropped);
    }
  }
}
// appDir: граф без префикса каталога приложения
{
  const index = buildGraphIndex({ nodes: [{ id: 'app', label: 'inApp()', source_file: 'server/x.ts', source_location: 'L1' }], links: [] });
  const appFiles = { 'app/server/x.ts': ['export function inApp(a: number) {', '  return a;', '}'] };
  const sec = new Map([['app/client/y.ts', '    1: +const v = inApp(1);']]);
  for (const appDir of ['app', './app/', '']) {
    const r = check(`buildSymbolCards appDir=${appDir}`, () => cardsOf(SC.buildSymbolCards(['app/client/y.ts'], {
      graphIndex: index, sections: sec, windows: new Map(), readLines: (p) => appFiles[p] ?? null, appDir, root: REPO,
    })));
    if (r.metrics.cards) hit('appDir');
  }
  // граф старше файла: строка узла объявляет другое, лежит за концом файла или не прочитана
  for (const [at, reason] of [['L2', 'stale_graph'], ['L9', 'unreadable'], ['', 'no_location']]) {
    const stale = buildGraphIndex({ nodes: [{ id: 1, label: 'inApp()', source_file: 'app/server/x.ts', source_location: at }], links: [] });
    const r = check(`buildSymbolCards ${reason}`, () => cardsOf(SC.buildSymbolCards(['app/client/y.ts'], {
      graphIndex: stale, sections: sec, windows: new Map(), readLines: (p) => appFiles[p] ?? null, root: REPO,
    })));
    if (r.metrics.skip_reasons[reason]) hit(`skip:${reason}`);
  }
  check('buildSymbolCards без графа', () => cardsOf(SC.buildSymbolCards(['a.ts'], { graphIndex: null, readLines: () => null })));
}
{
  const chunks = [{ paths: ['a.ts'], symbolCardNames: ['parseLimits', 'z$'] }, { paths: ['b.ts'] }];
  const onCard = { file: 'a.ts', severity: 'major', title: 'вызов `parseLimits` без strict', verifierStatus: 'verified' };
  const otherFile = { file: 'b.ts', severity: 'minor', title: 'parseLimits где-то ещё' };
  const substring = { file: 'a.ts', severity: 'minor', title: 'parseLimitsX — другое имя' };
  const absent = { file: 'a.ts', title: '`helper` не определён', quote: 'z$(1)' };
  check('symbolCardsOutcome', () => SC.symbolCardsOutcome({
    chunks, llmFindings: [onCard, otherFile, substring, absent], finalFindings: [onCard, otherFile, absent], inline: [onCard, absent],
  }));
  check('symbolCardsOutcome: пусто', () => SC.symbolCardsOutcome());
}

forceJs(true);
const batch = JSON.parse(execRustBin(defaultRustBin('symbol_cards'), JSON.stringify({ op: 'batch', corpus: lineSets, calls: cases.map((c) => c.call) }), { timeoutMs: 120_000 }));
cases.forEach((c, i) => compare(c.label, batch[i], c.js()));

// ── graphify ──
function rng(seed) {
  let x = Math.imul(seed, 2654435761) >>> 0;
  const next = () => { x = (Math.imul(x, 1664525) + 1013904223) >>> 0; return x / 2 ** 32; };
  const int = (n) => Math.floor(next() * n);
  return { next, int, pick: (list) => list[int(list.length)], some: (list, p) => list.filter(() => next() < p) };
}
const PATHS = ['src/a.ts', 'src/b.tsx', 'src/lib/index.ts', 'src/m.mjs', 'srv/x.py', 'srv/y.go', 'src/c.cts', 'web/Ä.vue', 'docs/r.md', 'src/d.cjs'];
const LABELS = ['load()', 'load', 'Load()', 'save()', 'get_x', 'run()()', ' trim() ', 'Panel', 'a`b[c]*', 'constructor', 'toString()', '$fn()', 'Ünï()', ''];
const HOT = ['load()', 'save()', 'Panel', 'get_x()', '$fn()', 'run()'];
const RELATIONS = ['calls', 'imports', 'imports_from', 'uses', 'references', '', undefined];
const TEXTS = {
  'src/a.ts': "import * as m from './m.mjs';\nimport * as lib from './lib';\nm.load(1); x.m.load(2); lib.save ();\n  m.save()\nfunction load() {}",
  'src/b.tsx': "import  *  as  $m from \"./m\"\nconst lib = require('./lib/index')\n$m.load( )\nlib.load(1)\nlib\n.save(1)\nmm.load()",
  'src/m.mjs': 'export const save = 1;\nlet $fn = 2;\nclass Panel {}', 'srv/x.py': 'import * as q\ndef get_x(a):\n  pass\nasync def load():\r\n', 'src/d.cjs': "var m = require( '../src/m.js' );\nm.load(1)\nm.$fn(2)",
  'web/new.vue': 'export function save() {}\nconst Panel = 1', 'new/n.rs': 'pub fn load() {}\nstruct Panel;', 'src/lib/index.ts': 'export { load } from "../m"; enum Panel {}',
};
const REPORTS = ['# r\nBuilt from commit: `abcdef12`', 'built from COMMIT: 1234567890', 'нет', null];
for (let seed = 1; seed <= 300; seed += 1) {
  const s = rng(seed);
  const nodes = Array.from({ length: s.int(16) }, (_, i) => s.pick([
    { id: s.pick([`n${i}`, i, `n${s.int(6)}`]), label: s.pick(LABELS), source_file: s.pick([...PATHS, undefined]), community: s.pick([0, 1, 2, '1', null, undefined]), community_name: s.pick(['A', '', undefined]), community_label: s.pick(['L', undefined]) },
    ...Array.from({ length: 5 }, () => ({ id: `n${i}`, label: s.pick(HOT), source_file: s.pick(PATHS), community: s.int(3) })),
    { label: 'без id' }, null,
  ]));
  for (const p of s.some(PATHS, 0.7)) nodes.push({ id: `f:${p}`, label: posix.basename(p), source_file: p, community: s.int(3) });
  const ids = nodes.filter((n) => n?.id != null).map((n) => n.id);
  const links = Array.from({ length: s.int(60) }, () => s.pick([null, ...Array(9).fill(0)]) === null ? null : {
    source: s.pick([...ids, 'нет', undefined]), target: s.pick([...ids, undefined]), relation: s.pick(RELATIONS), source_file: s.pick([...PATHS, undefined, undefined]),
    confidence: s.pick(['EXTRACTED', 'INFERRED', 'AMBIGUOUS', 'extracted', 'WEIRD', undefined]), confidence_score: s.pick([undefined, null, 0.5, 1, '0.25']),
  });
  // Импорты модулей: по ним ищутся namespace-вызовы.
  for (const target of ['src/m.mjs', 'src/lib/index.ts']) {
    for (const from of s.some(['src/a.ts', 'src/b.tsx', 'src/d.cjs'], 0.6)) links.push({ source: `f:${from}`, target: `f:${target}`, relation: s.pick(['imports', 'imports_from']), source_file: s.pick([from, undefined]) });
  }
  const raw = { nodes, [s.pick(['links', 'edges'])]: links };
  const analysis = s.pick([null, { gods: ['load()', { label: 'Panel' }, { label: 'SAVE()' }, {}] }]);
  const index = buildGraphIndex(raw, analysis);
  const query = s.pick([...LABELS, ...ids.map(String), 'load()']);
  const dep = { label: s.pick([...LABELS, undefined]), relation: s.pick(['calls', 'imports', '']), file: s.pick(PATHS), line: s.int(99) };
  const enriched = check(`enrichAffectedDep #${seed}`, () => G.enrichAffectedDep(dep, query, index));
  if (enriched.confidence) hit('enriched');
  if (enriched.seedIsGodNode) hit('god');
  check(`resolveUniqueNode #${seed}`, () => G.resolveUniqueNode(index, query));

  const affectedReply = () => Array.from({ length: s.int(7) }, () => {
    const label = s.pick(LABELS) || 'x';
    return s.pick([`- ${label} [${s.pick(['calls', 'uses', 'imports_from'])}] ${s.pick(PATHS)}:${s.pick(['L', ''])}${s.pick([1, 42, '007'])}${s.pick(['', '  ', '\r'])}`, 'мусор', '- a [b] c', '']);
  }).join('\n');
  // Ответ по рёбрам самого графа: иначе обогащать нечем.
  const graphReply = (q) => {
    const seeds = new Set(nodes.filter((n) => n?.id != null && (String(n.id) === q || G.bareLabel(n.label) === G.bareLabel(q))).map((n) => String(n.id)));
    return links.filter((e) => e && seeds.has(String(e.target)) && e.relation).map((e) => {
      const from = nodes.find((n) => n && n.id === e.source);
      return `- ${from?.label || 'x'} [${e.relation}] ${e.source_file || from?.source_file || 'нет.ts'}:L${s.int(200)}`;
    }).join('\n') || 'No affected nodes found';
  };
  const answers = new Map();
  const answer = (q) => {
    if (!answers.has(q)) {
      answers.set(q, s.pick([
        ...Array(4).fill({ stdout: graphReply(q) }),
        { stdout: affectedReply() }, { stdout: affectedReply() }, { stdout: affectedReply() }, { stdout: 'No affected nodes found' }, { stdout: `No unique node match for ${q}` },
        { stdout: 'No node matching' }, { error: { code: 3, stderr: `Ambiguous: '${q}' matches 3 nodes` } }, { error: { code: 3, stderr: `Ambiguous: '${q}' matches 3 nodes` } },
        { error: { code: 4, stderr: 'No unique node match' } }, { error: { code: 1, stderr: 'boom' } }, { error: { code: 'ENOENT' } }, { error: { code: 4, killed: true, stdout: 'No unique node match' } },
      ]));
    }
    return answers.get(q);
  };
  const report = s.pick(REPORTS);
  const files = Object.fromEntries(s.some(Object.entries(TEXTS), 0.85));
  const symbols = s.pick([[], s.some(['load', 'save()', 'get_x', 'Panel', 'run', '$fn', 'load', 'toString', 'constructor', 'n1', `длинное${'x'.repeat(130)}`], 0.5)]);
  const changedPaths = s.pick([undefined, [], s.some([...PATHS, 'web/new.vue', 'new/n.rs'], 0.35), s.some(PATHS, 0.35)]);
  const broken = s.next() < 0.08;
  const client = G.createGraphifyClient({
    graphify: { bin: 'graphify', graph: 'g/graph.json', report: 'g/report.md', depth: 2, dropAmbiguous: s.pick([undefined, true, false]) },
    limits: { concurrency: 3, godNodeThreshold: s.pick([2, 20]), maxDepsPerSymbol: s.pick([1, 20, 0]) },
  }, {
    access: async () => {},
    readFile: async (path) => {
      if (path === 'g/graph.json') return broken ? '{' : JSON.stringify(raw);
      if (path.endsWith('.graphify_analysis.json') && analysis) return JSON.stringify(analysis);
      if (path === 'g/report.md' && report !== null) return report;
      if (Object.hasOwn(files, path)) return files[path];
      throw new Error('ENOENT');
    },
    execFileP: async (bin, args) => {
      if (bin === 'git') return { stdout: 'abcdef1234567\n' };
      const { stdout, error } = answer(args[1]);
      if (error) throw Object.assign(new Error('x'), error);
      return { stdout };
    },
  });
  const run = async () => { const { blocks, metrics } = await client.buildBlastRadius(symbols, { changedPaths }); return { blocks, metrics }; };
  forceJs(true);
  const js = await run();
  forceJs(false);
  compare(`buildBlastRadius #${seed}`, await run(), js);
  hit('blocks', js.blocks.length);
  hit('namespace', js.blocks.filter((b) => /`(?:a\.ts|b\.tsx|d\.cjs)` @/.test(b)).length);
  hit('cross', js.metrics.cross_community);
  for (const reason of Object.keys(js.metrics.skip_reasons)) hit(`reason:${reason}`);
  for (const u of js.metrics.unresolved_symbols) { hit(`kind:${u.kind}`); if (u.retried_id) hit('retried'); }
  if (check(`blastUnavailableReason #${seed}`, () => G.blastUnavailableReason(js.metrics))) hit('unavailable');
}
const DEPS = [
  { label: 'a()', file: 'x.ts', line: 3, relation: 'calls', confidence: 'inferred' }, { label: 'longer()', file: 'x.ts', line: 4, confidence: 'INFERRED' },
  { file: 'x.ts', line: 1, confidence: 'AMBIGUOUS' }, { label: 'B_[1]*`', file: 'dir_a/y.ts', line: 1234567, relation: 'imports_from', confidence: 'EXTRACTED', crossCommunity: true },
  { label: '🔴🔴', file: 'z.ts', line: 1 }, { label: 'abc', file: 'z.ts', line: 2 },
];
for (const limits of [{ godNodeThreshold: 2, maxDepsPerSymbol: 1 }, { godNodeThreshold: 20, maxDepsPerSymbol: 20 }, { godNodeThreshold: Infinity, maxDepsPerSymbol: Infinity }]) {
  for (const seedIsGodNode of [true, false]) check('formatBlastBlock', () => G.formatBlastBlock('get_`x`', DEPS, limits, { seedIsGodNode }));
}
for (const d of DEPS) check('formatDepEntry', () => G.formatDepEntry(d));
for (const dropAmbiguous of [true, false]) check('dedupeDepsByFile', () => G.dedupeDepsByFile(DEPS, { dropAmbiguous }));
for (const [path, text] of Object.entries(TEXTS)) {
  for (const symbol of ['load', 'save', '$fn', 'Panel', 'get_x', 'a.b', '', '1x']) {
    if (check(`definesSymbol ${path} ${symbol}`, () => G.definesSymbol(text, symbol))) hit('defines');
    for (const target of ['src/m.mjs', 'src/lib/index.ts']) hit('nsCalls', check(`findNamespaceCalls ${path} ${symbol}`, () => G.findNamespaceCalls(text, path, target, symbol)).length);
  }
}

const EXPECTED_HITS = [
  'cards', 'viaImport', 'chunkCards', 'chunkDropped', 'appDir', 'skip:visible', 'skip:package_import', 'skip:unresolved', 'skip:local_shadow', 'skip:stale_graph', 'skip:unreadable', 'skip:no_location', 'enriched', 'god',
  'blocks', 'namespace', 'cross', 'retried', 'unavailable', 'defines', 'nsCalls', 'kind:ambiguous', 'kind:not_found', 'kind:unique_in_index', 'kind:outside_graph',
  ...['graph_stale', 'graph_build_commit_unknown', 'graph_freshness_unknown', 'no_symbols_in_diff', 'graph_enrichment_unavailable', 'symbol_outside_graph', 'symbol_unresolved',
    'no_dependents', 'ambiguous_only', 'graphify_unparsed_output', 'graphify_error', 'graphify_timeout', 'graphify_unavailable'].map((r) => `reason:${r}`),
];
for (const name of EXPECTED_HITS) if (!hits[name]) failures.push(`корпус не задел ветку «${name}»`);
if (process.env.PARITY_HITS) console.log(hits);
if (failures.length) {
  console.error(`graph-modules parity: ${failures.length} расхождений из ${compared}`);
  for (const f of failures.slice(0, 15)) console.error(`  ✗ ${f}`);
  process.exit(1);
}
console.log(`graph-modules parity: ${compared} сравнений, расхождений нет (файлов: ${files.length}, узлов графа: ${nodes.length})`);
