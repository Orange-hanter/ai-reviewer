//! Чистая часть ревью-MCP (lib/review-mcp.mjs, lib/review-mcp-tools.mjs, lib/review-mcp-handshake.mjs;
//! RFC 08–12): каталог тулзов, рукопожатие, ключ прогона, подгонка ответа под бюджет токенов.
//! Слот прогона, sidecar-файлы, git, пайплайн и stdio-транспорт — в JS.

use std::collections::HashSet;

use indexmap::IndexMap;
use serde_json::{json, Map, Value};

use crate::blast_findings::num_json;
use crate::findings::{
    filter_stale_prior_findings, finding_fingerprint, js_number_or_zero, js_to_number, js_to_string, js_truthy,
    LineText, PriorFileRec,
};
use crate::report::{js_json_stringify, js_slice_utf16, utf16_len};
use crate::structure_evidence::{canonical_json, sha256_str};

const PROTOCOL_VERSION: u64 = 1;
const EXTRA_PATHS_MAX: usize = 20;
const TOKEN_BUDGET_MIN: i64 = 256;
const TOKEN_BUDGET_MAX: i64 = 32000;
const DEFAULT_TOKEN_BUDGET: i64 = 4000;
const OFFSET_MAX: i64 = 10000;
const LIMIT_MAX: i64 = 100;

fn head_sha_prop() -> Value {
    json!({ "type": "string", "pattern": "^[0-9a-fA-F]{7,64}$" })
}
fn uncommitted_prop() -> Value {
    json!({ "type": "boolean" })
}
fn diff_path_prop() -> Value {
    json!({ "type": "string", "minLength": 1 })
}
fn token_budget_prop() -> Value {
    json!({ "type": "integer", "minimum": TOKEN_BUDGET_MIN, "maximum": TOKEN_BUDGET_MAX })
}
fn run_id_prop() -> Value {
    json!({ "type": "string", "pattern": "^[0-9a-f]{64}$" })
}

fn default_tools() -> Vec<Value> {
    vec![
        json!({
            "name": "review_run",
            "description": "Run a pinned dry-run review (no GitHub). Default wait=true blocks until MoA. wait=false returns a running stub with jobId; page via review_findings.",
            "inputSchema": {
                "type": "object",
                "additionalProperties": false,
                "required": ["diffPath", "headSha"],
                "properties": {
                    "diffPath": diff_path_prop(),
                    "headSha": head_sha_prop(),
                    "tokenBudget": token_budget_prop(),
                    "priorExportPath": { "type": "string", "minLength": 1 },
                    "uncommitted": uncommitted_prop(),
                    "wait": { "type": "boolean" },
                },
            },
        }),
        json!({
            "name": "review_findings",
            "description": "Page findings of a previous review_run by jobId or runFingerprint. Does not invoke the LLM. Running jobs return empty findings.",
            "inputSchema": {
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "jobId": run_id_prop(),
                    "runFingerprint": run_id_prop(),
                    "headSha": head_sha_prop(),
                    "file": { "type": "string", "maxLength": 1000 },
                    "severity": { "type": "string", "enum": ["critical", "major", "minor", "nit"] },
                    "offset": { "type": "integer", "minimum": 0, "maximum": 10000 },
                    "limit": { "type": "integer", "minimum": 1, "maximum": 100 },
                },
            },
        }),
        json!({
            "name": "review_route",
            "description": "Classify a pinned diff as skip/light/full without invoking the LLM.",
            "inputSchema": {
                "type": "object",
                "additionalProperties": false,
                "required": ["diffPath", "headSha"],
                "properties": {
                    "diffPath": diff_path_prop(),
                    "headSha": head_sha_prop(),
                    "uncommitted": uncommitted_prop(),
                },
            },
        }),
        json!({
            "name": "review_prescan",
            "description": "Run eslint + ast-grep prescan on a pinned diff. Does not invoke the LLM.",
            "inputSchema": {
                "type": "object",
                "additionalProperties": false,
                "required": ["diffPath", "headSha"],
                "properties": {
                    "diffPath": diff_path_prop(),
                    "headSha": head_sha_prop(),
                    "uncommitted": uncommitted_prop(),
                    "tokenBudget": token_budget_prop(),
                },
            },
        }),
        json!({
            "name": "fp_check",
            "description": "Check whether a finding title+body matches a known false-positive pattern for a file.",
            "inputSchema": {
                "type": "object",
                "additionalProperties": false,
                "required": ["title", "body", "file"],
                "properties": {
                    "title": { "type": "string" },
                    "body": { "type": "string" },
                    "file": { "type": "string" },
                    "extraPaths": { "type": "array", "items": { "type": "string" }, "maxItems": EXTRA_PATHS_MAX },
                },
            },
        }),
        json!({
            "name": "fingerprint_check",
            "description": "Check whether the code under a prior finding fingerprint is still present in a pinned diff.",
            "inputSchema": {
                "type": "object",
                "additionalProperties": false,
                "required": ["file", "line", "priorFp", "diffPath"],
                "properties": {
                    "file": { "type": "string", "minLength": 1 },
                    "line": { "type": "integer", "minimum": 1 },
                    "priorFp": { "type": "string", "minLength": 1, "maxLength": 64 },
                    "diffPath": diff_path_prop(),
                    "headSha": head_sha_prop(),
                    "uncommitted": uncommitted_prop(),
                },
            },
        }),
        json!({
            "name": "review_artifact",
            "description": "Read a bounded preview of a pinned review JSON artifact, or a sidecar by jobId/runFingerprint. Does not invoke the LLM.",
            "inputSchema": {
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "path": { "type": "string", "minLength": 1 },
                    "jobId": run_id_prop(),
                    "runFingerprint": run_id_prop(),
                    "headSha": head_sha_prop(),
                    "tokenBudget": token_budget_prop(),
                },
            },
        }),
    ]
}

