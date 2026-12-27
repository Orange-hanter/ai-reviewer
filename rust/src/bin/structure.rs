//! Мост lib/structure.mjs → `ai_reviewer::structure`.
//!
//! Операции:
//!   graphStatus  {report, headSha}                      → fresh | stale | unknown
//!   boundaries   {boundaries, entities, dependencies}   → {entities, dependencies}
//!   testSources  {testCases, entities, contracts}       → {paths, contracts}

use anyhow::{bail, Result};
use serde_json::{json, Map, Value};

use ai_reviewer::json_bin::{array, serve, text};
use ai_reviewer::structure::*;

fn call(op: &str, c: &Map<String, Value>) -> Result<Value> {
    Ok(match op {
        "graphStatus" => json!(graph_status(text(c, "report"), text(c, "headSha"))),
        "boundaries" => {
            let (entities, dependencies) = (array(c, "entities")?.to_vec(), array(c, "dependencies")?.to_vec());
            apply_boundaries(array(c, "boundaries")?, entities, dependencies)
        }
        "testSources" => test_sources(array(c, "testCases")?, array(c, "entities")?, array(c, "contracts")?),
        _ => bail!("неизвестная операция: {op}"),
    })
}

fn main() {
    serve(call);
}
