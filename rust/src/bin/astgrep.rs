//! Мост lib/astgrep.mjs → `ai_reviewer::astgrep`. `layout`, `pathMap`, `blockRules` — как в
//! мосте prescan; `rules` — {scopes: [[правило, [source, flags]]], allow: [[правило, [путь]]]}.
//!
//! Операции:
//!   findings  {rows, blockRules, pathMap, root, cwd, layout, rules} → {findings, promptSection}
//!             root — корень репозитория, cwd — каталог запуска ast-grep (пусто — неизвестен)
//!   severity  {ruleId, severity, blockRules}                  → строка
//!   applies   {findings: [{ruleId, file}], layout, rules}     → [номер находки, на которую правило действует]

use anyhow::{bail, Result};
use serde_json::{json, Map, Value};

use ai_reviewer::astgrep::*;
use ai_reviewer::json_bin::{array, path_map, serve, text};
use ai_reviewer::prescan::{block_rule_set, prompt_section, Layout};

fn call(op: &str, c: &Map<String, Value>) -> Result<Value> {
    let block_rules = block_rule_set(c.get("blockRules"), &DEFAULT_BLOCK_RULES);
    let layout = Layout::from_value(c.get("layout"))?;
    let rules = RuleScopes::from_value(c.get("rules"))?;
    Ok(match op {
        "findings" => {
            let dirs = Dirs { root: text(c, "root"), cwd: text(c, "cwd") };
            let findings = astgrep_findings(array(c, "rows")?, &block_rules, &path_map(c)?, &dirs, &layout, &rules);
            json!({ "promptSection": prompt_section(&findings), "findings": findings })
        }
        "severity" => json!(astgrep_severity(text(c, "ruleId"), text(c, "severity"), &block_rules)),
        "applies" => {
            let field = |f: &Value, key: &str| f.get(key).and_then(Value::as_str).unwrap_or("").to_string();
            let findings = array(c, "findings")?.iter().enumerate();
            let kept = findings.filter(|(_, f)| rules.applies(&field(f, "ruleId"), &field(f, "file"), &layout));
            json!(kept.map(|(i, _)| i).collect::<Vec<_>>())
        }
        _ => bail!("неизвестная операция '{op}'"),
    })
}

fn main() {
    serve(call);
}
