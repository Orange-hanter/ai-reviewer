/**
 * Parity: Rust ↔ JS-копии для prescan — lib/prescan.mjs, lib/prescan-shared.mjs,
 * lib/prescan-runner.mjs и lib/astgrep.mjs.
 *
 * Запуск: node rust/parity/prescan.parity.mjs   (требует cargo build)
 *
 * Входы псевдослучайные с фиксированным seed: профили (раскладка, scope и allow правил), пути диффа,
 * вывод eslint и ast-grep, находки LLM — вместе с полями чужих типов, пустыми и отсутствующими.
 * Rust-owned, во входы не попадает: `/appDir/` в абсолютном пути раньше настоящего (JS берёт первое
 * вхождение, даже внутри другого каталога), хвостовой слэш у пути линтера и вывод упавшего линтера
 * из одних пробелов (JS отдаёт пустой `error`), лимит NaN или меньше нуля, cwd ast-grep (JS не
 * возвращает appDir каталогам вне layerDirs), обратный слэш в POSIX-пути (JS читает его как `/`).
 *
 * Счётчики веток держат от совпадения двух пустых ответов: PARITY_HITS=1 их печатает.
 */

import { existsSync } from 'node:fs';
import { relative } from 'node:path';
import { defaultRustBin } from '../../lib/rust-bin.mjs';
import { normalizeProfile, setProfile } from '../../lib/profile.mjs';
import * as S from '../../lib/prescan-shared.mjs';
import * as P from '../../lib/prescan.mjs';
import * as A from '../../lib/astgrep.mjs';

const MODULES = ['prescan', 'astgrep'];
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
const hits = {};
const hit = (name, on = true) => { hits[name] = (hits[name] || 0) + (on ? 1 : 0); };

/** Одно и то же через обёртку: JS-копией и бинарём. Возвращает ответ JS. */
function check(label, fn) {
  forceJs(true);
  const js = fn();
  forceJs(false);
  compare(label, fn(), js);
  return js;
}
function compare(label, rust, js) {
  compared += 1;
  // Порядок ключей не сверяется: отчёт читает поля по имени.
  const flat = (v) => JSON.stringify(v, (_, x) => (x && typeof x === 'object' && !Array.isArray(x)
    ? Object.fromEntries(Object.entries(x).sort(([a], [b]) => (a < b ? -1 : 1))) : x));
  if (flat(js) !== flat(rust)) failures.push(`${label}\n    js:   ${flat(js)?.slice(0, 600)}\n    rust: ${flat(rust)?.slice(0, 600)}`);
}

let state = 20260104;
const rnd = () => {
  state = (state + 0x6d2b79f5) | 0;
  let t = Math.imul(state ^ (state >>> 15), 1 | state);
  t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
  return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
};
const pick = (list) => list[Math.floor(rnd() * list.length)];
const many = (max, fn) => Array.from({ length: Math.floor(rnd() * (max + 1)) }, fn);

const PROFILES = [
  {},
  { layout: { appDir: 'app', layerDirs: ['client', 'server', 'shared'] } },
  {
    layout: { appDir: './packages/api/', layerDirs: ['src', 'lib'], lintable: '(?<!\\.d)\\.[jt]sx?$' },
    astgrep: { scopes: { 'raw-x-forwarded-for': '^packages/api/src/', r1: '(?!.*test)' }, allow: { r1: ['src/a.ts', 'packages/api/src/a.ts'] } },
  },
  {
    layout: { appDir: 'app', layerDirs: ['client', 'server'], lintable: '^app/.*\\.(ts|TSX)$' },
    astgrep: { scopes: { r1: '^app/server/' }, allow: { 'raw-x-forwarded-for': 'app/server/a.ts' } },
  },
].map((raw) => normalizeProfile(raw));

const DIRS = ['', 'app/', 'app/server/', 'server/', 'client/x/', 'src/', 'packages/api/src/', 'packages/api/', 'docs/', '-', 'app/-', 'Ünï/'];
const NAMES = ['a.ts', 'a.TS', 'b.tsx', 'c.d.ts', 'a.test.js', 'README.md', '--config=evil.ts', 'имя 1.ts', '😀.ts', 'x', ''];
const path = () => pick(DIRS) + pick(NAMES);
const cwd = process.cwd();
const TOOL_ROOTS = ['', './', `${cwd}/`, `${cwd}/app/`, `${cwd}/../`, '/other/', '/x/app/', 'C:\\repo\\app\\', 'C:/repo/', `${cwd}/packages/api/`, `${cwd}//./`];
/** Путь внутри репозитория, где `/appDir/` стоит не в начале, или хвостовой слэш: см. Rust-owned. */
const rustOwned = (raw) => raw.endsWith('/') || PROFILES.some(({ layout: { appDir } }) => appDir
  && relative(cwd, raw).includes(`/${appDir}/`) && !relative(cwd, raw).startsWith('..'));
