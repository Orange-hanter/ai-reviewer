/**
 * Shared path helpers + prompt для eslint/ast-grep prescan (без циклических импортов).
 *
 * Логика — Rust (rust/src/prescan.rs), запуск процессов — здесь. Функции `*Js` — копия для запуска
 * без бинаря (RFC 20), сверка — rust/parity/prescan.parity.mjs.
 */

import { spawn } from 'node:child_process';
import { relative, resolve } from 'node:path';
import { getProfile } from './profile.mjs';
import { rustModule } from './rust-bin.mjs';

export const runPrescanRust = rustModule('prescan');

/** NaN и Infinity — строками: в JSON их нет. */
const num = (x) => (Number.isFinite(Number(x)) ? Number(x) : String(Number(x)));

/** Регекс профиля для моста: диалект JS разбирает крейт regress. */
export const regexPayload = (re) => (re ? [re.source, re.flags] : null);

/** Раскладка для моста; без аргумента — из профиля. */
export function layoutPayload(layout) {
  const { appDir, appPrefix, lintable } = layoutOf(layout);
  return { appDir: appDir || '', appPrefix: regexPayload(appPrefix), lintable: regexPayload(lintable) };
}

/** Карта путей и список блок-правил для моста: Map → пары, Set → массив, нет значения → null. */
export const pathMapPayload = (pathMap) => (pathMap ? [...pathMap] : []);
export const blockRulesPayload = (rules) => (rules ? [...rules] : null);

/**
 * Раскладка каталогов проекта (профиль): где лежит код, который линтуем, и как путь из diff
 * превращается в путь относительно корня репозитория. Без профиля — корень репозитория.
 */
function layoutOf(layout) {
  return layout || getProfile().layout;
}

/** Путь как в git diff → путь от корня репозитория (для eslint cwd = appDir). */
export function normalizeAppPath(path, layout) {
  return runPrescanRust('normalizeAppPath', { path: String(path || ''), layout: layoutPayload(layout) })
    ?? normalizeAppPathJs(path, layout);
}

export function normalizeAppPathJs(path, layout) {
  const { appDir, appPrefix } = layoutOf(layout);
  const p = String(path || '');
  if (!appDir) return p;
  if (p === appDir || p.startsWith(`${appDir}/`)) return p;
  // Diff иногда приходит путями без каталога приложения (монорепо-инструменты): вернуть
  // префикс можно только известным слоям, иначе `docs/x.ts` уехал бы в `app/docs/x.ts`.
  if (appPrefix?.test(p)) return `${appDir}/${p}`;
  return p;
}

export function isLintablePath(path, layout) {
  return runPrescanRust('isLintablePath', { path: String(path || ''), layout: layoutPayload(layout) })
    ?? isLintablePathJs(path, layout);
}

function isLintablePathJs(path, layout) {
  const l = layoutOf(layout);
  return Boolean(l.lintable?.test(normalizeAppPathJs(path, l)));
}

/** Lintable файлы с сохранением ключа diff (`+++ b/...`). */
export function selectLintableEntries(changedPaths, max = 30) {
  return runPrescanRust('selectLintableEntries', { paths: [...changedPaths], max: num(max), layout: layoutPayload() })
    ?? selectLintableEntriesJs(changedPaths, max);
}

function selectLintableEntriesJs(changedPaths, max) {
  const seen = new Set();
  const entries = [];
  for (const diffKey of changedPaths) {
    if (!isLintablePathJs(diffKey)) continue;
    const appPath = normalizeAppPathJs(diffKey);
    if (seen.has(appPath)) continue;
    seen.add(appPath);
    entries.push({ appPath, diffKey });
  }
  const truncated = entries.length > max;
  return { entries: entries.slice(0, max), total: entries.length, truncated };
}

/**
 * Что запускать: `{args, pathMap, total, truncated}` — аргументы-пути от `prescan.appDir` (cwd
 * линтера) и карта «путь приложения → ключ diff». Обрезка по `maxFiles` пишется в лог.
 */
export function planLint(tool, changedPaths, prescan, log) {
  const { maxFiles = 30 } = prescan;
  const appDir = prescan.appDir || '';
  const plan = runPrescanRust('plan', {
    tool, paths: [...changedPaths], max: num(maxFiles), appDir, layout: layoutPayload(),
  }) ?? planLintJs(tool, changedPaths, maxFiles, appDir);
  if (plan.log) log(plan.log);
  return { ...plan, pathMap: new Map(plan.pathMap) };
}

function planLintJs(tool, changedPaths, maxFiles, appDir) {
  const { entries, total, truncated } = selectLintableEntriesJs(changedPaths, maxFiles);
  const text = tool === 'eslint'
    ? `prescan: lintable файлов ${total} > лимита ${maxFiles} — сканируем первые ${maxFiles}`
    : `prescan ${tool}: lintable файлов ${total} > лимита ${maxFiles}`;
  return {
    args: entries.map((e) => toolPathArg(stripAppDir(e.appPath, appDir))),
    pathMap: [...buildPrescanPathMap(entries)],
    total,
    truncated,
    log: truncated ? text : null,
  };
}

/** Путь от корня репозитория → путь относительно appDir (cwd линтера). */
export function stripAppDir(path, appDir) {
  if (!appDir) return path;
  return path.startsWith(`${appDir}/`) ? path.slice(appDir.length + 1) : path;
}

export function buildPrescanPathMap(entries) {
  const map = new Map();
  for (const { appPath, diffKey } of entries) map.set(appPath, diffKey);
  return map;
}

