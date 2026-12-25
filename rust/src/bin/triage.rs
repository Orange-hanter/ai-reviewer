//! Мост lib/triage.mjs → `ai_reviewer::triage`.
//!
//! Операции:
//!   keys    {allFindings, blockers, blockOn?}  → {currentKeys, blockerKeys, advisoryOnly, blockOn}
//!   decide  {threads, ctx}                     → [{action, reason, reply?}] в порядке нитей
//!
//! `ctx` — контекст buildTriageContext с множествами-массивами, плюс `inlineMarker` и `patterns`.

use std::collections::HashSet;

use anyhow::{bail, Context, Result};
use serde_json::{Map, Value};

use ai_reviewer::fp_patterns::FpPattern;
use ai_reviewer::json_bin::{array, serve, strings, text};
use ai_reviewer::triage::{build_triage_keys, decide_auto_triage, TriageContext};

fn context(c: &Map<String, Value>) -> Result<TriageContext<'_>> {
    let set = |name: &str| -> Result<HashSet<String>> { Ok(strings(c, name)?.into_iter().collect()) };
    Ok(TriageContext {
        inline_marker: text(c, "inlineMarker"),
        trusted_authors: strings(c, "trustedAuthors")?,
        current_keys: set("currentKeys")?,
        blocker_keys: set("blockerKeys")?,
        advisory_only: set("advisoryOnly")?,
        block_on: strings(c, "blockOn")?,
        changed_paths: strings(c, "changedPaths")?,
        head_sha: text(c, "headSha"),
        patterns: array(c, "patterns")?
            .iter()
            .map(|p| FpPattern::from_value(p).with_context(|| format!("FP-паттерн не компилируется: {}", p["id"])))
            .collect::<Result<_>>()?,
    })
}

fn main() {
    serve(|op, obj| {
        Ok(match op {
            "keys" => {
                let block_on = obj.get("blockOn").and_then(Value::as_array).map(Vec::as_slice);
                Value::Object(build_triage_keys(array(obj, "allFindings")?, array(obj, "blockers")?, block_on))
            }
            "decide" => {
                let ctx = context(obj.get("ctx").and_then(Value::as_object).context("нужен ctx")?)?;
                array(obj, "threads")?.iter().map(|t| decide_auto_triage(t, &ctx)).collect()
            }
            _ => bail!("неизвестная операция: '{op}'"),
        })
    });
}
