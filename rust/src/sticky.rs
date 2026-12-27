//! Решения над комментариями PR (lib/github.mjs, `extractStickyFooterRaw` из lib/constants.mjs):
//! какой sticky свой, что в его машинном футере, какие старые инлайны удалить, какие нити открыты.
//! Запросы к GitHub и порядок записи — в JS.
//!
//! Тела комментариев мог править кто угодно, поэтому доверие — это маркер в начале тела И автор из
//! allowlist, а форма футера проверяется поэлементно.

use std::collections::HashSet;

use indexmap::IndexSet;
use serde_json::{json, Map, Value};

use crate::blast_findings::num_json;
use crate::findings::{js_is_whitespace, js_trim, js_truthy};
use crate::json_repair::{extract_json_object, sanitize_unpaired_surrogates};
use crate::report::{js_json_stringify, utf16_len};
use crate::triage::is_trusted_review_author;

const OPEN: &str = "<!--";
const CLOSE: &str = "-->";
/// Находка за этим числом теряет возраст и попадает в Δ как новая, поэтому оно выше набора крупного
/// PR; размер самого футера держит лимит комментария GitHub.
const PRIOR_FINDINGS_MAX: usize = 200;
const RUNS_MAX: usize = 5;
/// Предел тела sticky, как у отчёта; сам GitHub принимает 65 536 символов.
const STICKY_LIMIT: usize = 65_000;
const MAX_SAFE_INTEGER: f64 = 9_007_199_254_740_991.0;

/// `JSON.parse`: непарный суррогат строку не ломает.
fn parse(text: &str) -> Option<Value> {
    serde_json::from_str(&sanitize_unpaired_surrogates(js_trim(text))).ok()
}

/// Тело машинного футера (сырой JSON) под любым из ключей; None — футера нет.
///
/// Берётся последнее вхождение: находка может процитировать пример футера в своём тексте (PR #531),
/// и разбор «до первого» показывал чистый отчёт при шести живых находках. Закрытие — `-->` в конце
/// тела; если после футера что-то дописали, то последнее, до которого текст — валидный JSON; иначе
/// просто последнее, а ремонт JSON остаётся вызывающему.
pub fn footer_raw<'a>(body: &'a str, keys: &[&str]) -> Option<&'a str> {
    let after_key = |(at, _): (usize, &str)| {
        let inner = body[at + OPEN.len()..].trim_start_matches(js_is_whitespace);
        keys.iter().find_map(|key| inner.strip_prefix(key))
    };
    let rest = body.rmatch_indices(OPEN).find_map(after_key)?;
    if let Some(footer) = rest.trim_end_matches(js_is_whitespace).strip_suffix(CLOSE) {
        return Some(footer);
    }
    let before_close = || rest.rmatch_indices(CLOSE).map(|(at, _)| &rest[..at]);
    before_close().find(|text| parse(text).is_some()).or_else(|| before_close().next()).or(Some(rest))
}

/// Элементы списка `key`, у которых поле `field` — строка.
fn records(data: &Value, key: &str, field: &str) -> Vec<Value> {
    let list = data.get(key).and_then(Value::as_array).into_iter().flatten();
    list.filter(|x| x.get(field).is_some_and(Value::is_string)).cloned().collect()
}

/// Данные прошлого прогона: находки, история для Δ-блока, sha и номер прогона. None — футера нет
/// или его не удалось починить (GitHub режет длинный комментарий).
pub fn prior_data(body: &str, keys: &[&str]) -> Option<Value> {
    let raw = footer_raw(body, keys)?;
    let data = parse(raw).or_else(|| extract_json_object(raw).ok().map(|o| o.value)).filter(|d| !d.is_null())?;
    let mut findings = records(&data, "findings", "file");
    findings.truncate(PRIOR_FINDINGS_MAX);
    let mut runs = records(&data, "runs", "sha");
    runs.drain(..runs.len().saturating_sub(RUNS_MAX));
    let sha = data.get("sha").and_then(Value::as_str).unwrap_or("");
    let mut prior = json!({ "findings": findings, "runs": runs, "sha": sha });
    // В футере старого формата номера прогона нет (RFC 13).
    let run_index = data.get("runIndex").filter(|n| n.is_number()).and_then(Value::as_f64);
    if let Some(n) = run_index.filter(|n| *n > 0.0 && *n <= MAX_SAFE_INTEGER && n.trunc() == *n) {
        prior["runIndex"] = num_json(n);
    }
    Some(prior)
}

