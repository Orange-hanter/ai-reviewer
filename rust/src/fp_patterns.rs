//! Порт `lib/fp-patterns.mjs`: курируемые FP-паттерны из JSONL и матчинг текста находки по ним.
//!
//! Паттерны — данные потребителя в диалекте JS RegExp, поэтому компилируются [`JsRegex`]. Файл
//! читает JS (при `REVIEW_PROFILE_TRUSTED=1` — из base, lib/trusted-input.mjs), сюда приходит текст.

use serde_json::{json, Value};

use crate::findings::{js_to_string, js_trim, js_truthy};
use crate::js_regex::JsRegex;

/// Лимит длины исходника регекса в UTF-16 (`String#length`).
pub const MAX_FP_REGEX_LENGTH: usize = 512;

/// Регекс вместе с исходником: между JS и Rust паттерн ходит исходником.
#[derive(Debug, Clone)]
struct Source {
    source: String,
    regex: JsRegex,
}

impl Source {
    fn parse(source: String, flags: &str) -> Option<Self> {
        Some(Source { regex: JsRegex::parse(&source, flags)?, source })
    }
}

#[derive(Debug, Clone)]
pub struct FpPattern {
    pub id: String,
    regex: Source,
    requires_path: Option<Source>,
    match_changed_basename: bool,
}

impl FpPattern {
    /// Паттерн от JS: `{id, regex: {source, flags}, requiresPath: {source, flags} | null, matchChangedBasename}`.
    pub fn from_value(v: &Value) -> Option<Self> {
        let compile = |v: &Value| {
            Source::parse(v.get("source")?.as_str()?.to_string(), v.get("flags").and_then(Value::as_str).unwrap_or(""))
        };
        Some(FpPattern {
            id: v.get("id").map(js_to_string)?,
            regex: compile(v.get("regex")?)?,
            requires_path: match v.get("requiresPath") {
                None | Some(Value::Null) => None,
                Some(p) => Some(compile(p)?),
            },
            match_changed_basename: v.get("matchChangedBasename").is_some_and(js_truthy),
        })
    }

    /// Разобранная строка JSONL: исходники, из которых JS собирает RegExp с флагом `i`.
    pub fn to_value(&self) -> Value {
        json!({
            "id": self.id,
            "regex": self.regex.source,
            "requiresPath": self.requires_path.as_ref().map(|p| &p.source),
            "matchChangedBasename": self.match_changed_basename,
        })
    }

    /// Паттерн срабатывает, когда совпал сам регекс, `requiresPath` — хотя бы по одному изменённому
    /// пути, а при `matchChangedBasename` текст называет имя хотя бы одного изменённого файла.
    fn matches(&self, text: &str, changed_paths: &[String]) -> bool {
        let path_ok = |re: &Source| changed_paths.iter().any(|p| re.regex.is_match(p));
        let basename_ok = || {
            changed_paths.iter().filter_map(|p| p.rsplit('/').next()).any(|b| !b.is_empty() && text.contains(b))
        };
        self.regex.regex.is_match(text)
            && self.requires_path.as_ref().is_none_or(path_ok)
            && (!self.match_changed_basename || basename_ok())
    }
}

/// Пустой, слишком длинный и потенциально взрывной источник отклоняются: `regress` перебирает с
/// возвратами, и зависший паттерн остановил бы весь фильтр. Строже JS-копии, та видит вложенный
/// квантификатор только в группах вида `(?…)`.
pub fn is_safe_regex_source(source: &str) -> bool {
    !source.is_empty()
        && source.encode_utf16().count() <= MAX_FP_REGEX_LENGTH
        && !has_explosive_group(source)
}

/// Есть ли группа под `+`, `*` или `{n,}`, внутри которой — такой же квантификатор или
/// альтернатива: `(a+)+`, `(?:a|a)*`. Содержимое lookaround наружу не считается: возвратов в него нет.
fn has_explosive_group(source: &str) -> bool {
    let mut outer = Vec::new();
    let (mut risky, mut in_class) = (false, false);
    let mut rest = source;
    while let Some(c) = rest.chars().next() {
        let after = &rest[c.len_utf8()..];
        match c {
            '\\' => {
                rest = after.chars().next().map_or("", |escaped| &after[escaped.len_utf8()..]);
                continue;
            }
            ']' => in_class = false,
            _ if in_class => {}
            '[' => in_class = true,
            '(' => {
                let lookaround = ["?=", "?!", "?<=", "?<!"].iter().any(|p| after.starts_with(p));
                outer.push((risky, lookaround));
                risky = false;
            }
            ')' => {
                if risky && starts_with_unbounded(after) {
                    return true;
                }
                let (before, lookaround) = outer.pop().unwrap_or_default();
                risky = before || (risky && !lookaround);
            }
            '|' => risky = true,
            _ if starts_with_unbounded(rest) => risky = true,
            _ => {}
        }
        rest = after;
    }
    false
}