const toolPath = () => {
  for (;;) {
    const raw = rnd() < 0.04 ? cwd : pick(TOOL_ROOTS) + path();
    if (!rustOwned(raw)) return raw;
  }
};
// Массива нет намеренно: message у обоих линтеров — строка, а общий js_to_string пишет массив иначе, чем JS.
const TEXTS = ['', ' ', ' нельзя импортировать \n', "'x' is restricted", '\u00a0 a \ufeff', '😀'.repeat(200), 'строка\nдве', undefined, null, 0, 42, true, { a: 1 }];
const LINES = [0, 1, 2, 3, 4, 10, 11, 12, 13, 1e21, -3, 2.5, '7', ' 8 ', 'x', null, undefined, true, [5], {}];
const RULES = ['no-restricted-imports', 'no-restricted-globals', 'max-len', 'eqeqeq', 'raw-x-forwarded-for', 'r1', null, undefined, ''];
const BLOCK = [undefined, [], ['eqeqeq', 'r1'], new Set(['max-len', 'raw-x-forwarded-for'])];

for (let i = 0; i < 260; i += 1) {
  const profile = PROFILES[i % PROFILES.length];
  setProfile(profile);
  const tag = `#${i} профиль ${i % PROFILES.length}`;
  const changed = many(9, path);

  const p = pick(changed) ?? '';
  hit('префикс appDir восстановлен', check(`normalizeAppPath ${tag} ${p}`, () => S.normalizeAppPath(p)) !== p);
  check(`isLintablePath ${tag} ${p}`, () => S.isLintablePath(p));
  const max = pick([undefined, 0, 1, 3, 30, 2.7]);
  const sel = check(`selectLintableEntries ${tag} max=${max}`, () => S.selectLintableEntries(changed, max));
  hit('обрезка по лимиту', sel.truncated);
  hit('дубль по пути приложения', sel.total < changed.filter((c) => S.isLintablePath(c)).length);

  const appDir = pick([profile.layout.appDir, '', 'app', undefined]);
  for (const tool of ['eslint', 'ast-grep']) {
    const plan = check(`planLint ${tool} ${tag}`, () => {
      const logs = [];
      const r = S.planLint(tool, changed, { appDir, maxFiles: max }, (s) => logs.push(s));
      return { ...r, log: undefined, logs, pathMap: [...r.pathMap] };
    });
    hit('путь с дефисом защищён', plan.args.some((a) => a.startsWith('./-')));
  }
  const pathMap = pick([undefined, S.buildPrescanPathMap(sel.entries)]);

  // Линтер чаще называет файлы, которые ему передали.
  const linted = () => (sel.entries.length && rnd() < 0.7 ? `${pick(['', `${cwd}/`])}${pick(sel.entries).appPath}` : toolPath());
  const raw = linted();
  const from = pick([undefined, cwd, '/repo']);
  const back = check(`toolPathToAppPath ${tag} ${raw} от ${from}`, () => S.toolPathToAppPath(raw, from));
  hit('путь линтера переписан', back !== raw);
  hit('ключ diff отличается от пути', check(`resolveDiffKey ${tag} ${back}`, () => S.resolvePrescanDiffKey(back, pathMap)) !== back);

  const blockRules = pick(BLOCK);
  const eslintFiles = many(4, () => ({
    filePath: pick([linted(), linted(), linted(), undefined]),
    source: 'не для моста',
    messages: pick([undefined, null, ...Array(6).fill(0)]) ?? many(4, () => (rnd() < 0.05 ? null : {
      ruleId: pick(RULES), severity: pick([0, 1, 2, 2, null, undefined, '2']), line: pick(LINES), message: pick(TEXTS),
    })),
  })).map((f) => ({ ...f, messages: f.messages || [] }));
  const eslint = check(`eslintJsonToFindings ${tag}`, () => P.eslintJsonToFindings(eslintFiles, { blockRules, pathMap }));
  hit('eslint: находка блокирует', eslint.some((f) => f.prescanBlock));
  hit('eslint: находка с ключом diff', eslint.some((f) => pathMap?.has(S.normalizeAppPath(f.file)) && pathMap.get(S.normalizeAppPath(f.file)) !== S.normalizeAppPath(f.file)));

  const stream = many(6, () => (rnd() < 0.1 ? pick(['', '  ', '{', 'null', '1', '[]']) : JSON.stringify({
    ruleId: pick(RULES), file: pick([linted(), linted(), undefined]), text: 'не для моста',
    severity: pick(['error', 'warning', 'INFO', 'hint', 'off', undefined, null, 3]), message: pick(TEXTS),
    range: pick([undefined, null, {}, { start: null }, { start: { line: pick(LINES.filter((l) => l == null || Number.isFinite(Number(l)))) } }, { start: { line: 3 } }]),
  }))).join('\n');
  const astgrep = check(`astgrepStreamToFindings ${tag}`, () => A.astgrepStreamToFindings(stream, { blockRules, pathMap }));
  hit('ast-grep: находка блокирует', astgrep.some((f) => f.prescanBlock));
  const loose = many(5, () => ({ ruleId: pick(['r1', 'raw-x-forwarded-for', 'r2']), file: path(), extra: i }));
  const kept = check(`filterAstgrepFindings ${tag}`, () => A.filterAstgrepFindings(loose));
  hit('ast-grep: правило не действует на файл', kept.length < loose.length);

  const prescan = [...eslint, ...astgrep];
  check(`promptSection ${tag}`, () => S.buildPrescanPromptSection(prescan));
  const llm = [
    ...prescan.map((f) => ({ ...f, line: pick([f.line, f.line + 1, null]), severity: pick(['critical', 'major', 'minor', 'nit', 'info']) })),
    ...many(3, () => ({ file: pick([path(), undefined, '']), line: pick(LINES), severity: pick(['critical', 'major', undefined]) })),
  ].map((f) => (rnd() < 0.3 && f.file?.startsWith('app/') ? { ...f, file: f.file.slice(4) } : f));
  const rest = check(`dedupeAgainstPrescan ${tag}`, () => P.dedupeAgainstPrescan(llm, prescan));
  hit('дедуп: снята', rest.length < llm.length);
  hit('дедуп: осталась', rest.length > 0);
  const one = pick(llm);
  if (one) check(`findingLocationKey ${tag}`, () => P.findingLocationKey(one));

  const out = { code: pick([0, 1, 2, 127]), stdout: pick(['', ' out\n', 'о'.repeat(400)]), stderr: pick(['', 'boom ', '😀'.repeat(301)]) };
  check(`logToolFailure ${tag}`, () => {
    const logs = [];
    return [S.logToolFailure((s) => logs.push(s), 'eslint', out), logs];
  });
  const result = {
    findings: prescan, scanned: pick([0, 3, undefined]), truncated: pick([true, false, undefined]),
    lintableTotal: pick([undefined, 40]), byTool: pick([undefined, { eslint: 1, astgrep: 2 }]), error: pick([undefined, '', '😀'.repeat(60)]),
  };
  check(`formatPrescanLog ${tag}`, () => P.formatPrescanLog(result));
}