/** Ключ finding.file = путь как в diff (для inline + dedup с LLM). */
export function resolvePrescanDiffKey(appPath, pathMap) {
  return runPrescanRust('resolveDiffKey', {
    path: String(appPath || ''), pathMap: pathMapPayload(pathMap), layout: layoutPayload(),
  }) ?? resolvePrescanDiffKeyJs(appPath, pathMap);
}

export function resolvePrescanDiffKeyJs(appPath, pathMap) {
  const norm = normalizeAppPathJs(appPath);
  if (pathMap?.has(norm)) return pathMap.get(norm);
  return norm;
}

/** eslint / ast-grep abs path → путь от корня репозитория (как в diff). */
export function toolPathToAppPath(absOrRel, cwd = process.cwd(), layout) {
  return runPrescanRust('toolPathToAppPath', {
    path: String(absOrRel || ''), cwd: resolve(cwd), layout: layoutPayload(layout),
  }) ?? toolPathToAppPathJs(absOrRel, cwd, layout);
}

export function toolPathToAppPathJs(absOrRel, cwd = process.cwd(), layout) {
  const l = layoutOf(layout);
  const appPrefix = l.appDir ? `${l.appDir}/` : '';
  const norm = String(absOrRel || '').replace(/\\/g, '/');
  if (appPrefix && norm.startsWith(appPrefix)) return norm;
  if (appPrefix) {
    const inApp = norm.indexOf(`/${appPrefix}`);
    if (inApp >= 0) return norm.slice(inApp + 1);
  }
  if (!norm.startsWith('/') && !/^[A-Za-z]:/.test(norm)) {
    return normalizeAppPathJs(norm, l);
  }
  const rel = relative(cwd, norm).replace(/\\/g, '/');
  if (appPrefix && rel.startsWith(appPrefix)) return rel;
  if (rel && !rel.startsWith('..')) return normalizeAppPathJs(rel, l);
  return norm;
}

export function buildPrescanPromptSection(findings) {
  return runPrescanRust('promptSection', { findings }) ?? buildPrescanPromptSectionJs(findings);
}

export function buildPrescanPromptSectionJs(findings) {
  if (!findings.length) return '';
  const lines = findings.map(
    (f) => `- [${f.severity}] \`${f.file}:${f.line}\` — ${f.title}: ${f.body}`,
  );
  return `${lines.join('\n')}\n\nDo NOT repeat these deterministic pre-scan findings (eslint/ast-grep) — they are already reported.`;
}

/** Часть JS-копии сводки (`runCombinedPrescan`); с бинарём её собирает Rust. */
export function mergePrescanSkipped(...parts) {
  const s = parts.filter(Boolean);
  return s.length ? s.join('+') : undefined;
}

/** Ненулевой код линтера: пишет строку в лог и возвращает `error` на случай пустого stdout. */
export function logToolFailure(log, label, { code, stdout, stderr }) {
  if (code === 0) return undefined;
  const r = runPrescanRust('toolFailure', { label, code, stdout, stderr }) ?? toolFailureJs(label, { code, stdout, stderr });
  log(r.log);
  return r.error;
}

function toolFailureJs(label, { code, stdout, stderr }) {
  const msg = (stderr || stdout || '').trim().slice(0, 300);
  return {
    log: `prescan ${label} exit ${code}${msg ? `: ${msg}` : ''}`,
    error: (stderr || stdout || 'empty stdout').trim().slice(0, 200),
  };
}

/** Часть JS-копии сводки, как и mergePrescanSkipped. */
export function mergeLintableTotal(...values) {
  let max = 0;
  for (const v of values) {
    if (typeof v === 'number' && v > max) max = v;
  }
  return max > 0 ? max : undefined;
}

/**
 * Путь файла → позиционный аргумент линтера. Пути приходят из диффа PR: файл
 * `--config=evil.ts` без префикса eslint/ast-grep прочли бы как опцию. `./` вместо
 * `--` — потому что eslint может идти через `npx`, который `--` трактует сам;
 * обычные пути не меняются, а eslint (абсолютный filePath) и ast-grep (`file`
 * без `./`) отдают в выводе тот же путь, что и без префикса. Часть JS-копии `planLint`.
 */
export function toolPathArg(path) {
  return path.startsWith('-') ? `./${path}` : path;
}

export function runCommand(cmd, args, { cwd, maxBuffer = 10_000_000 } = {}) {
  return new Promise((resolvePromise, reject) => {
    const child = spawn(cmd, args, { cwd, stdio: ['ignore', 'pipe', 'pipe'] });
    let stdout = '';
    let stderr = '';
    let settled = false;

    const finish = (fn, value) => {
      if (settled) return;
      settled = true;
      cleanup();
      fn(value);
    };

    const onStdout = (d) => {
      if (settled) return;
      const next = stdout + d;
      if (next.length > maxBuffer) {
        child.kill();
        finish(reject, new Error(`prescan stdout/stderr exceeded ${maxBuffer} bytes`));
        return;
      }
      stdout = next;
    };
    const onStderr = (d) => {
      if (settled) return;
      const next = stderr + d;
      if (next.length > maxBuffer) {
        child.kill();
        finish(reject, new Error(`prescan stdout/stderr exceeded ${maxBuffer} bytes`));
        return;
      }
      stderr = next;
    };
    const cleanup = () => {
      child.stdout.removeListener('data', onStdout);
      child.stderr.removeListener('data', onStderr);
      child.removeAllListeners('error');
      child.removeAllListeners('close');
    };
    child.stdout.on('data', onStdout);
    child.stderr.on('data', onStderr);
    child.on('error', (e) => finish(reject, e));
    child.on('close', (code) => {
      finish(resolvePromise, { code: code ?? 1, stdout, stderr });
    });
  });
}
