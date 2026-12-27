//! Фидбэк ревью (lib/feedback.mjs): метка PR, реакции 👍/👎 на инлайнах и находки sticky → записи
//! журнала, кандидаты в eval-fixtures, markdown-журнал и отчёт. Сеть и файлы — в JS.

use std::collections::HashSet;
use std::sync::OnceLock;

use regex::Regex;
use serde_json::{json, Map, Value};

use crate::blast_findings::num_json;
use crate::feedback_schema::FEEDBACK_SCHEMA_VERSION;
use crate::findings::{js_number_or_zero, js_trim, js_truthy};
use crate::json_repair::extract_json_object;
use crate::prescan::js_template;
use crate::report::js_slice_utf16;
use crate::structure_evidence::sha256_str;
use crate::triage::is_trusted_review_author;

/// Поле, если оно истинно по правилам JS.
fn truthy<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    v.get(key).filter(|x| js_truthy(x))
}

/// `` `${v.key || fallback}` ``.
fn text_or(v: &Value, key: &str, fallback: &str) -> String {
    truthy(v, key).map_or_else(|| fallback.into(), |x| js_template(Some(x)))
}

/// `` `${v.key}` ``.
fn text(v: &Value, key: &str) -> String {
    js_template(v.get(key))
}

fn finding_of(entry: &Value) -> &Value {
    entry.get("finding").unwrap_or(&Value::Null)
}

pub fn finding_key(f: &Value) -> String {
    format!("{}|{}|{}|{}", text_or(f, "file", ""), text_or(f, "line", "0"), text_or(f, "severity", ""), text_or(f, "title", ""))
}

/// У реакции в ключ входит пользователь: 👎 от двух людей на один инлайн — два сигнала, а не дубль.
pub fn feedback_dedupe_key(entry: &Value) -> String {
    let is_reaction = entry.get("source").and_then(Value::as_str) == Some("reaction");
    let user = if is_reaction { text_or(entry, "user", "") } else { String::new() };
    format!(
        "{}#{}:{}:{}:{}:{}:{user}",
        text(entry, "repo"),
        text(entry, "pr"),
        text(entry, "source"),
        text(entry, "signal"),
        finding_key(finding_of(entry)),
        text_or(entry, "commentId", ""),
    )
}

/// Номера записей `incoming`, которых нет ни в журнале, ни раньше в самом `incoming`.
pub fn new_entries(existing: &[Value], incoming: &[Value]) -> Vec<usize> {
    let mut seen: HashSet<String> = existing.iter().map(feedback_dedupe_key).collect();
    (0..incoming.len()).filter(|i| seen.insert(feedback_dedupe_key(&incoming[*i]))).collect()
}

/// Заголовок находки в инлайне: `**major: текст**`, в старом формате — `**major (модель): текст**`.
/// Жадный захват до последнего `):` нужен моделям со скобками в имени.
fn finding_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        // `\s` и `.` диалекта JS: крейт regex понимает их иначе (U+FEFF, U+0085, \r, U+2028).
        let ws = r"[\t\n\x0B\x0C\r \x{A0}\x{1680}\x{2000}-\x{200A}\x{2028}\x{2029}\x{202F}\x{205F}\x{3000}\x{FEFF}]";
        let any = r"[^\n\r\x{2028}\x{2029}]";
        Regex::new(&format!(r"\*\*(critical|major|minor|nit)(?:{ws}*\(({any}+)\))?:{ws}*([^*]+)\*\*")).expect("регекс — константа")
    })
}

/// Все находки инлайна (в одном комментарии их может быть несколько); чужой комментарий — пусто.
pub fn parse_review_comment_findings(comment: &Value, inline_marker: &str) -> Vec<Value> {
    let Some(body) = comment.get("body").and_then(Value::as_str).filter(|b| b.starts_with(inline_marker)) else {
        return Vec::new();
    };
    let file = truthy(comment, "path").cloned().unwrap_or_else(|| json!(""));
    let line = num_json(js_number_or_zero(truthy(comment, "line").or(comment.get("original_line"))));
    let finding = |m: regex::Captures| {
        let group = |i: usize| m.get(i).map_or("", |g| js_trim(g.as_str()));
        json!({ "file": file, "line": line, "severity": group(1), "title": group(3), "model": group(2) })
    };
    finding_re().captures_iter(body).map(finding).collect()
}

/// Находки из машинного футера sticky. Футер бывает обрезан лимитом GitHub — тогда ремонт JSON.
pub fn parse_sticky_findings(footer: &str) -> Vec<Value> {
    let data = serde_json::from_str::<Value>(js_trim(footer)).ok().or_else(|| extract_json_object(footer).ok().map(|o| o.value));
    match data.as_ref().and_then(|d| d.get("findings")) {
        Some(Value::Array(findings)) => findings.clone(),
        _ => Vec::new(),
    }
}