/// Тело для записи поверх `prior`. Свой футер есть только у полного отчёта; заметка о сбое и отчёт
/// роутера получают данные прошлого прогона блоком `prior_key`, иначе история PR началась бы с нуля.
/// Второе значение — «данные были, но не поместились».
pub fn carry_prior(body: &str, prior: &str, data_key: &str, prior_key: &str) -> (Option<String>, bool) {
    if footer_raw(body, &[data_key]).is_some() {
        return (None, false);
    }
    let Some(data) = prior_data(prior, &[data_key, prior_key]) else { return (None, false) };
    let mut json = String::new();
    js_json_stringify(&data, &mut json);
    // Текст находки не должен закрыть или открыть комментарий HTML.
    let json = json.replace(CLOSE, "--\\u003e").replace(OPEN, "\\u003c!--");
    let carried = format!("{body}\n{OPEN} {prior_key}{json} {CLOSE}");
    if utf16_len(&carried) <= STICKY_LIMIT {
        (Some(carried), false)
    } else {
        (None, true)
    }
}

fn has_marker(comment: &Value, marker: &str) -> bool {
    comment.get("body").and_then(Value::as_str).is_some_and(|b| b.starts_with(marker))
}

/// Комментарий бота: одного маркера мало, его напишет любой, кто может комментировать PR.
fn is_own(comment: &Value, marker: &str, trusted: &[String]) -> bool {
    let user = comment.get("user");
    has_marker(comment, marker) && is_trusted_review_author(user.and_then(|u| u.get("login")), trusted, user)
}

/// Номер последнего своего sticky и логины чужих авторов, поставивших наш маркер.
pub fn own_sticky(comments: &[Value], marker: &str, trusted: &[String]) -> (Option<usize>, Vec<String>) {
    let foreign = |c: &&Value| has_marker(c, marker) && !is_own(c, marker, trusted);
    let login = |c: &Value| {
        let login = c.get("user").and_then(|u| u.get("login")).and_then(Value::as_str);
        login.filter(|l| !l.is_empty()).unwrap_or("?").to_string()
    };
    let authors: IndexSet<String> = comments.iter().filter(foreign).map(login).collect();
    (comments.iter().rposition(|c| is_own(c, marker, trusted)), authors.into_iter().collect())
}

/// Какие старые инлайны удалить: `{remove: [id], kept, foreign}`.
///
/// Не удаляются инлайны только что отправленного ревью (`except_review`: сначала публикация, потом
/// чистка) и нити с ответами: удаление корня рвёт обсуждение.
pub fn stale_inline(comments: &[Value], marker: &str, trusted: &[String], except_review: &Value) -> Value {
    let id = |c: &Value, key: &str| c.get(key).filter(|v| js_truthy(v)).map(Value::to_string);
    let replied: HashSet<String> = comments.iter().filter_map(|c| id(c, "in_reply_to_id")).collect();
    let except = Some(except_review).filter(|v| js_truthy(v)).map(Value::to_string);
    let (mut remove, mut kept, mut foreign) = (Vec::new(), 0, 0);
    for c in comments.iter().filter(|c| has_marker(c, marker)) {
        if !is_own(c, marker, trusted) {
            foreign += 1;
        } else if except.is_some() && id(c, "pull_request_review_id") == except {
            continue;
        } else if id(c, "id").is_some_and(|id| replied.contains(&id)) {
            kept += 1;
        } else {
            remove.push(c.get("id").cloned().unwrap_or(Value::Null));
        }
    }
    json!({ "remove": remove, "kept": kept, "foreign": foreign })
}

/// Логин из GraphQL в форме REST: бот там без суффикса `[bot]`, а allowlist записан с ним. Суффикс
/// получает только `Bot` — пользователь с логином `github-actions` доверенным не станет.
fn author_login(author: Option<&Value>) -> Option<Value> {
    let author = author?;
    let login = author.get("login")?;
    let is_bot = author.get("__typename").and_then(Value::as_str) == Some("Bot");
    Some(match login.as_str() {
        Some(name) if is_bot && !name.is_empty() && !name.ends_with("[bot]") => json!(format!("{name}[bot]")),
        _ => login.clone(),
    })
}

