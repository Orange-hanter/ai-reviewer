/**
 * R6: eslint pre-scan на changed files (детерминизм + dedup LLM).
 *
 * Логика — Rust (rust/src/prescan.rs), запуск eslint — здесь. Функции `*Js` — копия для запуска без
 * бинаря (RFC 20), сверка — rust/parity/prescan.parity.mjs.
 */

import { access } from 'node:fs/promises';
import { resolve } from 'node:path';
import { getProfile } from './profile.mjs';
import {
  selectLintableEntries,
  resolvePrescanDiffKeyJs,
  buildPrescanPromptSectionJs,
  toolPathToAppPath,
  toolPathToAppPathJs,
  runCommand,
  logToolFailure,
  planLint,
  stripAppDir,
  runPrescanRust,
  layoutPayload,
  pathMapPayload,
  blockRulesPayload,
} from './prescan-shared.mjs';

export {
  normalizeAppPath,
  isLintablePath,
  selectLintableEntries,
  buildPrescanPathMap,
  resolvePrescanDiffKey,
  buildPrescanPromptSection,
  toolPathToAppPath,
} from './prescan-shared.mjs';

export {
  runCombinedPrescan,
  createPrescanRunner,
  formatPrescanLog,
} from './prescan-runner.mjs';

const DEFAULT_BLOCK_RULES = ['no-restricted-imports', 'no-restricted-globals'];
const NIT_RULES = new Set(['max-len']);

/** @deprecated Используй diffKey из selectLintableEntries; оставлен для совместимости. */
export function diffRelativePath(path, layout = getProfile().layout) {
  return stripAppDir(path, layout.appDir);
}

export function selectLintablePaths(changedPaths, max = 30) {
  return selectLintableEntries(changedPaths, max).entries.map((e) => e.appPath);
}

/** eslint abs path → путь от корня репозитория (как в diff). */
export function eslintAbsToAppPath(abs, cwd = process.cwd()) {
  return toolPathToAppPath(abs, cwd);
}

/** eslint ruleId → severity для AI gate; blockRules → critical. */
export function mapEslintRuleSeverity(ruleId, eslintSeverity = 2, blockRules) {
  return runPrescanRust('eslintSeverity', {
    ruleId, severity: eslintSeverity, blockRules: blockRulesPayload(blockRules),
  }) ?? mapEslintRuleSeverityJs(ruleId, eslintSeverity, blockRules);
}

function mapEslintRuleSeverityJs(ruleId, eslintSeverity = 2, blockRules) {
  const rules = blockRules instanceof Set ? blockRules : new Set(blockRules || DEFAULT_BLOCK_RULES);
  if (rules.has(ruleId)) return 'critical';
  if (NIT_RULES.has(ruleId)) return 'nit';
  return eslintSeverity === 2 ? 'major' : 'minor';
}

/** Парсит stdout eslint --format json → findings. */
export function eslintJsonToFindings(results, opts = {}) {
  return eslintReport(results, opts).findings;
}

/** Находки и секция промпта. Мосту — только читаемые поля: `source` в выводе eslint — весь файл. */
function eslintReport(results, { blockRules, pathMap } = {}) {
  if (!Array.isArray(results)) return { findings: [], promptSection: '' };
  const rust = runPrescanRust('eslintFindings', {
    files: results.map((file) => ({
      filePath: file?.filePath,
      messages: Array.from(file?.messages || [], (m) => m && {
        ruleId: m.ruleId, severity: m.severity, line: m.line, message: m.message,
      }),
    })),
    blockRules: blockRulesPayload(blockRules),
    pathMap: pathMapPayload(pathMap),
    cwd: process.cwd(),
    layout: layoutPayload(),
  });
  if (rust) return rust;
  const findings = eslintJsonToFindingsJs(results, { blockRules, pathMap });
  return { findings, promptSection: buildPrescanPromptSectionJs(findings) };
}

function eslintJsonToFindingsJs(results, { blockRules, pathMap }) {
  const rules = blockRules instanceof Set ? blockRules : new Set(blockRules || DEFAULT_BLOCK_RULES);
  const findings = [];
  for (const file of results) {
    const appPath = toolPathToAppPathJs(file.filePath || '');
    const fileKey = resolvePrescanDiffKeyJs(appPath, pathMap);
    for (const msg of file.messages || []) {
      if (!msg || msg.severity === 0) continue;
      const ruleId = msg.ruleId || 'eslint';
      const severity = mapEslintRuleSeverityJs(ruleId, msg.severity, rules);
      findings.push({
        file: fileKey,
        line: Number(msg.line) || 0,
        severity,
        confidence: 1,
        title: `eslint: ${ruleId}`,
        body: String(msg.message || '').trim(),
        model: 'eslint-prescan',
        prescan: true,
        ruleId,
        prescanBlock: rules.has(ruleId),
      });
    }
  }
  return findings;
}

/** Место находки: файл и корзина по три строки. */
export function findingLocationKey(f) {
  return runPrescanRust('locationKey', { finding: placePayload(f) }) ?? findingLocationKeyJs(f);
}

/** Поля находки, по которым судит дедуп. */
const placePayload = (f) => ({ file: f.file, line: f.line, severity: f.severity });

