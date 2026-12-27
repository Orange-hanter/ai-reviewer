//! Оценка gold-кейсов и сводка бенчмарка без LLM (lib/benchmark.mjs).

use serde_json::{json, Map, Value};

use crate::blast_findings::num_json;
use crate::findings::{js_to_number, js_to_string, js_trim, js_truthy};
use crate::prescan::js_template;

/// Допуск по строке: по тем же ±3 carry-over считает находку «той же».
pub const DEFAULT_LOCATION_TOLERANCE: f64 = 3.0;

fn truthy<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    v.get(key).filter(|x| js_truthy(x))
}

/// Поле, как `v.key ?? undefined`.
fn present<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    v.get(key).filter(|x| !x.is_null())
}

fn list<'a>(v: &'a Value, key: &str) -> &'a [Value] {
    v.get(key).and_then(Value::as_array).map_or(&[], Vec::as_slice)
}

fn norm_title(v: Option<&Value>) -> String {
    js_trim(&v.filter(|x| js_truthy(x)).map(js_to_string).unwrap_or_default().to_lowercase()).to_string()
}

fn title_matches(findings: &[Value], needle: &Value) -> bool {
    let needle = norm_title(Some(needle));
    !needle.is_empty() && findings.iter().any(|f| norm_title(f.get("title")).contains(&needle))
}

fn norm_path(v: Option<&Value>) -> String {
    let path = v.filter(|x| js_truthy(x)).map(js_to_string).unwrap_or_default();
    let path = js_trim(&path);
    path.strip_prefix("./").unwrap_or(path).to_string()
}

/// Попадание в размеченное место: тот же файл и строка в пределах допуска. Нужна там, где разметка
/// из чужого репозитория и её формулировки не совпадают с формулировками движка.
/// Место без строк — «где-то в этом файле».
pub fn location_matches(findings: &[Value], target: &Value, tolerance: Option<f64>) -> bool {
    let file = norm_path(target.get("file"));
    if file.is_empty() {
        return false;
    }
    let number = |v: Option<&Value>| v.and_then(js_to_number).filter(|n| n.is_finite());
    let (from, to) = match target.get("lines").and_then(Value::as_array) {
        Some(range) => (number(range.first()), number(range.get(1).filter(|v| !v.is_null()).or(range.first()))),
        None => (number(target.get("line")), number(target.get("line"))),
    };
    let tolerance = tolerance.unwrap_or(DEFAULT_LOCATION_TOLERANCE);
    findings.iter().filter(|f| norm_path(f.get("file")) == file).any(|f| {
        let Some((from, to)) = from.zip(to) else { return true };
        number(f.get("line")).is_some_and(|l| l >= from.min(to) - tolerance && l <= from.max(to) + tolerance)
    })
}

fn format_location(target: &Value) -> String {
    let file = norm_path(target.get("file"));
    if let Some(range) = target.get("lines").and_then(Value::as_array) {
        let from = range.first();
        let to = range.get(1).filter(|to| !to.is_null() && Some(*to) != from);
        let to = to.map(|to| format!("-{}", js_template(Some(to)))).unwrap_or_default();
        return format!("{file}:{}{to}", js_template(from));
    }
    match present(target, "line") {
        Some(line) => format!("{file}:{}", js_template(Some(line))),
        None => file,
    }
}