fn extra_tools() -> Vec<Value> {
    vec![
        json!({
            "name": "blast_scope",
            "description": "List files outside the diff affected by changed symbols (Graphify). Does not invoke the LLM.",
            "inputSchema": {
                "type": "object",
                "additionalProperties": false,
                "required": ["diffPath", "headSha"],
                "properties": {
                    "diffPath": diff_path_prop(),
                    "headSha": head_sha_prop(),
                    "uncommitted": uncommitted_prop(),
                },
            },
        }),
        json!({
            "name": "actionability_explain",
            "description": "Explain actionability score and reasons for one finding. Does not mutate the finding or invoke the LLM.",
            "inputSchema": {
                "type": "object",
                "additionalProperties": false,
                "required": ["finding"],
                "properties": {
                    "finding": {
                        "type": "object",
                        "additionalProperties": false,
                        "required": ["file", "line", "severity", "title", "body"],
                        "properties": {
                            "file": { "type": "string" },
                            "line": { "type": "integer" },
                            "severity": { "type": "string" },
                            "title": { "type": "string" },
                            "body": { "type": "string" },
                            "verifierStatus": { "type": "string" },
                            "prescan": {},
                            "advisorClaims": { "type": "array" },
                            "refutationStatus": { "type": "string" },
                        },
                    },
                },
            },
        }),
        json!({
            "name": "review_metrics",
            "description": "Aggregate a confined observability JSONL file. Does not invoke the LLM.",
            "inputSchema": {
                "type": "object",
                "additionalProperties": false,
                "required": ["path"],
                "properties": {
                    "path": { "type": "string", "minLength": 1 },
                },
            },
        }),
    ]
}

/// Ответ на рукопожатие. None — метод не наш, запрос идёт в домен; `Some(Null)` — ответа не ждут.
pub fn handshake(request: &Value, extra: bool) -> Option<Value> {
    let result = match request.get("method").and_then(Value::as_str)? {
        "initialize" => {
            let version = request.pointer("/params/protocolVersion").filter(|v| js_truthy(v)).cloned();
            json!({
                "protocolVersion": version.unwrap_or_else(|| json!("2025-06-18")),
                "capabilities": { "tools": {}, "logging": {} },
                "serverInfo": { "name": "ai-reviewer", "version": "1.0.0" },
            })
        }
        "notifications/initialized" => return Some(Value::Null),
        "ping" | "logging/setLevel" => json!({}),
        "tools/list" => {
            let mut tools = default_tools();
            if extra {
                tools.extend(extra_tools());
            }
            json!({ "tools": tools })
        }
        "resources/list" => json!({ "resources": [] }),
        "prompts/list" => json!({ "prompts": [] }),
        _ => return None,
    };
    Some(json!({ "jsonrpc": "2.0", "id": request.get("id").cloned().unwrap_or(Value::Null), "result": result }))
}

