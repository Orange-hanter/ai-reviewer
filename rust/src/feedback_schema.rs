//! Схема v1 журнала `fp-feedback.jsonl` (lib/feedback-schema.mjs).
//!
//! Строка без `schemaVersion` — легаси, дополняется до v1. Строка будущей версии отвергается, а не
//! переписывается: поля, которых эта версия не знает, пропали бы молча.

use serde::Serialize;
use serde_json::{json, Map, Value};

use crate::blast_findings::num_json;
use crate::findings::{js_number_or_zero, js_to_number, js_trim};
use crate::json_repair::sanitize_unpaired_surrogates;
use crate::report::js_json_stringify;

pub const FEEDBACK_SCHEMA_VERSION: i64 = 1;

const SOURCES: [&str; 2] = ["label", "reaction"];
const SIGNALS: [&str; 2] = ["fp", "tp"];
const SEVERITIES: [&str; 4] = ["critical", "major", "minor", "nit"];
const LEGACY_TS: &str = "1970-01-01T00:00:00.000Z";
const LEGACY_REPO: &str = "unknown/unknown";

/// `JSON.stringify(v)`.
pub fn js_stringify(v: &Value) -> String {
    let mut out = String::new();
    js_json_stringify(v, &mut out);
    out
}

/// Непустая строка или ничего.
fn filled(v: Option<&Value>) -> Option<&str> {
    v.and_then(Value::as_str).filter(|s| !s.is_empty())
}

fn one_of<'a>(v: Option<&'a Value>, allowed: &[&str]) -> Option<&'a str> {
    v.and_then(Value::as_str).filter(|s| allowed.contains(s))
}

fn copy_filled(from: &Value, keys: &[&str], to: &mut Map<String, Value>) {
    for key in keys {
        if let Some(s) = filled(from.get(key)) {
            to.insert((*key).into(), json!(s));
        }
    }
}

fn normalize_finding(raw: &Value) -> Option<Value> {
    if !raw.is_object() && !raw.is_array() {
        return None;
    }
    let mut out = Map::new();
    out.insert("file".into(), json!(raw.get("file").and_then(Value::as_str).unwrap_or("")));
    out.insert("line".into(), num_json(js_number_or_zero(raw.get("line")).max(0.0)));
    out.insert("severity".into(), json!(one_of(raw.get("severity"), &SEVERITIES).unwrap_or("minor")));
    out.insert("title".into(), json!(filled(raw.get("title")).unwrap_or("замечание")));
    copy_filled(raw, &["model", "body"], &mut out);
    Some(Value::Object(out))
}

/// Запись журнала → каноническая v1; `None` — чужая версия схемы или нет обязательных полей.
pub fn normalize_feedback_entry(raw: &Value) -> Option<Value> {
    let known = FEEDBACK_SCHEMA_VERSION as f64;
    let version = raw.as_object()?.get("schemaVersion").filter(|v| !v.is_null());
    if version.is_some_and(|v| js_to_number(v) != Some(known)) {
        return None;
    }
    let pr = raw.get("pr").and_then(js_to_number).filter(|n| n.is_finite() && n.fract() == 0.0 && *n > 0.0)?;
    let source = one_of(raw.get("source"), &SOURCES)?;
    let signal = one_of(raw.get("signal"), &SIGNALS)?;
    let finding = normalize_finding(raw.get("finding")?)?;

    let mut out = Map::new();
    out.insert("schemaVersion".into(), json!(FEEDBACK_SCHEMA_VERSION));
    out.insert("ts".into(), json!(filled(raw.get("ts")).unwrap_or(LEGACY_TS)));
    out.insert("repo".into(), json!(filled(raw.get("repo")).unwrap_or(LEGACY_REPO)));
    out.insert("pr".into(), num_json(pr));
    out.insert("source".into(), json!(source));
    out.insert("signal".into(), json!(signal));
    out.insert("finding".into(), finding);
    copy_filled(raw, &["label", "reaction", "user"], &mut out);
    let comment_id = raw.get("commentId").filter(|v| !v.is_null()).and_then(js_to_number);
    if let Some(id) = comment_id.filter(|n| n.is_finite()) {
        out.insert("commentId".into(), num_json(id));
    }
    Some(Value::Object(out))
}

/// Строка JSONL. Непарный суррогат (`\ud83d` — разрезанный эмодзи) JS в журнал пишет, а serde не
/// читает: он становится U+FFFD, иначе строка считалась бы битой и migrate отказался бы писать.
fn parse_line(line: &str) -> serde_json::Result<Value> {
    serde_json::from_str(line).or_else(|e| serde_json::from_str(&sanitize_unpaired_surrogates(line)).map_err(|_| e))
}