for (const rule of RULES.slice(0, 6)) {
  for (const blockRules of BLOCK) {
    for (const level of [undefined, null, 0, 1, 2, '2']) check(`eslintSeverity ${rule} ${level}`, () => P.mapEslintRuleSeverity(rule, level, blockRules));
    for (const level of [undefined, 'error', 'warning', 'info', 'hint', 'x']) check(`astgrepSeverity ${rule} ${level}`, () => A.mapAstgrepRuleSeverity(rule, level, blockRules));
  }
}

// Сводка — через runCombinedPrescan: оба линтера выключены или недоступны.
for (const cfg of [
  { prescan: { enabled: false } },
  { prescan: { enabled: true, appDir: 'нет-такого', maxFiles: 5, astgrep: { enabled: true, configPath: '/нет/sgconfig.yml' } } },
  { prescan: { enabled: true, appDir: 'нет-такого', maxFiles: 1, astgrep: { enabled: true, bin: 'нет-такого-бинаря' } } },
]) {
  setProfile(PROFILES[0]);
  const run = async () => {
    const logs = [];
    return { ...await P.runCombinedPrescan(['a.ts', 'b.ts'], cfg, (s) => logs.push(s)), logs };
  };
  forceJs(true);
  const js = await run();
  forceJs(false);
  compare('runCombinedPrescan', await run(), js);
  hit('сводка: оба тега или ошибка', Boolean(js.skipped || js.error));
}

const idle = Object.entries(hits).filter(([, n]) => !n).map(([name]) => name);
if (process.env.PARITY_HITS === '1') console.log(hits);
if (idle.length) failures.push(`ветки не сработали ни разу: ${idle.join(', ')}`);
if (failures.length) {
  console.error(`✗ prescan: расхождений ${failures.length} из ${compared}`);
  for (const f of failures.slice(0, 15)) console.error(`  ${f}`);
  process.exit(1);
}
console.log(`✓ prescan: ${compared} сверок, расхождений нет`);
