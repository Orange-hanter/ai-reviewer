/** Orchestration: eslint + ast-grep prescan в параллель. Сводку и строку лога считает Rust (rust/src/prescan.rs). */

import { runEslintPrescan } from './prescan.mjs';
import { runAstgrepPrescan } from './astgrep.mjs';
import { mergePrescanSkipped, mergeLintableTotal, runPrescanRust } from './prescan-shared.mjs';

/** eslint + ast-grep параллельно; объединяет findings и prompt sections. */
export async function runCombinedPrescan(changedPaths, cfg, log = () => {}) {
  const [eslintResult, astgrepResult] = await Promise.all([
    runEslintPrescan(changedPaths, cfg, log),
    runAstgrepPrescan(changedPaths, cfg, log),
  ]);
  const slim = ({ findings, ...rest }) => rest;
  const summary = runPrescanRust('combine', { eslint: slim(eslintResult), astgrep: slim(astgrepResult) })
    ?? combineJs(eslintResult, astgrepResult);
  return {
    findings: [...eslintResult.findings, ...astgrepResult.findings],
    ...summary,
    eslint: eslintResult,
    astgrep: astgrepResult,
    byTool: {
      eslint: eslintResult.findings.length,
      astgrep: astgrepResult.findings.length,
    },
  };
}

function combineJs(eslintResult, astgrepResult) {
  const promptSection = [eslintResult.promptSection, astgrepResult.promptSection]
    .filter(Boolean)
    .join('\n\n');
  const errors = [eslintResult.error, astgrepResult.error].filter(Boolean);
  return {
    promptSection,
    scanned: eslintResult.scanned || astgrepResult.scanned || 0,
    lintableTotal: mergeLintableTotal(eslintResult.lintableTotal, astgrepResult.lintableTotal),
    truncated: eslintResult.truncated || astgrepResult.truncated || false,
    skipped: mergePrescanSkipped(eslintResult.skipped, astgrepResult.skipped),
    error: errors.length ? errors.join('; ') : undefined,
  };
}

export function createPrescanRunner(cfg, { log = () => {}, exec = runCombinedPrescan } = {}) {
  return {
    run: (changedPaths) => exec(changedPaths, cfg, log),
  };
}

export function formatPrescanLog(result) {
  const { scanned, truncated, lintableTotal, byTool, error } = result;
  return runPrescanRust('formatLog', {
    result: { findings: result.findings.length, scanned, truncated, lintableTotal, byTool, error },
  }) ?? formatPrescanLogJs(result);
}

function formatPrescanLogJs(result) {
  const trunc = result.truncated ? ` (truncated from ${result.lintableTotal})` : '';
  const byTool = result.byTool
    ? ` [eslint:${result.byTool.eslint}, ast-grep:${result.byTool.astgrep}]`
    : '';
  const err = result.error ? ` (warn: ${result.error.slice(0, 80)})` : '';
  return `${result.findings.length} issue(s) on ${result.scanned} file(s)${trunc}${byTool}${err}`;
}
