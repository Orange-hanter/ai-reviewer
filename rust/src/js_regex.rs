//! Регулярные выражения в диалекте JS (крейт `regress`): lookaround, обратные ссылки, ASCII-классы
//! `\w`/`\b`/`\d` и регистр — как у `RegExp`. Для правил, перенесённых из JS дословно, и для
//! паттернов, которые пишет потребитель. Движок с возвратами, без линейной гарантии: на вход,
//! где это важно, — крейт `regex`.

use regress::{Match, Regex};

#[derive(Debug, Clone)]
pub struct JsRegex(Regex);

impl JsRegex {
    /// `new RegExp(source, flags)`; None — источник не компилируется.
    pub fn parse(source: &str, flags: &str) -> Option<Self> {
        Regex::with_flags(source, flags).ok().map(JsRegex)
    }

    /// Выражение из кода движка.
    pub fn new(source: &str, flags: &str) -> Self {
        Self::parse(source, flags).unwrap_or_else(|| panic!("регекс не компилируется: {source}"))
    }

    pub fn is_match(&self, text: &str) -> bool {
        self.0.find(text).is_some()
    }

    /// Группа `n` первого совпадения; None — нет совпадения или группа не участвовала.
    pub fn capture<'t>(&self, text: &'t str, n: usize) -> Option<&'t str> {
        self.0.find(text)?.group(n).map(|r| &text[r])
    }

    /// Число совпадений и текст первого, как `text.match(re)` с флагом `g`.
    pub fn count<'t>(&self, text: &'t str) -> (usize, Option<&'t str>) {
        let mut found = self.0.find_iter(text).map(|m| &text[m.range()]);
        let first = found.next();
        (first.map_or(0, |_| 1 + found.count()), first)
    }

    /// `text.replace(re, '')` с флагом `g`; `each` получает группы совпадения, начиная с первой.
    pub fn remove_all(&self, text: &str, mut each: impl FnMut(Vec<Option<String>>)) -> String {
        let mut out = String::with_capacity(text.len());
        let mut last = 0;
        for m in self.0.find_iter(text) {
            let m: Match = m;
            each(m.groups().skip(1).map(|g| g.map(|r| text[r].to_string())).collect());
            out.push_str(&text[last..m.start()]);
            last = m.end();
        }
        out.push_str(&text[last..]);
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dialect_is_js() {
        // \b и \w — ASCII: между кириллицей и латиницей граница есть.
        assert!(JsRegex::new(r"\bfile\b", "i").is_match("файлFILE"));
        assert!(!JsRegex::new(r"^\w+$", "").is_match("файл"));
        // \s включает BOM, `i` сворачивает кириллицу.
        assert!(JsRegex::new(r"^\s$", "").is_match("\u{FEFF}"));
        assert!(JsRegex::new("нет ТЕСТА", "i").is_match("Нет теста"));
        assert!(JsRegex::parse("(", "i").is_none());
    }

    #[test]
    fn remove_all_reports_groups() {
        let mut seen = Vec::new();
        let rest = JsRegex::new(r"(a)(x)?;", "g").remove_all("a;ba;c", |g| seen.push(g));
        assert_eq!(rest, "bc");
        assert_eq!(seen, vec![vec![Some("a".to_string()), None]; 2]);
    }
}