/// Вход сбора записей. Реакции лежат в самом комментарии, полем `reactions`.
pub struct Harvest<'a> {
    pub ts: &'a str,
    pub repo: &'a Value,
    pub pr: &'a Value,
    pub labels: &'a [Value],
    pub fp_label: &'a str,
    pub sticky_findings: &'a [Value],
    pub comments: &'a [Value],
    pub trusted_authors: &'a [String],
    pub inline_marker: &'a str,
}

impl Harvest<'_> {
    fn entry(&self, source: &str, signal: &str) -> Value {
        json!({
            "schemaVersion": FEEDBACK_SCHEMA_VERSION, "ts": self.ts, "repo": self.repo, "pr": self.pr,
            "source": source, "signal": signal,
        })
    }

    /// Метка PR — сигнал по каждой находке sticky; реакция — по каждой находке своего инлайна.
    pub fn entries(&self) -> Vec<Value> {
        let mut entries = Vec::new();
        let labelled = self.labels.iter().any(|l| l.get("name").unwrap_or(l).as_str() == Some(self.fp_label));
        for finding in self.sticky_findings.iter().filter(|_| labelled) {
            let mut e = self.entry("label", "fp");
            e["label"] = json!(self.fp_label);
            e["finding"] = if finding.is_object() { finding.clone() } else { json!({}) };
            entries.push(e);
        }
        for comment in self.comments {
            let user = comment.get("user");
            if !is_trusted_review_author(user.and_then(|u| u.get("login")), self.trusted_authors, user) {
                continue;
            }
            let findings = parse_review_comment_findings(comment, self.inline_marker);
            for reaction in comment.get("reactions").and_then(Value::as_array).into_iter().flatten() {
                let content = reaction.get("content").and_then(Value::as_str);
                let signal = match content {
                    Some("+1") => "tp",
                    Some("-1") => "fp",
                    _ => continue,
                };
                for finding in &findings {
                    let mut e = self.entry("reaction", signal);
                    e["reaction"] = json!(content);
                    if let Some(id) = comment.get("id") {
                        e["commentId"] = id.clone();
                    }
                    e["finding"] = finding.clone();
                    if let Some(login) = reaction.get("user").and_then(|u| u.get("login")) {
                        e["user"] = login.clone();
                    }
                    entries.push(e);
                }
            }
        }
        entries
    }
}

/// Имя fixture: латиница заголовка и строка; заголовок без латиницы заменяет его хэш.
fn fixture_slug(finding: &Value) -> String {
    let title = text_or(finding, "title", "finding");
    let line = text_or(finding, "line", "0");
    let lower = title.to_lowercase();
    let words = lower.split(|c: char| !c.is_ascii_lowercase() && !c.is_ascii_digit()).filter(|w| !w.is_empty());
    let ascii: String = words.collect::<Vec<_>>().join("-").chars().take(24).collect();
    if ascii.len() >= 3 {
        return format!("{ascii}-L{line}");
    }
    format!("h{:.8}-L{line}", sha256_str(&title))
}

/// Черновик eval-fixture из записи о ложном срабатывании; без файла находки — `None`.
pub fn build_fixture_candidate(entry: &Value) -> Option<Value> {
    let finding = finding_of(entry);
    let file = truthy(finding, "file")?;
    // id становится именем файла и каталога fixture: поля находки не должны пронести `/` и `..`.
    let id: String = format!("fp-pr-{}-{}", text(entry, "pr"), fixture_slug(finding))
        .encode_utf16()
        .take(64)
        .map(|unit| match u8::try_from(unit).map(char::from) {
            Ok(c) if c.is_ascii_alphanumeric() || c == '_' || c == '-' => c,
            _ => '-',
        })
        .collect();
    let or = |key: &str, fallback: Value| truthy(finding, key).cloned().unwrap_or(fallback);
    let from: Map<String, Value> = ["ts", "pr", "repo", "source", "signal", "reaction", "label", "commentId"]
        .iter()
        .filter_map(|key| Some((key.to_string(), entry.get(key)?.clone())))
        .collect();
    let (pr, title) = (text(entry, "pr"), text_or(finding, "title", "finding"));
    Some(json!({
        "suggestedId": id,
        "fromFeedback": from,
        "meta": {
            "id": id,
            "description": format!("FP harvest PR #{pr}: {title} ({}/{})", text(entry, "source"), text(entry, "signal")),
            "expected": { "shouldBlock": false, "blockerCount": 0 },
        },
        "findings": [{
            "file": file,
            "line": or("line", json!(1)),
            "severity": or("severity", json!("major")),
            "confidence": 0.95,
            "title": or("title", json!("замечание")),
            "body": "auto-import from GitHub feedback (R8) — дополните diff.patch",
            "model": or("model", json!("harvest")),
        }],
        "diffNote": format!("Скопируйте unified diff из PR #{pr} в fixtures/{id}/diff.patch"),
    }))
}