fn truthy<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    v.get(key).filter(|x| js_truthy(x))
}

/// `String(v.key || '')`.
fn text_of(v: &Value, key: &str) -> String {
    truthy(v, key).map(js_to_string).unwrap_or_default()
}

fn array_of<'a>(v: &'a Value, key: &str) -> &'a [Value] {
    v.get(key).and_then(Value::as_array).map_or(&[], Vec::as_slice)
}

/// Целый аргумент в границах схемы; не целое — `fallback`.
fn bounded_int(v: Option<&Value>, min: i64, max: i64, fallback: i64) -> i64 {
    match v.and_then(js_to_number) {
        Some(n) if n.is_finite() && n.fract() == 0.0 => n.clamp(min as f64, max as f64) as i64,
        _ => fallback,
    }
}

pub fn token_budget(v: Option<&Value>) -> usize {
    bounded_int(v, TOKEN_BUDGET_MIN, TOKEN_BUDGET_MAX, DEFAULT_TOKEN_BUDGET) as usize
}

/// Один ли это коммит: короткий sha — префикс длинного, не короче 7 знаков.
pub fn head_sha_prefix_match(a: &str, b: &str) -> bool {
    let (a, b) = (a.to_lowercase(), b.to_lowercase());
    let (short, long) = if a.len() <= b.len() { (a, b) } else { (b, a) };
    short.len() >= 7 && long.starts_with(&short)
}

/// Ключ прогона: тот же пин и тот же текст диффа — тот же прогон.
pub fn review_job_id(head_sha: &Value, uncommitted: bool, diff_path: &Value, diff_hash: &str) -> String {
    sha256_str(&canonical_json(&json!({
        "diffHash": diff_hash,
        "diffPath": diff_path,
        "headSha": head_sha,
        "uncommitted": uncommitted,
    })))
}

/// Находка без тела и правки: их агент читает в артефакте.
fn slim_finding(f: &Value) -> Value {
    let mut out = Map::new();
    let empty = json!("");
    out.insert("file".into(), truthy(f, "file").unwrap_or(&empty).clone());
    out.insert("line".into(), num_json(js_number_or_zero(f.get("line"))));
    out.insert("severity".into(), truthy(f, "severity").unwrap_or(&empty).clone());
    out.insert("title".into(), json!(js_slice_utf16(&text_of(f, "title"), 200)));
    let kept = [
        ("fp", truthy(f, "fp")),
        ("verifierStatus", truthy(f, "verifierStatus")),
        ("actionabilityScore", f.get("actionabilityScore").filter(|v| v.is_number())),
        ("prescan", truthy(f, "prescan")),
        ("consensusBlock", truthy(f, "consensusBlock")),
    ];
    out.extend(kept.into_iter().filter_map(|(key, v)| Some((key.to_string(), v?.clone()))));
    Value::Object(out)
}

fn severity_rank(f: &Value) -> u8 {
    match f.get("severity").and_then(Value::as_str) {
        Some("critical") => 0,
        Some("major") => 1,
        Some("minor") => 2,
        Some("nit") => 3,
        _ => 9,
    }
}

/// Краткие находки: по severity, затем по скору доказуемости, затем по отпечатку.
fn slim_sorted(findings: &[Value]) -> Vec<Value> {
    let mut out: Vec<Value> = findings.iter().map(slim_finding).collect();
    let score = |f: &Value| js_number_or_zero(f.get("actionabilityScore"));
    out.sort_by(|a, b| {
        severity_rank(a)
            .cmp(&severity_rank(b))
            .then_with(|| score(b).total_cmp(&score(a)))
            .then_with(|| text_of(a, "fp").cmp(&text_of(b, "fp")))
    });
    out
}

/// Длина `JSON.stringify(v)`.
fn json_len(v: &Value) -> usize {
    let mut text = String::new();
    js_json_stringify(v, &mut text);
    utf16_len(&text)
}

/// Оценка токенов: четыре знака JSON на токен.
fn tokens(len: usize) -> usize {
    len.div_ceil(4)
}