#[derive(Debug, Default, PartialEq, Serialize)]
pub struct MigrateStats {
    pub total: usize,
    pub valid: usize,
    pub migrated: usize,
    pub invalid: usize,
}

#[derive(Debug, Serialize)]
pub struct Migrated {
    pub entries: Vec<Value>,
    pub stats: MigrateStats,
    pub text: String,
}

/// Записи → строки JSONL, каждая с переводом строки.
pub fn to_jsonl(entries: &[Value]) -> String {
    entries.iter().map(|e| js_stringify(e) + "\n").collect()
}

/// Произвольный JSONL → канонический JSONL v1.
pub fn migrate_feedback_text(text: &str) -> Migrated {
    let mut entries = Vec::new();
    let mut stats = MigrateStats::default();
    for line in text.split('\n').filter(|l| !js_trim(l).is_empty()) {
        stats.total += 1;
        let parsed = parse_line(line).ok();
        let Some((raw, entry)) = parsed.and_then(|raw| normalize_feedback_entry(&raw).map(|e| (raw, e))) else {
            stats.invalid += 1;
            continue;
        };
        stats.valid += 1;
        stats.migrated += usize::from(js_stringify(&raw) != js_stringify(&entry));
        entries.push(entry);
    }
    Migrated { text: to_jsonl(&entries), entries, stats }
}

/// Текст журнала → (записи, сообщения о пропущенных строках).
pub fn read_feedback_text(text: &str) -> (Vec<Value>, Vec<String>) {
    let (mut rows, mut log) = (Vec::new(), Vec::new());
    for (i, line) in js_trim(text).split('\n').filter(|l| !l.is_empty()).enumerate() {
        match parse_line(line).map(|raw| normalize_feedback_entry(&raw)) {
            Ok(Some(entry)) => rows.push(entry),
            Ok(None) => log.push(format!("feedback log skip invalid line {}: unsupported schema or fields", i + 1)),
            Err(e) => log.push(format!("feedback log skip corrupt line {}: {e}", i + 1)),
        }
    }
    (rows, log)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn legacy() -> Value {
        json!({ "pr": "7", "source": "reaction", "signal": "fp", "commentId": "42", "user": "dev", "label": "",
                "finding": { "file": "a.ts", "line": -3, "severity": "blocker", "model": "m" } })
    }

    #[test]
    fn legacy_row_is_completed() {
        assert_eq!(
            js_stringify(&normalize_feedback_entry(&legacy()).unwrap()),
            r#"{"schemaVersion":1,"ts":"1970-01-01T00:00:00.000Z","repo":"unknown/unknown","pr":7,"source":"reaction","signal":"fp","finding":{"file":"a.ts","line":0,"severity":"minor","title":"замечание","model":"m"},"user":"dev","commentId":42}"#
        );
    }

    #[test]
    fn unknown_version_and_broken_fields_are_rejected() {
        for (key, value) in [
            ("schemaVersion", json!(2)), ("schemaVersion", json!("x")), ("pr", json!(1.5)), ("pr", json!(0)), ("pr", Value::Null),
            ("source", json!("sticky")), ("signal", json!(["fp"])), ("finding", json!("text")), ("finding", Value::Null),
        ] {
            let mut row = legacy();
            row[key] = value.clone();
            assert_eq!(normalize_feedback_entry(&row), None, "{key}={value}");
        }
        assert_eq!(normalize_feedback_entry(&json!([legacy()])), None);
    }

    #[test]
    fn migration_is_idempotent_and_counts_invalid() {
        let first = migrate_feedback_text(&format!("{}\r\n\n \nnot-json\n{{}}\n", legacy()));
        assert_eq!(first.stats, MigrateStats { total: 3, valid: 1, migrated: 1, invalid: 2 });
        let second = migrate_feedback_text(&first.text);
        assert_eq!((second.stats.migrated, second.stats.invalid), (0, 0));
        assert_eq!(second.text, first.text);
        assert_eq!(migrate_feedback_text("").text, "");
    }

    #[test]
    fn cut_emoji_does_not_lose_the_row() {
        let line = r#"{"pr":1,"source":"label","signal":"fp","finding":{"file":"a.ts","title":"x \ud83d"}}"#;
        let (rows, log) = read_feedback_text(&format!("{{bad}}\n{line}\n[]\n"));
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0]["finding"]["title"], "x \u{FFFD}");
        assert!(log[0].starts_with("feedback log skip corrupt line 1: "), "{log:?}");
        assert_eq!(log[1], "feedback log skip invalid line 3: unsupported schema or fields");
        assert_eq!(migrate_feedback_text(line).stats.invalid, 0);
    }
}
