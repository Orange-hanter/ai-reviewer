//! Мост lib/benchmark.mjs → `ai_reviewer::benchmark`.
//!
//! Операции:
//!   location    {findings, target, tolerance}  → попадание
//!   score       {meta, wouldBlock, findings}   → оценка кейса
//!   unmeasured  {detailed}                     → {reason}: причина или null
//!   aggregate   {results}                      → сводка
//!   record      {record}                       → оценка записи прогона

use anyhow::{bail, Result};
use serde_json::{json, Map, Value};

use ai_reviewer::benchmark::*;
use ai_reviewer::json_bin::{array, serve};

fn call(op: &str, c: &Map<String, Value>) -> Result<Value> {
    let get = |name: &str| c.get(name).unwrap_or(&Value::Null);
    Ok(match op {
        "location" => {
            json!(location_matches(array(c, "findings")?, get("target"), get("tolerance").as_f64()))
        }
        "score" => score_gold_case(get("meta"), get("wouldBlock"), array(c, "findings")?),
        "unmeasured" => json!({ "reason": unmeasured_reason(get("detailed")) }),
        "aggregate" => aggregate_benchmark(array(c, "results")?),
        "record" => score_from_record(get("record")),
        _ => bail!("неизвестная операция: {op}"),
    })
}

fn main() {
    serve(call);
}