/// Кладёт в `base[key]` столько находок с начала, сколько вмещает бюджет; не вошли все —
/// `truncated`. Запас считается для ответа, уже помеченного обрезанным.
fn fill(base: &mut Value, key: &str, items: &[Value], budget: usize) {
    let mut trial = base.clone();
    trial[key] = json!([]);
    trial["truncated"] = json!(true);
    let mut len = json_len(&trial);
    let mut out = Vec::new();
    for item in items {
        len += json_len(item) + usize::from(!out.is_empty());
        if tokens(len) > budget {
            base["truncated"] = json!(true);
            break;
        }
        out.push(item.clone());
    }
    base[key] = Value::Array(out);
}

/// Что известно о прогоне помимо артефакта.
pub struct Run<'a> {
    pub degraded: bool,
    pub reason: Option<&'a Value>,
    /// Вердикт прогона; берётся, если его нет в артефакте.
    pub would_block: Option<&'a Value>,
    pub artifact_path: &'a str,
    pub head_sha: &'a Value,
    pub job_id: &'a str,
}

/// Превью прогона в пределах бюджета: сначала блокеры, потом остальные находки.
pub fn fit_preview(artifact: &Value, run: &Run, kind: &str, budget: usize) -> Value {
    let blockers = slim_sorted(array_of(artifact, "blockers"));
    let findings = slim_sorted(array_of(artifact, "findings"));
    let reason = run.reason.filter(|v| js_truthy(v));
    let would_block = artifact.get("wouldBlock").filter(|v| !v.is_null()).or(run.would_block);
    // Без артефакта отпечаток держится на пине и причине сбоя.
    let fingerprint = if js_truthy(artifact) {
        canonical_json(artifact)
    } else {
        canonical_json(&json!({ "headSha": run.head_sha, "reason": reason.unwrap_or(&json!("degraded")) }))
    };

    let mut fields = Map::new();
    let mut put = |key: &str, v: Value| {
        fields.insert(key.into(), v);
    };
    put("kind", json!(kind));
    put("protocolVersion", json!(PROTOCOL_VERSION));
    put("status", json!(if run.degraded { "degraded" } else { "completed" }));
    if let Some(reason) = reason {
        put("reason", reason.clone());
    }
    put("headSha", run.head_sha.clone());
    put("jobId", json!(run.job_id));
    put("runFingerprint", json!(sha256_str(&fingerprint)));
    put("artifactPath", json!(run.artifact_path));
    put("previewWouldBlock", json!(would_block.is_some_and(js_truthy)));
    put("strong", json!(artifact.pointer("/swarm/strong").is_some_and(js_truthy)));
    if let Some(route) = artifact.pointer("/router/route").filter(|v| js_truthy(v)) {
        put("route", route.clone());
    }
    put("counts", truthy(artifact, "counts").cloned().unwrap_or_else(|| json!({})));
    put("blockers", json!([]));
    put("findingsPreview", json!([]));
    put("truncated", json!(false));
    let mut base = Value::Object(fields);

    fill(&mut base, "blockers", &blockers, budget);
    let key = |f: &Value| format!("{}|{}|{}", text_of(f, "file"), f["line"], text_of(f, "fp"));
    let shown: HashSet<String> = array_of(&base, "blockers").iter().map(key).collect();
    let rest: Vec<Value> = findings.into_iter().filter(|f| !shown.contains(&key(f))).collect();
    fill(&mut base, "findingsPreview", &rest, budget);

    // Бюджет меньше самой шапки: находок не остаётся.
    if tokens(json_len(&base)) > budget {
        base["findingsPreview"] = json!([]);
        base["truncated"] = json!(true);
        while tokens(json_len(&base)) > budget {
            if base["blockers"].as_array_mut().and_then(Vec::pop).is_none() {
                break;
            }
        }
    }
    base
}

/// Находки prescan в пределах бюджета: `base` — готовый ответ с пустым `findings`.
pub fn fit_prescan(base: &Value, findings: &[Value], budget: usize) -> Value {
    let mut out = base.clone();
    fill(&mut out, "findings", &slim_sorted(findings), budget);
    out
}

