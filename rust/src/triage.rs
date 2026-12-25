//! Порт решений `lib/triage.mjs` (R11): какие нити AI-ревью закрыть автоматически. Чтение нитей,
//! ответы и закрытие — эффекты GitHub, их делает JS (`runAutoTriage`).

use std::collections::HashSet;

use indexmap::IndexSet;
use serde_json::{json, Map, Value};

use crate::findings::{js_number_or_zero, js_to_string, js_trim, js_truthy};
use crate::fp_patterns::{match_fp_patterns, FpPattern};
use crate::js_regex::JsRegex;

/// `<file>|<группа по три строки>`; без строки — `out`.
pub fn finding_location_key(file: Option<&Value>, line: Option<&Value>) -> String {
    let file = file.map_or_else(|| "undefined".to_string(), js_to_string);
    let line = js_number_or_zero(line);
    if line > 0.0 {
        format!("{file}|{}", ((line - 1.0) / 3.0).floor() as i64)
    } else {
        format!("{file}|out")
    }
}

/// Заголовок находки из тела inline-комментария движка.
pub fn parse_inline_review_title(body: &str) -> String {
    JsRegex::new(r"^\s*[^\n]*\*\*(?:critical|major|minor|nit)(?:\s*\(.+\))?:\s*(.*)\*\*", "im")
        .capture(body, 1)
        .map(|t| js_trim(t).to_string())
        .unwrap_or_default()
}

/// Доверенный автор комментария бота: логин из allowlist без учёта регистра и, если GitHub прислал
/// `user.type`, обязательно `Bot`. Пустой allowlist — доверять всем.
pub fn is_trusted_review_author(login: Option<&Value>, trusted: &[String], user: Option<&Value>) -> bool {
    if trusted.is_empty() {
        return true;
    }
    let Some(login) = login.and_then(Value::as_str).filter(|l| !l.is_empty()) else { return false };
    let login = login.to_lowercase();
    let kind = user.and_then(|u| u.get("type")).filter(|t| js_truthy(t));
    trusted.iter().any(|a| a.to_lowercase() == login) && kind.is_none_or(|t| t.as_str() == Some("Bot"))
}

/// Контекст решений (`buildTriageContext` в форме JSON).
pub struct TriageContext<'a> {
    pub inline_marker: &'a str,
    pub trusted_authors: Vec<String>,
    pub current_keys: HashSet<String>,
    pub blocker_keys: HashSet<String>,
    pub advisory_only: HashSet<String>,
    pub block_on: Vec<String>,
    pub changed_paths: Vec<String>,
    pub head_sha: &'a str,
    pub patterns: Vec<FpPattern>,
}

/// `decideAutoTriage`: закрыть нить (`resolve` с причиной и ответом) или оставить (`skip`).
pub fn decide_auto_triage(thread: &Value, ctx: &TriageContext) -> Value {
    let skip = |reason: &str| json!({ "action": "skip", "reason": reason });
    let comment = thread.get("comments").and_then(|c| c.get(0));
    let of_comment = |key: &str| comment.and_then(|c| c.get(key));
    let first = of_comment("body").and_then(Value::as_str).unwrap_or("");
    if !first.starts_with(ctx.inline_marker) {
        return skip("not_ai_inline");
    }
    if !is_trusted_review_author(of_comment("author"), &ctx.trusted_authors, of_comment("user")) {
        return skip("untrusted_author");
    }

    let path = thread.get("path").filter(|p| js_truthy(p)).cloned().unwrap_or(json!(""));
    let key = finding_location_key(Some(&path), thread.get("line"));
    // Активный блокер не закрывается, даже если его текст похож на известный FP.
    if ctx.blocker_keys.contains(&key) {
        return skip("active_blocker");
    }

    let sha: String = ctx.head_sha.chars().take(7).collect();
    let sha = if sha.is_empty() { "?" } else { &sha };
    let resolve = |reason: &str, text: String| {
        json!({
            "action": "resolve",
            "reason": reason,
            "reply": format!("{}\n✅ **auto-triage:** {text} SHA `{sha}`.\n\n<sub>🤖 auto-triage</sub>", ctx.inline_marker),
        })
    };
    let text = format!("{} {first}", parse_inline_review_title(first));
    if match_fp_patterns(&text, &ctx.changed_paths, &ctx.patterns).is_some() {
        return resolve("known_fp", "известный false positive (e2e-in-diff / file-in-diff pattern).".into());
    }
    if ctx.advisory_only.contains(&key) {
        let tiers = ctx.block_on.join("/");
        let tiers = if tiers.is_empty() { "non-blocker" } else { &tiers };
        return resolve("advisory_only", format!("advisory ({tiers}) — не блокирует merge."));
    }
    if !ctx.current_keys.contains(&key) {
        return resolve(
            "superseded",
            "finding не воспроизведён в последнем прогоне (исправлено или отфильтровано).".into(),
        );
    }
    skip("still_active")
}

