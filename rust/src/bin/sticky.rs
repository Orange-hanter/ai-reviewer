//! Мост lib/github.mjs и lib/constants.mjs → `ai_reviewer::sticky`.
//!
//! Операции:
//!   footer   {body, dataKey}                              → {raw: строка или null}
//!   prior    {body, dataKey, priorKey}                    → {data: {findings, runs, sha, runIndex?} или null}
//!   carry    {body, prior, dataKey, priorKey}             → {body: строка или null, dropped}
//!   own      {comments, marker, trustedAuthors}           → {index: число или null, foreign: [логин]}
//!   stale    {comments, marker, trustedAuthors, exceptReviewId} → {remove: [id], kept, foreign}
//!   threads  {nodes}                                      → [нить]
//!
//! null в `raw`, `data` и `body` — законный ответ, поэтому он в обёртке.

use anyhow::{bail, Result};
use serde_json::{json, Map, Value};

use ai_reviewer::json_bin::{array, serve, strings, text};
use ai_reviewer::sticky::*;

fn call(op: &str, c: &Map<String, Value>) -> Result<Value> {
    let (body, data_key, prior_key) = (text(c, "body"), text(c, "dataKey"), text(c, "priorKey"));
    Ok(match op {
        "footer" => json!({ "raw": footer_raw(body, &[data_key]) }),
        "prior" => json!({ "data": prior_data(body, &[data_key, prior_key]) }),
        "carry" => {
            let (carried, dropped) = carry_prior(body, text(c, "prior"), data_key, prior_key);
            json!({ "body": carried, "dropped": dropped })
        }
        "own" => {
            let (index, foreign) = own_sticky(array(c, "comments")?, text(c, "marker"), &strings(c, "trustedAuthors")?);
            json!({ "index": index, "foreign": foreign })
        }
        "stale" => {
            let except = c.get("exceptReviewId").unwrap_or(&Value::Null);
            stale_inline(array(c, "comments")?, text(c, "marker"), &strings(c, "trustedAuthors")?, except)
        }
        "threads" => json!(open_threads(array(c, "nodes")?)),
        _ => bail!("неизвестная операция: {op}"),
    })
}

fn main() {
    serve(call);
}