/// Блок markdown-журнала по одной записи.
pub fn format_feedback_markdown(entry: &Value, candidates_dir: &str) -> String {
    let finding = finding_of(entry);
    let loc = match truthy(finding, "file") {
        Some(file) => {
            let line = truthy(finding, "line").map_or(String::new(), |l| format!(":{}", js_template(Some(l))));
            format!("`{}{line}`", js_template(Some(file)))
        }
        None => "(no location)".into(),
    };
    let is = |key: &str, value: &str| entry.get(key).and_then(Value::as_str) == Some(value);
    let src = if is("source", "reaction") {
        let emoji = if is("reaction", "-1") { "👎" } else { "👍" };
        format!("reaction {emoji} на inline #{}", text(entry, "commentId"))
    } else {
        format!("label `{}`", text(entry, "label"))
    };
    let candidate = match build_fixture_candidate(entry) {
        Some(c) => format!("· candidate: `{candidates_dir}/{}.json`", text(&c, "suggestedId")),
        None => "(no fixture — missing file path)".into(),
    };
    let user = truthy(entry, "user").map_or(String::new(), |u| format!(" (@{})", js_template(Some(u))));
    format!(
        "### {} · PR #{} (R8 auto)\n- Источник: {src}{user}\n- Finding: [{}] {loc} «{}»\n- Signal: **{}** {candidate}\n",
        js_slice_utf16(&text(entry, "ts"), 10),
        text(entry, "pr"),
        text(finding, "severity"),
        text_or(finding, "title", ""),
        text(entry, "signal"),
    )
}