/// Незакрытые нити ревью из узлов GraphQL.
pub fn open_threads(nodes: &[Value]) -> Vec<Value> {
    // Отсутствующее поле остаётся отсутствующим, как в JS.
    let fields = |pairs: Vec<(&str, Option<Value>)>| {
        pairs.into_iter().filter_map(|(k, v)| Some((k.to_string(), v?))).collect::<Map<String, Value>>()
    };
    let comment = |c: &Value| {
        Value::Object(fields(vec![("body", c.get("body").cloned()), ("author", author_login(c.get("author")))]))
    };
    let thread = |t: &Value| {
        let comments = t.get("comments").and_then(|c| c.get("nodes")).and_then(Value::as_array);
        let comments: Vec<Value> = comments.into_iter().flatten().map(comment).collect();
        let copy = |key: &'static str| (key, t.get(key).cloned());
        Value::Object(fields(vec![copy("id"), copy("path"), copy("line"), ("comments", Some(json!(comments)))]))
    };
    nodes.iter().filter(|t| !t.get("isResolved").is_some_and(js_truthy)).map(thread).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const KEY: &str = "ai-review-data:";
    const PRIOR: &str = "ai-review-prior-data:";
    const MARK: &str = "<!-- ai-review -->";

    /// Ожидания сняты с JS.
    #[test]
    fn footer_edges() {
        let cases: &[(&str, Option<&str>)] = &[
            (r#"<!--ai-review-data:{"a":1}-->"#, Some(r#"{"a":1}"#)),
            ("<!--\t\u{FEFF}ai-review-data:{\"a\":1}   -->\n\n  ", Some(r#"{"a":1}   "#)),
            (r#"<!-- ai-review-data:{"a":1} --> хвост --> ещё"#, Some(r#"{"a":1} "#)),
            (r#"<!-- ai-review-data:{"a":1} --><!-- ai-review-data:{"b":2} -->"#, Some(r#"{"b":2} "#)),
            (r#"`<!-- ai-review-data:{} -->` <!-- ai-review-prior-data:[1] -->"#, Some("{} -->` <!-- ai-review-prior-data:[1] ")),
            ("<!--   -->", None),
            ("<!-- ai-review-data:", Some("")),
            (r#"<!-- ai-review-data:{"a":1} -->{"junk"} -->"#, Some(r#"{"a":1} -->{"junk"} "#)),
            ("a <!-- ai-review-data:x --> b <!-- ai-review-data:y --> z --> c", Some("y --> z ")),
        ];
        for (body, expected) in cases {
            assert_eq!(footer_raw(body, &[KEY]), *expected, "{body}");
        }
    }

    #[test]
    fn carried_block_survives_next_run_and_cannot_close_the_comment() {
        let full = format!("{MARK}\n<!-- {KEY}{{\"sha\":\"abc\",\"runIndex\":3.0,\"findings\":[{{\"file\":\"a\",\"title\":\"--\\u003e <!-- x\"}}]}} -->");
        let (first, _) = carry_prior("сбой", &full, KEY, PRIOR);
        let first = first.unwrap();
        assert_eq!(first.matches(CLOSE).count(), 1, "{first}");
        // Заметка поверх заметки: данные берутся из перенесённого блока.
        let (second, _) = carry_prior("сбой", &first, KEY, PRIOR);
        assert_eq!(second.as_ref(), Some(&first));
        assert_eq!(prior_data(&first, &[KEY, PRIOR]).unwrap()["runIndex"], 3);
        assert_eq!(footer_raw(&first, &[KEY]), None, "вердикт прошлого прогона не выдаётся за текущий");
        assert_eq!(carry_prior(&"я".repeat(STICKY_LIMIT), &full, KEY, PRIOR), (None, true));
    }

    #[test]
    fn marker_alone_is_not_trust() {
        let c = |login: &str, kind: &str| json!({ "body": MARK, "user": { "login": login, "type": kind } });
        let trusted = ["github-actions[bot]".to_string()];
        let comments =
            [c("github-actions[bot]", "Bot"), c("evil", "User"), c("github-actions[bot]", "User"), json!({ "body": MARK })];
        let (own, foreign) = own_sticky(&comments, MARK, &trusted);
        assert_eq!(own, Some(0));
        assert_eq!(foreign, ["evil", "github-actions[bot]", "?"]);
    }

    #[test]
    fn graphql_user_does_not_become_a_bot() {
        let node = |kind: &str| json!({ "id": 1, "comments": { "nodes": [{ "author": { "login": "x", "__typename": kind } }] } });
        let authors: Vec<Value> =
            open_threads(&[node("Bot"), node("User")]).iter().map(|t| t["comments"][0]["author"].clone()).collect();
        assert_eq!(authors, [json!("x[bot]"), json!("x")]);
    }
}
