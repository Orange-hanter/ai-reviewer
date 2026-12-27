//! Мост lib/history.mjs → `ai_reviewer::history`.
//!
//! Операции:
//!   findingAges {findings, prior, sha, priorSha} → {ages: [{seenCount, firstSeenSha}]} по порядку находок

use anyhow::bail;
use serde_json::{json, Value};

use ai_reviewer::history::finding_ages;
use ai_reviewer::json_bin::{array, serve, text};

fn main() {
    serve(|op, obj| {
        Ok(match op {
            "findingAges" => {
                let ages: Vec<Value> =
                    finding_ages(array(obj, "findings")?, array(obj, "prior")?, text(obj, "sha"), text(obj, "priorSha"))
                        .into_iter()
                        .map(|a| json!({ "seenCount": a.seen, "firstSeenSha": a.first_seen_sha }))
                        .collect();
                json!({ "ages": ages })
            }
            _ => bail!("неизвестная операция: '{op}'"),
        })
    });
}