/// Отчёт CLI по итогу сбора.
pub fn format_harvest_report(result: &Value) -> String {
    let list = |key: &str| result.get(key).and_then(Value::as_array).map_or(&[][..], Vec::as_slice);
    let entries = list("newEntries");
    let persisted = result.get("persistedEntries").filter(|v| !v.is_null());
    let mut lines = vec![
        "=== pr-review feedback harvest (R8) ===".to_string(),
        format!("PR #{} · {}", text(result, "pr"), text(result, "repo")),
        format!(
            "Новых записей: {} (persisted: {}, всего в логе: {})",
            entries.len(),
            persisted.map_or_else(|| entries.len().to_string(), |v| js_template(Some(v))),
            text(result, "totalInLog"),
        ),
        format!("Fixture candidates: {}", text(result, "candidatesWritten")),
    ];
    for e in entries {
        let f = finding_of(e);
        let place = format!("{}:{} «{}»", text(f, "file"), text(f, "line"), text(f, "title"));
        lines.push(format!("- [{}] {} · {place}", text(e, "signal"), text(e, "source")));
    }
    if entries.is_empty() {
        lines.push("- (нет нового feedback)".into());
    }
    for (key, title) in [("warnings", "Warnings:"), ("writeErrors", "Write errors:")] {
        if !list(key).is_empty() {
            lines.extend([String::new(), title.into()]);
            lines.extend(list(key).iter().map(|v| format!("- {}", js_template(Some(v)))));
        }
    }
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    const MARK: &str = "<!-- ai-review-inline -->";

    fn comment(body: &str, login: &str) -> Value {
        json!({
            "id": 9, "path": "a.ts", "line": null, "original_line": 5, "body": format!("{MARK}\n{body}"),
            "user": { "login": login, "type": "Bot" },
            "reactions": [{ "content": "-1", "user": { "login": "dev" } }, { "content": "eyes" }, { "content": "+1" }],
        })
    }

    fn harvest(labels: Value, comments: &[Value]) -> Vec<Value> {
        Harvest {
            ts: "2026-07-05T00:00:00.000Z",
            repo: &json!("o/r"),
            pr: &json!(7),
            labels: labels.as_array().unwrap(),
            fp_label: "ai-review-fp",
            sticky_findings: &[json!({ "file": "b.ts", "title": "t" }), json!("мусор")],
            comments,
            trusted_authors: &["bot[bot]".to_string()],
            inline_marker: MARK,
        }
        .entries()
    }

    #[test]
    fn inline_findings_old_and_new_heading() {
        let titles = |body: &str| -> Vec<(String, String)> {
            let found = parse_review_comment_findings(&comment(body, "x"), MARK);
            found.iter().map(|f| (text(f, "title"), text(f, "model"))).collect()
        };
        let pair = |a: &str, b: &str| (a.to_string(), b.to_string());
        assert_eq!(titles("🟠 **major (m (v2)): гонка**\n\n---\n**nit: b **"), [pair("гонка", "m (v2)"), pair("b", "")]);
        assert_eq!(titles("**blocker: x** major: y"), []);
        assert_eq!(parse_review_comment_findings(&comment("**major: x**", "x"), MARK)[0]["line"], 5);
        assert!(parse_review_comment_findings(&json!({ "body": format!("> {MARK}\n**major: x**") }), MARK).is_empty());
    }

    #[test]
    fn sticky_footer_is_repaired_when_cut() {
        assert_eq!(parse_sticky_findings(r#" {"findings":[{"file":"a.ts"}]} "#).len(), 1);
        assert_eq!(parse_sticky_findings(r#"{"findings":[{"file":"a.ts"},{"file":"b"#).len(), 2);
        assert_eq!(parse_sticky_findings(r#"{"findings":[{"title":"x \ud83d"}]}"#)[0]["title"], "x \u{FFFD}");
        for footer in ["", "null", "[]", r#"{"findings":{}}"#, "text"] {
            assert!(parse_sticky_findings(footer).is_empty(), "{footer}");
        }
    }

    #[test]
    fn signals_come_from_label_and_trusted_inline() {
        let brief = |entries: Vec<Value>| -> Vec<String> { entries.iter().map(feedback_dedupe_key).collect() };
        assert_eq!(
            brief(harvest(json!([]), &[comment("**major: a** **nit: b**", "Bot[bot]"), comment("**major: c**", "eve")])),
            [
                "o/r#7:reaction:fp:a.ts|5|major|a:9:dev",
                "o/r#7:reaction:fp:a.ts|5|nit|b:9:dev",
                "o/r#7:reaction:tp:a.ts|5|major|a:9:",
                "o/r#7:reaction:tp:a.ts|5|nit|b:9:",
            ]
        );
        for labels in [json!(["ai-review-fp"]), json!([{ "name": "x" }, { "name": "ai-review-fp" }])] {
            assert_eq!(brief(harvest(labels, &[])), ["o/r#7:label:fp:b.ts|0||t::", "o/r#7:label:fp:|0||::"]);
        }
    }

    #[test]
    fn repeated_signal_is_dropped_but_second_user_is_not() {
        let entry = |user: &str| json!({ "pr": 1, "source": "reaction", "signal": "fp", "user": user, "finding": { "file": "a" } });
        assert_eq!(new_entries(&[entry("a")], &[entry("a"), entry("b"), entry("b")]), [1]);
    }

    #[test]
    fn candidate_id_is_a_safe_file_name() {
        let id = |line: Value, title: &str| {
            let entry = json!({ "pr": 7, "finding": { "file": "a.ts", "line": line, "title": title } });
            text(&build_fixture_candidate(&entry).unwrap(), "suggestedId")
        };
        assert_eq!(id(json!(12), "Unsafe  eval()!"), "fp-pr-7-unsafe-eval-L12");
        assert_eq!(id(json!("/../../x"), "unsafe eval"), "fp-pr-7-unsafe-eval-L-------x");
        assert_eq!(id(json!("😀"), "unsafe eval"), "fp-pr-7-unsafe-eval-L--");
        assert!(id(Value::Null, "гонка").starts_with("fp-pr-7-h"));
        assert_eq!(id(json!("9".repeat(99)), "x").len(), 64);
        assert_eq!(build_fixture_candidate(&json!({ "pr": 1, "finding": { "title": "x" } })), None);
    }

    #[test]
    fn markdown_and_report() {
        let mut entry = json!({
            "ts": "2026-07-05T12:00:00Z", "pr": 1, "source": "reaction", "signal": "fp", "reaction": "-1", "commentId": 3,
            "user": "dev", "finding": { "file": "a.ts", "line": 2, "severity": "major", "title": "False alarm" },
        });
        assert_eq!(
            format_feedback_markdown(&entry, "dir"),
            "### 2026-07-05 · PR #1 (R8 auto)\n- Источник: reaction 👎 на inline #3 (@dev)\n\
             - Finding: [major] `a.ts:2` «False alarm»\n- Signal: **fp** · candidate: `dir/fp-pr-1-false-alarm-L2.json`\n"
        );
        entry["finding"] = json!({});
        assert!(format_feedback_markdown(&entry, "dir").ends_with("«»\n- Signal: **fp** (no fixture — missing file path)\n"));

        let report = format_harvest_report(&json!({ "pr": 1, "repo": "o/r", "newEntries": [], "totalInLog": 4, "candidatesWritten": 0, "warnings": ["w"] }));
        assert!(report.ends_with("(persisted: 0, всего в логе: 4)\nFixture candidates: 0\n- (нет нового feedback)\n\nWarnings:\n- w"), "{report}");
    }
}
