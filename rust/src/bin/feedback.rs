//! Мост lib/feedback.mjs и lib/feedback-schema.mjs → `ai_reviewer::feedback`, `ai_reviewer::feedback_schema`.
//!
//! Операции:
//!   normalize       {entries}                 → [запись v1 или null]
//!   migrate         {text}                    → {entries, stats, text}
//!   read            {text}                    → {rows, log}
//!   jsonl           {entries}                 → {count, text} (count — сколько записей валидны)
//!   commentFindings {comment, inlineMarker}   → [находка]
//!   stickyFindings  {footer}                  → [находка]
//!   collect         {ts, repo, pr, labels, fpLabel, stickyFindings, comments, trustedAuthors,
//!                    inlineMarker}            → [запись]; реакции — в поле `reactions` комментария
//!   fresh           {existing, incoming}      → [номер в incoming]
//!   keys            {entries, findings}       → {entries: [ключ], findings: [ключ]}
//!   candidates      {entries}                 → [кандидат или null]
//!   markdown        {entries, candidatesDir}  → [блок]
//!   report          {result}                  → строка

use anyhow::{bail, Result};
use serde_json::{json, Map, Value};

use ai_reviewer::feedback::*;
use ai_reviewer::feedback_schema::*;
use ai_reviewer::json_bin::{array, serve, strings, text};

fn call(op: &str, c: &Map<String, Value>) -> Result<Value> {
    let get = |name: &str| c.get(name).unwrap_or(&Value::Null);
    let entries = || array(c, "entries");
    let normalized = || -> Result<Vec<Option<Value>>> { Ok(entries()?.iter().map(normalize_feedback_entry).collect()) };
    Ok(match op {
        "normalize" => json!(normalized()?),
        "migrate" => json!(migrate_feedback_text(text(c, "text"))),
        "read" => {
            let (rows, log) = read_feedback_text(text(c, "text"));
            json!({ "rows": rows, "log": log })
        }
        "jsonl" => {
            let valid: Vec<Value> = normalized()?.into_iter().flatten().collect();
            json!({ "count": valid.len(), "text": to_jsonl(&valid) })
        }
        "commentFindings" => json!(parse_review_comment_findings(get("comment"), text(c, "inlineMarker"))),
        "stickyFindings" => json!(parse_sticky_findings(text(c, "footer"))),
        "collect" => {
            let harvest = Harvest {
                ts: text(c, "ts"),
                repo: get("repo"),
                pr: get("pr"),
                labels: array(c, "labels")?,
                fp_label: text(c, "fpLabel"),
                sticky_findings: array(c, "stickyFindings")?,
                comments: array(c, "comments")?,
                trusted_authors: &strings(c, "trustedAuthors")?,
                inline_marker: text(c, "inlineMarker"),
            };
            json!(harvest.entries())
        }
        "fresh" => json!(new_entries(array(c, "existing")?, array(c, "incoming")?)),
        "keys" => json!({
            "entries": entries()?.iter().map(feedback_dedupe_key).collect::<Vec<_>>(),
            "findings": array(c, "findings")?.iter().map(finding_key).collect::<Vec<_>>(),
        }),
        "candidates" => json!(entries()?.iter().map(build_fixture_candidate).collect::<Vec<_>>()),
        "markdown" => {
            let dir = text(c, "candidatesDir");
            json!(entries()?.iter().map(|e| format_feedback_markdown(e, dir)).collect::<Vec<_>>())
        }
        "report" => json!(format_harvest_report(get("result"))),
        _ => bail!("неизвестная операция '{op}'"),
    })
}

fn main() {
    serve(call);
}
