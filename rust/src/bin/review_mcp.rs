//! Мост lib/review-mcp.mjs и lib/review-mcp-handshake.mjs → `ai_reviewer::review_mcp`.
//!
//! Операции (`tokenBudget`, `offset`, `limit` — сырые аргументы вызова, границы проверяются здесь):
//!   handshake    {request, extra}                         → {handled, response}
//!   shaMatch     {a, b}                                   → bool
//!   jobId        {headSha, uncommitted, diffPath, diffHash} → строка
//!   preview      {artifact, degraded, reason, wouldBlock, artifactPath, headSha, jobId, kind,
//!                 tokenBudget}                            → превью
//!   prescan      {base, findings, tokenBudget}            → ответ review_prescan
//!   page         {run, findings, args}                    → ответ review_findings
//!   fingerprint  {text, line, priorFp}                    → ответ fingerprint_check; `text` —
//!                {номер строки: строка} или null, если файла в диффе нет

use anyhow::{bail, Context, Result};
use serde_json::{json, Map, Value};

use ai_reviewer::findings::LineText;
use ai_reviewer::json_bin::{array, serve, text};
use ai_reviewer::review_mcp::*;

fn line_text(v: &Value) -> Result<Option<LineText>> {
    let Some(lines) = v.as_object() else { return Ok(None) };
    let parse = |(n, s): (&String, &Value)| {
        let line = n.parse().ok().zip(s.as_str().map(String::from));
        line.context("'text': ожидается {номер строки: строка}")
    };
    lines.iter().map(parse).collect::<Result<LineText>>().map(Some)
}

fn call(op: &str, c: &Map<String, Value>) -> Result<Value> {
    let get = |name: &str| c.get(name).unwrap_or(&Value::Null);
    let flag = |name: &str| get(name).as_bool().unwrap_or(false);
    let budget = token_budget(c.get("tokenBudget"));
    Ok(match op {
        "handshake" => {
            let response = handshake(get("request"), flag("extra"));
            json!({ "handled": response.is_some(), "response": response })
        }
        "shaMatch" => json!(head_sha_prefix_match(text(c, "a"), text(c, "b"))),
        "jobId" => {
            json!(review_job_id(get("headSha"), flag("uncommitted"), get("diffPath"), text(c, "diffHash")))
        }
        "preview" => {
            let run = Run {
                degraded: flag("degraded"),
                reason: c.get("reason"),
                would_block: c.get("wouldBlock"),
                artifact_path: text(c, "artifactPath"),
                head_sha: get("headSha"),
                job_id: text(c, "jobId"),
            };
            fit_preview(get("artifact"), &run, text(c, "kind"), budget)
        }
        "prescan" => {
            if !get("base").is_object() {
                bail!("аргумент 'base' должен быть объектом");
            }
            fit_prescan(get("base"), array(c, "findings")?, budget)
        }
        "page" => findings_page(get("run"), array(c, "findings")?, get("args")),
        "fingerprint" => {
            let line = get("line").as_u64().context("аргумент 'line' должен быть целым ≥ 0")?;
            fingerprint_check(line_text(get("text"))?, line, text(c, "priorFp"))
        }
        _ => bail!("неизвестная операция: {op}"),
    })
}

fn main() {
    serve(call);
}