/// Оценка кейса: `meta.expect` против результата прогона.
pub fn score_gold_case(meta: &Value, would_block: &Value, findings: &[Value]) -> Value {
    let none = Value::Null;
    let expect = truthy(meta, "expect").unwrap_or(&none);
    let mut hints = Vec::new();

    let would_block_match = expect.get("wouldBlock").is_none_or(|e| e == would_block);
    if !would_block_match {
        let expected = js_template(expect.get("wouldBlock"));
        hints.push(format!("wouldBlock: ожидали {expected}, получили {}", js_template(Some(would_block))));
    }

    let must_find = list(expect, "mustFindTitles");
    let (found, missed): (Vec<&Value>, Vec<&Value>) = must_find.iter().partition(|t| title_matches(findings, t));
    hints.extend(missed.iter().map(|t| format!("recall: нет находки с «{}» в title", js_template(Some(t)))));

    let violations: Vec<&Value> =
        list(expect, "mustNotFindTitles").iter().filter(|t| title_matches(findings, t)).collect();
    hints.extend(violations.iter().map(|t| format!("precision: неожиданная находка с «{}» в title", js_template(Some(t)))));

    // Отдельный счётчик: «нашёл нужное слово» и «попал в нужную строку» — разные величины.
    let default = json!(DEFAULT_LOCATION_TOLERANCE as i64);
    let tolerance = present(expect, "locationTolerance").unwrap_or(&default);
    let (hits, misses): (Vec<&Value>, Vec<&Value>) =
        list(expect, "mustFindLocations").iter().partition(|loc| location_matches(findings, loc, tolerance.as_f64()));
    hints.extend(misses.iter().map(|loc| {
        format!("recall: нет находки в {} (±{})", format_location(loc), js_template(Some(tolerance)))
    }));

    json!({
        "ok": would_block_match && violations.is_empty() && missed.is_empty() && misses.is_empty(),
        "precisionHints": hints,
        "recallHits": found,
        "wouldBlockMatch": would_block_match,
        "mustFindHits": found,
        "mustNotFindViolations": violations,
        "locationHits": hits,
        "locationMisses": misses,
    })
}

/// Почему прогон — не вердикт; Null — вердикт. Fail-closed при недоступной модели даёт
/// `wouldBlock` без находок: это отсутствие измерения, а не блок (GLD-002). Пропуск роутером измерен.
pub fn unmeasured_reason(detailed: &Value) -> Value {
    if truthy(detailed, "degraded").is_none() || truthy(detailed, "routed").is_some() {
        return Value::Null;
    }
    truthy(detailed, "reason").cloned().unwrap_or_else(|| json!("degraded"))
}

fn rate(part: usize, whole: usize) -> Value {
    if whole == 0 {
        Value::Null
    } else {
        num_json(part as f64 / whole as f64)
    }
}

/// Сводка серии. Неизмеренные кейсы ни в одну долю не входят, их число — отдельно.
pub fn aggregate_benchmark(all: &[Value]) -> Value {
    let none = Value::Null;
    let results: Vec<&Value> = all.iter().filter(|r| truthy(r, "unmeasured").is_none()).collect();
    let (mut passed, mut expected, mut matched) = (0, 0, 0);
    let (mut titles, mut title_hits, mut violations) = (0, 0, 0);
    let (mut locations, mut location_hits) = (0, 0);
    // Кейсы хотя бы с одним попаданием: счёт по местам наказывает дважды за один дефект,
    // размазанный по нескольким строкам (RFC 03, «Скоринг»).
    let (mut location_cases, mut location_case_hits) = (0, 0);
    let mut by_type: Map<String, Value> = Map::new();

    for r in &results {
        let score = r.get("score").unwrap_or(&none);
        let expect = r.get("expect").unwrap_or(&none);
        let ok = usize::from(truthy(score, "ok").is_some());
        passed += ok;
        let kind = truthy(r, "type").map_or_else(|| "unknown".into(), |t| js_template(Some(t)));
        let seen = by_type.entry(kind).or_insert_with(|| json!({ "total": 0, "passed": 0 }));
        for (key, n) in [("total", 1), ("passed", ok)] {
            seen[key] = json!(seen[key].as_u64().unwrap_or(0) + n as u64);
        }
        if expect.get("wouldBlock").is_some() {
            expected += 1;
            matched += usize::from(truthy(score, "wouldBlockMatch").is_some());
        }
        titles += list(expect, "mustFindTitles").len();
        title_hits += list(score, "mustFindHits").len();
        violations += list(score, "mustNotFindViolations").len();
        let (targets, hits) = (list(expect, "mustFindLocations").len(), list(score, "locationHits").len());
        locations += targets;
        location_hits += hits;
        if targets > 0 {
            location_cases += 1;
            location_case_hits += usize::from(hits > 0);
        }
    }

    let precision = if titles + violations > 0 {
        num_json(1.0 - violations as f64 / (titles + violations) as f64)
    } else {
        Value::Null
    };
    json!({
        "total": results.len(),
        "unmeasured": all.len() - results.len(),
        "passed": passed,
        "passRate": rate(passed, results.len()),
        "wouldBlock": { "expected": expected, "matched": matched, "rate": rate(matched, expected) },
        "recall": { "targets": titles, "hits": title_hits, "rate": rate(title_hits, titles) },
        "locationCaseRecall": {
            "cases": location_cases, "hits": location_case_hits, "rate": rate(location_case_hits, location_cases),
        },
        "locationRecall": { "targets": locations, "hits": location_hits, "rate": rate(location_hits, locations) },
        "precision": { "fpViolations": violations, "rate": precision },
        "byType": by_type,
    })
}

