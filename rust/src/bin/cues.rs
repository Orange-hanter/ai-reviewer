//! Мост lib/cues.mjs и lib/brief.mjs → `ai_reviewer::cues`.
//!
//! Операции (`classes` — {путь: класс роутера}, `sensitive` — чувствительные пути):
//!   spans   {sections: [[файл, секция диффа]]}  → [спан]
//!   cues    {spans, classes, sensitive, addedPaths, priorPaths, prescan, blast, weights, factors}
//!                                               → [поля, добавляемые спану]
//!   rank    {spans, effortExponent}             → [[номер спана, плотность]]
//!   briefs  {spans, classes, sensitive, baseMargin, minMargin, maxMargin, budget, maxCues}
//!                                               → [наряд]
//!   roles   {hypotheses}                        → [роль]
//!   format  {brief}                             → строка

use std::collections::HashSet;

use anyhow::{bail, Context, Result};
use serde_json::{json, Map, Value};

use ai_reviewer::cues::*;
use ai_reviewer::json_bin::{array, serve, strings};

fn call(op: &str, c: &Map<String, Value>) -> Result<Value> {
    let none = Map::new();
    let object = |name: &str| c.get(name).and_then(Value::as_object).unwrap_or(&none);
    let set = |name: &str| -> Result<HashSet<String>> { Ok(strings(c, name)?.into_iter().collect()) };
    let finite = |name: &str| c.get(name).and_then(Value::as_f64);
    Ok(match op {
        "spans" => {
            let sections = array(c, "sections")?
                .iter()
                .map(|p| {
                    let at = |i: usize| p.get(i).and_then(Value::as_str).map(String::from);
                    at(0).zip(at(1)).context("'sections': ожидается пара строк")
                })
                .collect::<Result<Vec<_>>>()?;
            json!(collect_spans(&sections))
        }
        "cues" => {
            let facts = Facts {
                classes: object("classes"),
                sensitive: set("sensitive")?,
                added_paths: set("addedPaths")?,
                prior_paths: set("priorPaths")?,
                prescan: array(c, "prescan")?,
                blast: array(c, "blast")?,
                weights: object("weights"),
                factors: object("factors"),
            };
            json!(array(c, "spans")?.iter().map(|s| collect_cues(s, &facts)).collect::<Vec<_>>())
        }
        "rank" => json!(rank_spans(array(c, "spans")?, finite("effortExponent").unwrap_or(0.5))),
        "briefs" => {
            let base_margin = finite("baseMargin").unwrap_or(40.0);
            let options = BriefOptions {
                base_margin,
                min_margin: finite("minMargin").unwrap_or(8.0),
                max_margin: finite("maxMargin").unwrap_or(base_margin * 2.0),
                budget: finite("budget"),
                max_cues: finite("maxCues").unwrap_or(6.0) as usize,
                classes: object("classes"),
                sensitive: set("sensitive")?,
            };
            json!(build_briefs(array(c, "spans")?, &options))
        }
        "roles" => json!(roles_for_hypotheses(&strings(c, "hypotheses")?)),
        "format" => json!(format_brief(c.get("brief").unwrap_or(&Value::Null))),
        _ => bail!("неизвестная операция: {op}"),
    })
}

fn main() {
    serve(call);
}