/// `+`, `*` или `{n,}` в начале строки.
fn starts_with_unbounded(s: &str) -> bool {
    s.starts_with(['+', '*'])
        || s.strip_prefix('{').is_some_and(|t| {
            let tail = t.trim_start_matches(|c: char| c.is_ascii_digit());
            tail.len() < t.len() && tail.starts_with(",}")
        })
}

/// `parseFpPatternsText`: JSONL, по строке на паттерн. Битые строки пропускаются молча: файл правят
/// руками, и один сломанный паттерн не должен ронять прогон.
pub fn parse_fp_patterns_text(text: &str) -> Vec<FpPattern> {
    text.split('\n').filter_map(parse_line).collect()
}

fn parse_line(line: &str) -> Option<FpPattern> {
    let line = js_trim(line);
    if line.is_empty() || line.starts_with('#') {
        return None;
    }
    let row: Value = serde_json::from_str(line).ok()?;
    let field = |key: &str| row.get(key).filter(|v| js_truthy(v));
    let compile = |v: &Value| {
        let source = js_to_string(v);
        if is_safe_regex_source(&source) { Source::parse(source, "i") } else { None }
    };
    Some(FpPattern {
        id: js_to_string(field("id")?),
        regex: compile(field("regex")?)?,
        requires_path: match field("requiresPath") {
            None => None,
            Some(p) => Some(compile(p)?),
        },
        match_changed_basename: field("matchChangedBasename").is_some(),
    })
}

/// `matchFpPatterns`: id первого сработавшего паттерна.
pub fn match_fp_patterns<'a>(text: &str, changed_paths: &[String], patterns: &'a [FpPattern]) -> Option<&'a str> {
    patterns.iter().find(|p| p.matches(text, changed_paths)).map(|p| p.id.as_str())
}

#[cfg(test)]
mod tests {
    use super::*;

    const STARTER: &str = include_str!("../../feedback/fp-patterns.jsonl");

    fn s(items: &[&str]) -> Vec<String> {
        items.iter().map(|x| x.to_string()).collect()
    }

    #[test]
    fn starter_set_compiles_in_full() {
        let rows = STARTER.lines().filter(|l| !l.trim().is_empty() && !l.starts_with('#')).count();
        assert!(rows > 40);
        assert_eq!(parse_fp_patterns_text(STARTER).len(), rows);
    }

    #[test]
    fn broken_lines_are_skipped() {
        let text = [
            "# c",
            "",
            "{",
            r#"{"id":"a"}"#,
            r#"{"id":"b","regex":"("}"#,
            r#"{"id":"c","regex":"(?:a+)+"}"#,
            r#"{"id":"d","regex":"x","requiresPath":"["}"#,
            r#"{"id":"ok","regex":"x"}"#,
        ];
        let ids: Vec<_> = parse_fp_patterns_text(&text.join("\n")).into_iter().map(|p| p.id).collect();
        assert_eq!(ids, ["ok"]);
    }

    #[test]
    fn explosive_groups_are_rejected() {
        let long = "x".repeat(MAX_FP_REGEX_LENGTH + 1);
        for source in [
            "", &long, "(?:a+)+", "(a+)+$", "(a*)*$", "(a|a)+$", "((ab)+c)*", "(?<n>a+){2,}", "(a{1,})+", "(?:x(?:a|b))*", r"(\)+)+",
        ] {
            assert!(!is_safe_regex_source(source), "{source}");
        }
        for source in [
            "a+b*", "(a|b)c", "(?:foo|bar)?", "(?:ab)+", r"(\+|x)", r"(\+x)+", "(?:[+*|]x)+", "(?:(?!a+|b).)*", r"(?:\w+ ){2,4}", "(a+)b+",
        ] {
            assert!(is_safe_regex_source(source), "{source}");
        }
    }

    #[test]
    fn path_and_basename_conditions() {
        let p = parse_fp_patterns_text(
            r#"{"id":"p","regex":"нет файла","requiresPath":"\\.ts$","matchChangedBasename":true}"#,
        );
        assert_eq!(match_fp_patterns("НЕТ ФАЙЛА a.ts", &s(&["src/a.ts"]), &p), Some("p"));
        assert_eq!(match_fp_patterns("нет файла b.ts", &s(&["src/a.ts"]), &p), None);
        assert_eq!(match_fp_patterns("нет файла a.py", &s(&["a.py"]), &p), None);
    }
}