/// Страница находок прогона. `run` — его статус, ключи и пин; у бегущего прогона находок нет.
pub fn findings_page(run: &Value, findings: &[Value], args: &Value) -> Value {
    let offset = bounded_int(args.get("offset"), 0, OFFSET_MAX, 0) as usize;
    let limit = bounded_int(args.get("limit"), 1, LIMIT_MAX, 20) as usize;
    let running = run.get("status").and_then(Value::as_str) == Some("running");
    let mut found = if running { Vec::new() } else { slim_sorted(findings) };
    for key in ["file", "severity"] {
        if let Some(want) = truthy(args, key) {
            found.retain(|f| f.get(key) == Some(want));
        }
    }
    let fingerprint = if running { String::new() } else { text_of(run, "runFingerprint") };
    json!({
        "kind": "review_findings",
        "protocolVersion": PROTOCOL_VERSION,
        "status": run.get("status"),
        "jobId": text_of(run, "jobId"),
        "runFingerprint": fingerprint,
        "headSha": run.get("headSha"),
        "offset": offset,
        "limit": limit,
        "total": found.len(),
        "findings": found.into_iter().skip(offset).take(limit).collect::<Vec<_>>(),
    })
}

/// На месте ли код под прежней находкой. `text` — строки файла в диффе; None — файла в нём нет.
pub fn fingerprint_check(text: Option<LineText>, line: u64, prior_fp: &str) -> Value {
    let answer = |status: &str, fp: &str, line: Option<u64>| {
        json!({
            "kind": "fingerprint_check", "protocolVersion": PROTOCOL_VERSION,
            "status": status, "currentFp": fp, "line": line,
        })
    };
    let Some(text) = text else { return answer("stale", "", None) };
    let current = finding_fingerprint(Some(&text), &json!(line));
    let prior = [json!({ "file": "f", "line": line, "fp": prior_fp })];
    let files = IndexMap::from([("f".to_string(), PriorFileRec { valid_lines: Vec::new(), text: Some(text) })]);
    match filter_stale_prior_findings(&prior, &files).kept.first() {
        Some((_, at)) => answer("still_present", prior_fp, Some(*at as u64)),
        None if current.is_empty() => answer("unknown_line", "", Some(line)),
        None => answer("stale", &current, None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run<'a>(head_sha: &'a Value) -> Run<'a> {
        Run { degraded: false, reason: None, would_block: None, artifact_path: "", head_sha, job_id: "" }
    }

    #[test]
    fn preview_fits_budget_and_keeps_blockers_first() {
        let many = |severity: &str, n: usize| -> Vec<Value> {
            (0..n).map(|i| json!({ "file": "a.ts", "line": i + 1, "severity": severity, "title": "т".repeat(300) })).collect()
        };
        let artifact = json!({ "blockers": many("major", 3), "findings": many("minor", 200) });
        let sha = json!("abcdef1");
        let p = fit_preview(&artifact, &run(&sha), "review_preview", 1000);
        assert_eq!(p["blockers"].as_array().unwrap().len(), 3);
        assert!(!p["findingsPreview"].as_array().unwrap().is_empty());
        assert_eq!(p["truncated"], true);
        assert!(tokens(json_len(&p)) <= 1000);
    }

    #[test]
    fn preview_survives_budget_below_the_header() {
        let artifact = json!({ "counts": { "текст": "x".repeat(4000) }, "blockers": [{ "file": "a" }] });
        let sha = json!("abcdef1");
        let p = fit_preview(&artifact, &run(&sha), "review_preview", 256);
        assert_eq!((&p["blockers"], &p["truncated"]), (&json!([]), &json!(true)));
    }

    #[test]
    fn fingerprint_check_follows_moved_code() {
        let text = LineText::from([(3, "let a = 1;".to_string()), (9, "  let  b = 2;".to_string())]);
        let fp = finding_fingerprint(Some(&text), &json!(9));
        let at = |line| fingerprint_check(Some(text.clone()), line, &fp);
        assert_eq!((&at(3)["status"], &at(3)["line"]), (&json!("still_present"), &json!(9)));
        assert_eq!(fingerprint_check(Some(text.clone()), 5, "0123")["status"], "unknown_line");
        assert_eq!(fingerprint_check(Some(text.clone()), 3, "0123")["status"], "stale");
        assert_eq!(fingerprint_check(None, 3, &fp)["status"], "stale");
    }
}
