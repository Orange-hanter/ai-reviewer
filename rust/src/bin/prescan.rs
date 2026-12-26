//! Мост lib/prescan.mjs, lib/prescan-shared.mjs и lib/prescan-runner.mjs → `ai_reviewer::prescan`.
//!
//! `layout` — {appDir, appPrefix, lintable}, регексы как [source, flags] или null; `pathMap` — пары
//! [путь приложения, ключ diff]; `blockRules` — список или null (правила по умолчанию).
//!
//! Операции:
//!   plan            {tool, paths, max, appDir, layout} → {args, pathMap, total, truncated, log}
//!   eslintFindings  {files, blockRules, pathMap, cwd, layout}     → {findings, promptSection}
//!   toolFailure     {label, code, stdout, stderr}                 → {log, error}
//!   uncovered       {llm, prescan, appDir}                        → [номер в llm]
//!   combine         {eslint, astgrep}                             → сводка без находок
//!   formatLog       {result}                                      → строка
//! и по одной на функцию: normalizeAppPath, isLintablePath, selectLintableEntries, resolveDiffKey,
//! toolPathToAppPath, promptSection, eslintSeverity, locationKey.

use anyhow::{bail, Result};
use serde_json::{json, Map, Value};

use ai_reviewer::json_bin::{array, number, path_map, serve, strings, text};
use ai_reviewer::prescan::*;

fn call(op: &str, c: &Map<String, Value>) -> Result<Value> {
    let layout = || Layout::from_value(c.get("layout"));
    let get = |name: &str| c.get(name).unwrap_or(&Value::Null);
    let block_rules = || block_rule_set(c.get("blockRules"), &DEFAULT_BLOCK_RULES);
    Ok(match op {
        "plan" => plan(text(c, "tool"), &strings(c, "paths")?, number(c, "max"), text(c, "appDir"), &layout()?),
        "eslintFindings" => {
            let findings = eslint_findings(array(c, "files")?, &block_rules(), &path_map(c)?, text(c, "cwd"), &layout()?);
            json!({ "promptSection": prompt_section(&findings), "findings": findings })
        }
        "toolFailure" => {
            let (log, error) = tool_failure(text(c, "label"), number(c, "code"), text(c, "stdout"), text(c, "stderr"));
            json!({ "log": log, "error": error })
        }
        "uncovered" => json!(uncovered_by_prescan(array(c, "llm")?, array(c, "prescan")?, text(c, "appDir"))),
        "combine" => combine(get("eslint"), get("astgrep")),
        "formatLog" => json!(format_log(get("result"))),
        "normalizeAppPath" => json!(normalize_app_path(text(c, "path"), &layout()?)),
        "isLintablePath" => json!(is_lintable_path(text(c, "path"), &layout()?)),
        "selectLintableEntries" => {
            let sel = select_lintable_entries(&strings(c, "paths")?, number(c, "max"), &layout()?);
            let entries = sel.entries.iter().map(|e| json!({ "appPath": e.app_path, "diffKey": e.diff_key }));
            json!({ "entries": entries.collect::<Vec<_>>(), "total": sel.total, "truncated": sel.truncated })
        }
        "resolveDiffKey" => json!(resolve_diff_key(text(c, "path"), &path_map(c)?, &layout()?)),
        "toolPathToAppPath" => json!(tool_path_to_app_path(text(c, "path"), text(c, "cwd"), &layout()?)),
        "promptSection" => json!(prompt_section(array(c, "findings")?)),
        "eslintSeverity" => json!(eslint_severity(text(c, "ruleId"), c.get("severity"), &block_rules())),
        "locationKey" => json!(finding_location_key(get("finding"))),
        _ => bail!("неизвестная операция '{op}'"),
    })
}

fn main() {
    serve(call);
}