function findingLocationKeyJs(f) {
  return `${f.file}|${f.line > 0 ? Math.floor((f.line - 1) / 3) : 'out'}`;
}

function locationKeyAliases(f) {
  const p = f.file || '';
  const keys = new Set([findingLocationKeyJs(f)]);
  // Одна и та же точка кода приходит и с префиксом appDir (от линтера), и без него (из diff):
  // сравниваем оба варианта, иначе дедуп с LLM промахивается ровно на этом префиксе.
  const { appDir } = getProfile().layout;
  if (!appDir || !p) return keys;
  if (p.startsWith(`${appDir}/`)) keys.add(findingLocationKeyJs({ ...f, file: p.slice(appDir.length + 1) }));
  else keys.add(findingLocationKeyJs({ ...f, file: `${appDir}/${p}` }));
  return keys;
}

const SEVERITY_RANK = { critical: 0, major: 1, minor: 2, nit: 3 };
const severityRank = (s) => SEVERITY_RANK[s] ?? 9;

/** Убирает LLM-findings на тех же file|line-bucket, что уже покрыты prescan.
 *
 * Покрытие — только prescan-находкой НЕ НИЖЕ по severity. Бакет — это три строки, а не
 * тема: `max-len` на соседней строке не говорит ничего о critical «SQL-инъекция», и
 * безусловный дедуп выбрасывал блокер, который сам prescan не блокирует (RFC 17). */
export function dedupeAgainstPrescan(llmFindings, prescanFindings) {
  if (!prescanFindings.length) return llmFindings;
  const kept = runPrescanRust('uncovered', {
    llm: llmFindings.map(placePayload),
    prescan: prescanFindings.map(placePayload),
    appDir: getProfile().layout.appDir || '',
  });
  return kept ? kept.map((i) => llmFindings[i]) : dedupeAgainstPrescanJs(llmFindings, prescanFindings);
}

function dedupeAgainstPrescanJs(llmFindings, prescanFindings) {
  const covered = new Map();
  for (const f of prescanFindings) {
    const rank = severityRank(f.severity);
    for (const k of locationKeyAliases(f)) {
      if (!covered.has(k) || rank < covered.get(k)) covered.set(k, rank);
    }
  }
  return llmFindings.filter((f) => {
    const rank = severityRank(f.severity);
    for (const k of locationKeyAliases(f)) {
      if (covered.has(k) && covered.get(k) <= rank) return false;
    }
    return true;
  });
}

/** Запуск eslint на изменённых lintable-файлах; fail-open при сбое. */
export async function runEslintPrescan(changedPaths, cfg, log = () => {}) {
  const { prescan } = cfg;
  if (!prescan?.enabled) return { findings: [], promptSection: '', scanned: 0 };

  const appDir = resolve(process.cwd(), prescan.appDir || '.');
  try {
    await access(resolve(appDir, 'node_modules/eslint/package.json'));
  } catch {
    log(`prescan: eslint недоступен (нет node_modules в ${prescan.appDir || '.'}) — skip`);
    return { findings: [], promptSection: '', scanned: 0, skipped: 'no-eslint' };
  }

  let plan;
  try {
    plan = planLint('eslint', changedPaths, prescan, log);
    const { total, truncated } = plan;
    const scanned = plan.args.length;
    if (!scanned) return { findings: [], promptSection: '', scanned: 0 };

    const localBin = resolve(appDir, 'node_modules/.bin/eslint');
    let bin;
    let eslintArgs = ['--format', 'json', '--no-error-on-unmatched-pattern', ...plan.args];
    try {
      await access(localBin);
      bin = localBin;
    } catch {
      bin = prescan.eslintBin || 'npx';
      eslintArgs = ['eslint', ...eslintArgs];
    }

    const { code, stdout, stderr } = await runCommand(bin, eslintArgs, { cwd: appDir });
    if (!stdout.trim()) {
      const error = logToolFailure(log, 'eslint', { code, stdout, stderr });
      return { findings: [], promptSection: '', scanned, eslintExit: code, lintableTotal: total, truncated, error };
    }
    // Разбор остаётся в JS: в сообщении eslint может быть непарный суррогат из строки кода PR —
    // строка Rust его не хранит, и весь вывод ушёл бы в «bad json».
    let parsed;
    try {
      parsed = JSON.parse(stdout);
    } catch {
      log('prescan eslint: не JSON stdout');
      return { findings: [], promptSection: '', scanned, lintableTotal: total, truncated, error: 'bad json' };
    }
    const blockList = prescan.blockRules?.filter(Boolean);
    const { findings, promptSection } = eslintReport(parsed, {
      blockRules: new Set(blockList?.length ? blockList : DEFAULT_BLOCK_RULES), pathMap: plan.pathMap,
    });
    return { findings, promptSection, scanned, lintableTotal: total, truncated, eslintExit: code };
  } catch (e) {
    if (e?.rustTimeout) throw e; // исход решает runReview (REL-001)
    log(`prescan eslint failed (fail-open): ${e.message}`);
    return {
      findings: [], promptSection: '', scanned: 0, lintableTotal: plan?.total, truncated: plan?.truncated,
      error: e.message,
    };
  }
}
