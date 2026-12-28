//! Источники пакетов в добавленных строках lockfile (lib/lockfile-registry.mjs), без LLM.
//!
//! Правка источника на чужой хост подменяет зависимость, не трогая package.json, а модель в десятках
//! тысяч строк хэшей её пропустит. Поэтому каждое значение строки читается так, как его прочтёт
//! менеджер пакетов, и источник вне списка даёт находку major в форме prescan — она идёт в гейт.
//! Что нельзя прочесть однозначно (`\`, `%`, userinfo, порт, кавычка без пары), — тоже находка.
//!
//! Текст пишет автор PR, а необработанная ошибка движка merge не блокирует. Поэтому здесь нет
//! индексации с паникой, а разбор строки линейный: бэктрекинг на строке из `\"` ушёл бы в таймаут.

use std::collections::HashSet;
use std::sync::LazyLock;

use regex::Regex;
use reqwest::Url;
use serde_json::{json, Value};

use crate::findings::js_is_whitespace;
use crate::json_repair::sanitize_unpaired_surrogates;
use crate::report::js_slice_utf16;
use crate::router::extract_file_diff_sections;

pub const DEFAULT_REGISTRIES: [&str; 2] = ["registry.npmjs.org", "registry.yarnpkg.com"];
const RULE: &str = "lockfile-foreign-registry";
const MAX_FINDINGS: usize = 20;
const LOCKFILES: [&str; 3] = ["package-lock.json", "yarn.lock", "pnpm-lock.yaml"];

/// Регекс из JS: `@S@` — `\s` в наборе JS, `@STR@` — строка JSON в двойных кавычках.
fn js_like(source: &str) -> Regex {
    let string = r#""(?:[^"\\]|\\[^\n\r\x{2028}\x{2029}])*""#;
    let source = source.replace("@STR@", string).replace("@S@", r"[[\s--\x{85}]\x{FEFF}]");
    Regex::new(&source).unwrap_or_else(|e| panic!("регекс не компилируется: {e}"))
}

macro_rules! re {
    ($name:ident, $source:expr) => {
        static $name: LazyLock<Regex> = LazyLock::new(|| js_like($source));
    };
}

