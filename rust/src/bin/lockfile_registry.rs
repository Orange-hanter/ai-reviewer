//! Мост lib/lockfile-registry.mjs → `ai_reviewer::lockfile_registry`.
//!
//! Операции:
//!   scan        {diff, registries} или {sections: [[файл, секция]], registries} → [находка]
//!   registries  {raw}                       → [хост]
//!   tokenize    {line}                      → {values: [{raw, value, escaped}], unpaired}
//!   classify    {value, allowed, lockDir}   → {verdict: {kind, detail} или null}

use anyhow::{bail, Context, Result};
use serde_json::{json, Map, Value};

use ai_reviewer::json_bin::{array, serve, strings, text};
use ai_reviewer::lockfile_registry::*;

fn call(op: &str, c: &Map<String, Value>) -> Result<Value> {
    Ok(match op {
        "scan" => {
            let registries = strings(c, "registries")?;
            if c.get("sections").is_none_or(Value::is_null) {
                return Ok(json!(scan_diff(text(c, "diff"), &registries)));
            }
            let sections = array(c, "sections")?
                .iter()
                .map(|p| {
                    let at = |i: usize| p.get(i).and_then(Value::as_str).map(String::from);
                    at(0).zip(at(1)).context("'sections': ожидается пара строк")
                })
                .collect::<Result<Vec<_>>>()?;
            json!(scan(&sections, &registries))
        }
        "registries" => json!(parse_registries(text(c, "raw"))),
        "tokenize" => {
            let (tokens, unpaired) = tokenize(text(c, "line"));
            let values: Vec<Value> = tokens
                .into_iter()
                .map(|t| json!({ "raw": t.raw, "value": t.value, "escaped": t.raw.contains('\\') }))
                .collect();
            json!({ "values": values, "unpaired": unpaired })
        }
        "classify" => {
            let allowed = strings(c, "allowed")?.into_iter().collect();
            let verdict = classify(text(c, "value"), &allowed, text(c, "lockDir"));
            json!({ "verdict": verdict.map(|(kind, detail)| json!({ "kind": kind.name(), "detail": detail })) })
        }
        _ => bail!("неизвестная операция: {op}"),
    })
}

fn main() {
    serve(call);
}