/// Оценка записи прогона из JSON/JSONL. Упавший кейс приходит без меты: пустому `expect` нечего
/// нарушить, поэтому падение проверяется первым.
pub fn score_from_record(record: &Value) -> Value {
    let none = Value::Null;
    let unknown = json!("?");
    let mut out = Map::new();
    let mut put = |key: &str, v: Option<&Value>| {
        if let Some(v) = v {
            out.insert(key.into(), v.clone());
        }
    };
    if let Some(error) = truthy(record, "error") {
        put("id", truthy(record, "id").or(Some(&unknown)));
        put("type", record.get("type"));
        put("wouldBlock", Some(&none));
        put("findingsCount", Some(&json!(0)));
        put("score", Some(&json!({
            "ok": false,
            "precisionHints": [format!("прогон упал: {}", js_template(Some(error)))],
            "recallHits": [],
            "wouldBlockMatch": false,
            "mustFindHits": [],
            "mustNotFindViolations": [],
            "locationHits": [],
            "locationMisses": [],
        })));
        return Value::Object(out);
    }
    let own_expect = json!({ "expect": truthy(record, "expect").cloned().unwrap_or_else(|| json!({})) });
    let meta = truthy(record, "meta").unwrap_or(&own_expect);
    put("id", truthy(record, "id").or(truthy(meta, "id")).or(Some(&unknown)));
    put("type", truthy(meta, "type").or(record.get("type")));
    put("expect", meta.get("expect"));
    if let Some(reason) = truthy(record, "unmeasured") {
        put("wouldBlock", Some(&none));
        put("findingsCount", Some(&json!(0)));
        put("unmeasured", Some(reason));
        put("score", Some(&none));
        return Value::Object(out);
    }
    let findings = list(record, "findings");
    let exit_one = record.get("code").and_then(Value::as_f64) == Some(1.0);
    let would_block = json!(record.get("wouldBlock") == Some(&json!(true)) || exit_one);
    put("wouldBlock", Some(&would_block));
    put("findingsCount", Some(&json!(findings.len())));
    put("score", Some(&score_gold_case(meta, &would_block, findings)));
    Value::Object(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crashed_and_unmeasured_records_are_not_passes() {
        let crashed = score_from_record(&json!({ "id": "a", "error": "boom" }));
        assert_eq!(crashed["score"]["ok"], false);
        let unmeasured = score_from_record(&json!({ "id": "b", "unmeasured": "degraded", "wouldBlock": true }));
        assert_eq!(unmeasured["score"], Value::Null);
        let sum = aggregate_benchmark(&[crashed, unmeasured]);
        assert_eq!((&sum["total"], &sum["passed"], &sum["unmeasured"]), (&json!(1), &json!(0), &json!(1)));
    }

    #[test]
    fn location_without_lines_needs_only_the_file() {
        let findings = [json!({ "file": "./a.rs", "line": 90 })];
        assert!(location_matches(&findings, &json!({ "file": "a.rs" }), None));
        assert!(location_matches(&findings, &json!({ "file": "a.rs", "lines": [80, 87] }), None));
        assert!(!location_matches(&findings, &json!({ "file": "a.rs", "lines": [80, 86] }), None));
        assert!(!location_matches(&findings, &json!({}), None));
    }
}