/// `buildTriageContext`: ключи находок прогона. Множества отдаются массивами, Set собирает JS.
pub fn build_triage_keys(all_findings: &[Value], blockers: &[Value], block_on: Option<&[Value]>) -> Map<String, Value> {
    let key_of = |f: &Value| finding_location_key(f.get("file"), f.get("line"));
    let tiers: IndexSet<String> = match block_on {
        Some(list) => list.iter().map(js_to_string).collect(),
        None => ["critical", "major"].map(String::from).into(),
    };
    let in_tiers = |f: &Value| f.get("severity").and_then(Value::as_str).is_some_and(|s| tiers.contains(s));
    let blocker_keys: IndexSet<String> = blockers.iter().map(key_of).collect();
    // Advisory, поднятая в строку по доказуемости (`actionabilityPromoted`), остаётся человеку:
    // смысл подъёма — чтобы её прочитали, а не чтобы бот закрыл нить раньше.
    let keep: HashSet<String> = all_findings
        .iter()
        .filter(|f| in_tiers(f) || f.get("actionabilityPromoted").is_some_and(js_truthy))
        .map(key_of)
        .collect();
    let advisory: IndexSet<String> = all_findings
        .iter()
        .filter(|f| !in_tiers(f))
        .map(key_of)
        .filter(|k| !blocker_keys.contains(k) && !keep.contains(k))
        .collect();
    let current: IndexSet<String> = all_findings.iter().map(key_of).collect();
    let mut out = Map::new();
    out.insert("currentKeys".into(), json!(current));
    out.insert("blockerKeys".into(), json!(blocker_keys));
    out.insert("advisoryOnly".into(), json!(advisory));
    out.insert("blockOn".into(), json!(tiers));
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fp_patterns::parse_fp_patterns_text;

    const MARKER: &str = "<!-- m -->";

    fn ctx() -> TriageContext<'static> {
        TriageContext {
            inline_marker: MARKER,
            trusted_authors: vec!["github-actions[bot]".into()],
            current_keys: ["a.ts|0", "b.ts|0"].map(String::from).into(),
            blocker_keys: ["b.ts|0".to_string()].into(),
            advisory_only: ["c.ts|0".to_string()].into(),
            block_on: vec!["critical".into()],
            changed_paths: vec![],
            head_sha: "0123456789",
            patterns: parse_fp_patterns_text(r#"{"id":"n","regex":"шум"}"#),
        }
    }

    fn thread(path: &str, line: u64, body: &str, author: &str) -> Value {
        json!({ "path": path, "line": line, "comments": [{ "body": body, "author": author }] })
    }

    #[test]
    fn decisions_in_order() {
        let bot = "GitHub-Actions[bot]";
        let own = format!("{MARKER}\n🟠 **major (x): t**");
        let noise = format!("{MARKER}\n**minor: шум**");
        let reason = |t: Value| decide_auto_triage(&t, &ctx())["reason"].as_str().unwrap().to_string();
        assert_eq!(reason(json!({})), "not_ai_inline");
        assert_eq!(reason(thread("a.ts", 1, &own, "eve")), "untrusted_author");
        assert_eq!(reason(thread("b.ts", 3, &noise, bot)), "active_blocker");
        assert_eq!(reason(thread("a.ts", 1, &noise, bot)), "known_fp");
        assert_eq!(reason(thread("c.ts", 1, &own, bot)), "advisory_only");
        assert_eq!(reason(thread("a.ts", 4, &own, bot)), "superseded");
        assert_eq!(reason(thread("a.ts", 3, &own, bot)), "still_active");
        let reply = decide_auto_triage(&thread("c.ts", 1, &own, bot), &ctx())["reply"].clone();
        assert!(reply.as_str().unwrap().contains("advisory (critical) — не блокирует merge. SHA `0123456`."));
    }

    #[test]
    fn promoted_and_blocking_locations_are_not_advisory() {
        let f = |file: &str, severity: &str| json!({ "file": file, "line": 2, "severity": severity });
        let mut promoted = f("p.ts", "minor");
        promoted["actionabilityPromoted"] = json!(true);
        let all = [f("a.ts", "minor"), promoted, f("b.ts", "minor"), f("b.ts", "major")];
        let out = build_triage_keys(&all, &[], None);
        assert_eq!(out["advisoryOnly"], json!(["a.ts|0"]));
        assert_eq!(out["blockOn"], json!(["critical", "major"]));
        assert_eq!(out["currentKeys"], json!(["a.ts|0", "p.ts|0", "b.ts|0"]));
    }
}