re!(HUNK, r"^@@ -[0-9]+(?:,[0-9]+)? \+([0-9]+)(?:,[0-9]+)? @@");
// Спецификация стоит в начале значения или сразу после `name@` / `@scope/name@`.
re!(NAME_AT, r"^(?:@[A-Za-z0-9._~-]+/)?[A-Za-z0-9._~-]+@([^\n\r\x{2028}\x{2029}]+)$");
re!(PROTO, r"^(?i-u:(git\+[a-z0-9+.-]*|git|github|gitlab|bitbucket|gist|file|link|portal|exec|patch|https?|ssh):)");
re!(URL_START, r"^[A-Za-z][A-Za-z0-9+.-]*://");
re!(URL_ANYWHERE, r"[A-Za-z][A-Za-z0-9+.-]*://");
// `git@github.com:org/repo`: npm и yarn ставят это как git-зависимость.
re!(SCP, r"^[A-Za-z0-9_.-]+@[A-Za-z0-9-]+(?:\.[A-Za-z0-9-]+)+:");
re!(
    SPEC_HINT,
    r#"://|(?:^|@S@|["'@,{\[])(?i-u:git\+|git:|github:|gitlab:|bitbucket:|gist:|file:|link:|portal:|exec:|patch:|https?:|ssh:)"#
);
re!(FUNDING_OPEN, r#"^@S@*"funding"@S@*:@S@*[\[{]@S@*$"#);
re!(FUNDING_ONE, r#"^@S@*"funding"@S@*:@S@*@STR@@S@*,?@S@*$"#);
re!(FUNDING_INSIDE, r#"^@S@*(?:[\[{]|[\]}],?|"(?:type|url)"@S@*:@S@*@STR@@S@*,?|@STR@@S@*,?)@S@*$"#);
re!(BRACKET_OPEN, r"^@S@*[\[{]@S@*$");
re!(BRACKET_CLOSE, r"^@S@*[\]}],?@S@*$");

/// Хосты из `REVIEW_LOCKFILE_REGISTRIES`: `'a.com, https://b.org/x'` → `[a.com, b.org]`.
pub fn parse_registries(raw: &str) -> Vec<String> {
    raw.split(',')
        .map(|s| s.trim_matches(js_is_whitespace))
        .filter(|s| !s.is_empty())
        .filter_map(|s| Url::parse(&if s.contains("://") { s.to_string() } else { format!("https://{s}") }).ok())
        .filter_map(|u| u.host_str().map(str::to_lowercase))
        .filter(|host| !host.is_empty())
        .collect()
}

/// Значение строки lockfile.
#[derive(Debug, PartialEq)]
pub struct Token {
    pub raw: String,
    /// Как его прочтёт менеджер пакетов; None — строка в кавычках не декодируется.
    pub value: Option<String>,
}

fn is_line_terminator(c: char) -> bool {
    matches!(c, '\n' | '\r' | '\u{2028}' | '\u{2029}')
}

/// Где закроется строка, если её содержимое начинается с байта `i`: таблицы для `"` (с escape'ами
/// JSON) и `'` (`''` внутри — кавычка). Считаются с конца за один проход.
struct Closing {
    double: Vec<Option<usize>>,
    single: Vec<Option<usize>>,
}

impl Closing {
    fn new(line: &str) -> Self {
        let mut t = Closing { double: vec![None; line.len() + 1], single: vec![None; line.len() + 1] };
        // Символ справа от текущего и позиция за ним.
        let mut right: Option<(char, usize)> = None;
        for (i, c) in line.char_indices().rev() {
            let after = i + c.len_utf8();
            t.double[i] = match (c, right) {
                ('"', _) => Some(i),
                ('\\', Some((next, past))) if !is_line_terminator(next) => t.double[past],
                ('\\', _) => None,
                _ => t.double[after],
            };
            t.single[i] = match (c, right) {
                // `''` — кавычка внутри строки, если дальше есть чем закрыть; иначе закрывает первая.
                ('\'', Some(('\'', past))) => t.single[past].or(Some(i)),
                ('\'', _) => Some(i),
                _ => t.single[after],
            };
            right = Some((c, after));
        }
        t
    }
}

/// Значения строки и признак кавычки без пары.
pub fn tokenize(line: &str) -> (Vec<Token>, bool) {
    let closing = Closing::new(line);
    let plain_end = |c: char| js_is_whitespace(c) || matches!(c, '"' | '\'' | ',' | '{' | '}' | '[' | ']');
    let (mut tokens, mut unpaired) = (Vec::new(), false);
    let mut at = 0;
    while let Some(c) = line[at..].chars().next() {
        let body = at + c.len_utf8();
        let close = match c {
            '"' => closing.double[body],
            '\'' => closing.single[body],
            _ => None,
        };
        if let Some(end) = close {
            let raw = &line[body..end];
            let value = if c == '"' {
                serde_json::from_str(&sanitize_unpaired_surrogates(&format!("\"{raw}\""))).ok()
            } else {
                Some(raw.replace("''", "'"))
            };
            tokens.push(Token { raw: raw.into(), value });
            at = end + 1;
        } else if plain_end(c) {
            unpaired |= matches!(c, '"' | '\'');
            at = body;
        } else {
            let end = line[at..].find(plain_end).map_or(line.len(), |n| at + n);
            let raw = &line[at..end];
            tokens.push(Token { raw: raw.into(), value: Some(raw.strip_suffix(':').unwrap_or(raw).into()) });
            at = end;
        }
    }
    (tokens, unpaired)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Kind {
    Ambiguous,
    Foreign,
    Http,
    Scheme,
    Git,
    Local,
}

impl Kind {
    pub fn name(self) -> &'static str {
        match self {
            Kind::Ambiguous => "ambiguous",
            Kind::Foreign => "foreign",
            Kind::Http => "http",
            Kind::Scheme => "scheme",
            Kind::Git => "git",
            Kind::Local => "local",
        }
    }

    fn title(self, detail: &str) -> String {
        let what = match self {
            Kind::Foreign => "пакет ставится не из разрешённого реестра",
            Kind::Http => "пакет ставится по нешифрованному http",
            Kind::Scheme => "пакет ставится не из реестра по https",
            Kind::Git => "пакет ставится из git/хостинга кода",
            Kind::Local => "локальный источник пакета вне репозитория",
            Kind::Ambiguous => "источник пакета не разобран однозначно",
        };
        format!("lockfile: {what} — {detail}")
    }
}

/// Запрещённый источник: класс и чем он плох.
pub type Bad = (Kind, String);

fn ambiguous(detail: impl Into<String>) -> Option<Bad> {
    Some((Kind::Ambiguous, detail.into()))
}

fn has_control(s: &str) -> bool {
    s.bytes().any(|b| b < 0x20 || b == 0x7f)
}

/// Выходит ли `path`, отсчитанный от `dir`, выше корня репозитория.
fn escapes_root(dir: &str, path: &str) -> bool {
    let mut depth = 0usize;
    for part in dir.split('/').chain(path.split('/')) {
        match part {
            "" | "." => {}
            ".." if depth == 0 => return !dir.starts_with('/'),
            ".." => depth -= 1,
            _ => depth += 1,
        }
    }
    false
}

/// Класс значения; None — не источник или разрешённый источник.
pub fn classify(value: &str, allowed: &HashSet<String>, lock_dir: &str) -> Option<Bad> {
    if has_control(value) {
        return ambiguous("управляющий символ в значении");
    }
    let named = NAME_AT.captures(value).and_then(|c| c.get(1)).map(|m| m.as_str());
    for spec in [Some(value), named].into_iter().flatten() {
        if let Some(verdict) = classify_spec(spec, allowed, lock_dir) {
            return verdict;
        }
    }
    // Менеджер и этот разбор могут прочесть такое значение по-разному.
    if URL_ANYWHERE.is_match(value) {
        return ambiguous("URL не в начале значения");
    }
    None
}

/// Класс спецификации; внешний None — строка с неё не начинается.
fn classify_spec(s: &str, allowed: &HashSet<String>, lock_dir: &str) -> Option<Option<Bad>> {
    // SCP раньше URL: `git@host:x#https://registry…` — это git.
    // Путь может начинаться с цифры: для менеджера `git@host:22/x` — путь, а не порт.
    let scp_path = SCP.find(s).and_then(|m| s[m.end()..].chars().next());
    if scp_path.is_some_and(|c| !js_is_whitespace(c)) {
        return Some(Some((Kind::Git, "git@host:path".into())));
    }
    if let Some(scheme) = URL_START.find(s) {
        return Some(classify_url(s, &s[scheme.end()..], allowed));
    }
    let proto = PROTO.captures(s)?.get(1)?;
    let (path, proto) = (s.get(proto.end() + 1..).unwrap_or(""), proto.as_str().to_lowercase());
    Some(match proto.as_str() {
        "https" | "http" | "ssh" => ambiguous(format!("{proto}: без //")),
        "file" | "link" | "portal" => {
            if path.is_empty() || path.contains('%') {
                ambiguous(format!("{proto}: {}", if path.is_empty() { "(пусто)" } else { path }))
            } else if path.starts_with(['/', '~']) || escapes_root(lock_dir, path) {
                Some((Kind::Local, format!("{proto}:{path}")))
            } else {
                None
            }
        }
        _ => Some((Kind::Git, format!("{proto}:"))),
    })
}

fn classify_url(url: &str, after_scheme: &str, allowed: &HashSet<String>) -> Option<Bad> {
    if url.contains('%') {
        return ambiguous("%-escape в URL");
    }
    if after_scheme.split(['/', '?', '#']).next().is_some_and(|authority| authority.contains('@')) {
        return ambiguous("userinfo (@) в адресе");
    }
    let Ok(u) = Url::parse(url) else { return ambiguous("URL не парсится") };
    let host = u.host_str().unwrap_or("").to_lowercase();
    let host = host.strip_prefix('[').unwrap_or(&host);
    let host = host.strip_suffix(']').unwrap_or(host);
    if host.is_empty() {
        return ambiguous("URL без хоста");
    }
    if let Some(port) = u.port() {
        return ambiguous(format!("порт в адресе — {host}:{port}"));
    }
    match (u.scheme(), allowed.contains(host)) {
        ("https", true) => None,
        ("http", true) => Some((Kind::Http, host.into())),
        ("https" | "http", false) => Some((Kind::Foreign, host.into())),
        (scheme, _) => Some((Kind::Scheme, format!("{scheme}://{host}"))),
    }
}

/// Классы значений добавленной строки; кавычка без пары — отдельный случай на всю строку.
fn classify_line(text: &str, allowed: &HashSet<String>, lock_dir: &str) -> Vec<Bad> {
    let (tokens, unpaired) = tokenize(text);
    if unpaired && SPEC_HINT.is_match(text) {
        return ambiguous("кавычка без пары").into_iter().collect();
    }
    let verdict = |t: Token| {
        // Слэш в источнике — находка, даже если декодированный хост разрешён.
        if t.raw.contains('\\') && t.raw.contains([':', '/', '@']) {
            return ambiguous("обратный слэш в значении");
        }
        let Some(value) = t.value else { return ambiguous("строка не декодируется") };
        if has_control(&t.raw) {
            return ambiguous("управляющий символ в значении");
        }
        classify(&value, allowed, lock_dir)
    };
    tokens.into_iter().filter_map(verdict).collect()
}

/// Запись `"funding"` в package-lock: ссылки на донаты, npm по ним ничего не ставит. Пропускаются
/// только строки той формы, которую пишет npm; `"url": …, "resolved": …` в одной строке
/// проверяется целиком, а чужой ключ внутри записи снимает режим.
#[derive(Default)]
struct Funding {
    depth: usize,
}

impl Funding {
    fn skips(&mut self, text: &str) -> bool {
        if self.depth == 0 {
            self.depth = usize::from(FUNDING_OPEN.is_match(text));
            return self.depth > 0 || FUNDING_ONE.is_match(text);
        }
        if !FUNDING_INSIDE.is_match(text) {
            self.depth = 0;
            return false;
        }
        if BRACKET_OPEN.is_match(text) {
            self.depth += 1;
        } else if BRACKET_CLOSE.is_match(text) {
            self.depth -= 1;
        }
        true
    }
}

/// Находки по добавленным строкам lockfile npm, yarn и pnpm. `registries` — хосты сверх встроенных.
pub fn scan(sections: &[(String, String)], registries: &[String]) -> Vec<Value> {
    let mut hosts: Vec<String> = DEFAULT_REGISTRIES.iter().map(|h| h.to_string()).collect();
    for host in registries.iter().map(|h| h.to_lowercase()) {
        if !hosts.contains(&host) {
            hosts.push(host);
        }
    }
    let allowed: HashSet<String> = hosts.iter().cloned().collect();
    let hosts = hosts.join(", ");
    let mut findings = Vec::new();
    let mut seen: HashSet<(&str, Kind, String)> = HashSet::new();

    for (path, section) in sections {
        let (dir, name) = path.rsplit_once('/').unwrap_or((".", path));
        if !LOCKFILES.iter().any(|f| f.eq_ignore_ascii_case(name)) {
            continue;
        }
        // У файла в корне диска каталог — сам корень.
        let dir = if dir.is_empty() { "/" } else { dir };
        let is_npm = name.eq_ignore_ascii_case(LOCKFILES[0]);
        let mut next = 0u64;
        let mut funding = Funding::default();
        for raw in section.split('\n') {
            if let Some(h) = HUNK.captures(raw) {
                next = h[1].parse().unwrap_or(u64::MAX);
                funding = Funding::default();
                continue;
            }
            if next == 0 || raw.starts_with(['-', '\\']) {
                continue;
            }
            let line = next;
            next = next.saturating_add(1);
            // Первый символ — знак диффа.
            let mut chars = raw.chars();
            let added = chars.next() == Some('+');
            let text = chars.as_str();
            if (is_npm && funding.skips(text)) || !added {
                continue;
            }
            for (kind, detail) in classify_line(text, &allowed, dir) {
                if !seen.insert((path, kind, detail.clone())) {
                    continue;
                }
                let sample = js_slice_utf16(&text.replace('`', "'"), 200);
                findings.push(json!({
                    "file": path,
                    "line": line,
                    "severity": "major",
                    "confidence": 1,
                    "title": kind.title(&detail),
                    "body": format!(
                        "Добавленная строка lockfile: `{sample}`. Разрешены https-источники \
                         на {hosts} (дополнить — env REVIEW_LOCKFILE_REGISTRIES). Lockfile не ревьюится \
                         моделями, смена источника в нём подменяет зависимость без правки package.json: проверьте, \
                         откуда и зачем этот пакет, или пересоберите lockfile из официального реестра."
                    ),
                    "model": "lockfile-registry",
                    "prescan": true,
                    "ruleId": RULE,
                    "prescanBlock": true,
                }));
                if findings.len() >= MAX_FINDINGS {
                    return findings;
                }
            }
        }
    }
    findings
}

/// То же по целому диффу.
pub fn scan_diff(diff: &str, registries: &[String]) -> Vec<Value> {
    scan(&extract_file_diff_sections(diff).into_iter().collect::<Vec<_>>(), registries)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn titles(file: &str, body: &str) -> Vec<String> {
        let diff = format!("diff --git a/{file} b/{file}\n--- a/{file}\n+++ b/{file}\n@@ -1 +1,9 @@\n{body}");
        scan_diff(&diff, &[]).iter().map(|f| f["title"].as_str().unwrap().to_string()).collect()
    }

    #[test]
    fn quotes_close_like_in_js() {
        let raws = |line: &str| {
            let (tokens, unpaired) = tokenize(line);
            (tokens.into_iter().map(|t| t.raw).collect::<Vec<_>>(), unpaired)
        };
        assert_eq!(raws(r#""a\"b": 'c''d'"#), (vec![r#"a\"b"#.into(), ":".into(), "c''d".into()], false));
        // Чётный хвост кавычек: пара внутри строки не закрывает, если закрыть больше нечем — закрывает.
        assert_eq!(raws("'a'' b"), (vec!["a".into(), "b".into()], true));
        assert_eq!(raws(r#""a\"#), (vec![r"a\".into()], true));
    }

    #[test]
    fn hostile_line_is_linear() {
        // JS-копия на такой строке квадратична.
        let line = format!("+\"resolved\": \"{}", r#"\""#.repeat(1_000_000));
        let started = std::time::Instant::now();
        titles("package-lock.json", &line);
        assert!(started.elapsed().as_secs() < 20, "{:?}", started.elapsed());
    }

    #[test]
    fn hostile_header_and_symbols_do_not_panic() {
        let found = titles(
            "yarn.lock",
            "@@ -1 +99999999999999999999999 @@\n+x \"https://evil.example/a\"\n+😀\n+\n\n@@ -1 +18446744073709551615 @@\n+git@é.x:я",
        );
        assert_eq!(found, ["lockfile: пакет ставится не из разрешённого реестра — evil.example"]);
    }

    #[test]
    fn scp_path_may_start_with_a_digit() {
        let git = ["lockfile: пакет ставится из git/хостинга кода — git@host:path"];
        assert_eq!(titles("package-lock.json", "+\"version\": \"git@evil.example:123/evil.git\","), git);
        assert_eq!(titles("yarn.lock", "+\"x@git@evil.example:1\":"), git);
        assert!(titles("yarn.lock", "+left-pad@1.3.0:\n+\"left-pad@npm:1.3.0\":").is_empty());
    }

    #[test]
    fn local_paths_stay_inside_the_repository() {
        assert!(!escapes_root("app", "../packages/a"));
        assert!(escapes_root("app", "../../a"));
        assert!(escapes_root(".", "../a/.."));
        assert!(!escapes_root("a/b", "./c/../../../x"));
    }
}
