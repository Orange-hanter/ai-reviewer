//! Пиктограммы вместо платформенных эмодзи в PR-комментариях (`REVIEW_ICON_BASE_URL`) —
//! порт `lib/icons.mjs`.
//!
//! Подмена делается на границе публикации, а не в рендере: одна функция над готовым
//! Markdown, которая трогает только видимый текст:
//!   - HTML-комментарии пропускаются — в них маркеры и машинный футер `<ns>-data:{json}`,
//!     вставка `<img src="…">` внутрь JSON сломала бы carry-over находок;
//!   - код (fenced-блоки, включая ```suggestion, и инлайн-код) пропускается — там текст
//!     должен остаться буквальным.
//!
//! Эмодзи остаётся в `alt`. Логи, dry-run и Telegram по-прежнему печатают эмодзи:
//! обёртка `withIcons` (JS) ставится только на github-клиент пайплайна.
//!
//! Регулярки JS (`PROTECTED_RE` с обратной ссылкой `\1`, `^`/`$` в режиме `m`) повторены
//! ручным сканером: крейт regex не умеет обратных ссылок.
//! Границы строк — как у JS-`m`: `\n`, `\r`, U+2028, U+2029.

use crate::findings::js_is_whitespace;

/// Эмодзи → имя файла в наборе (`.github/icons/` — источник правды), `ICON_FILES`.
pub const ICON_FILES: [(&str, &str); 11] = [
    ("🤖", "bot"),
    ("⛔", "gate-blocked"),
    ("✅", "gate-open"),
    ("🔴", "sev-critical"),
    ("🟠", "sev-major"),
    ("🟡", "sev-minor"),
    ("🔵", "sev-nit"),
    ("🔄", "delta"),
    ("🔎", "verifier"),
    ("⚖\u{FE0F}", "jury"),
    ("🔧", "prescan"),
];

/// Высота в заголовке Markdown и в обычной строке — как в `.github/icons/README.md`.
const HEIGHT_HEADING: u32 = 20;
const HEIGHT_TEXT: u32 = 16;

/// Терминатор строки для `^`/`$`/`.` в JS.
fn is_lt(c: char) -> bool {
    matches!(c, '\n' | '\r' | '\u{2028}' | '\u{2029}')
}

/// Файл набора для эмодзи: `(alt, file)`; `⚖` без FE0F — тот же знак, что `⚖️`.
fn icon_file(c: char) -> Option<(&'static str, &'static str)> {
    ICON_FILES.iter().find(|(e, _)| e.starts_with(c)).copied()
}

/// `/^\s*(?:>\s*)*#{1,6}\s/` на одной строке.
fn is_heading(line: &str) -> bool {
    let mut it = line.chars().peekable();
    while it.peek().is_some_and(|c| js_is_whitespace(*c) || *c == '>') {
        it.next();
    }
    let mut hashes = 0;
    while it.peek() == Some(&'#') {
        it.next();
        hashes += 1;
    }
    (1..=6).contains(&hashes) && it.next().is_some_and(js_is_whitespace)
}

/// Замена эмодзи в одной строке (строка без терминаторов).
fn iconize_line(line: &str, base: &str, out: &mut String) {
    if !line.chars().any(|c| icon_file(c).is_some()) {
        out.push_str(line);
        return;
    }
    let height = if is_heading(line) { HEIGHT_HEADING } else { HEIGHT_TEXT };
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        match icon_file(c) {
            Some((alt, file)) => {
                if c == '⚖' && chars.peek() == Some(&'\u{FE0F}') {
                    chars.next();
                }
                out.push_str(&format!(r#"<img src="{base}/{file}.svg" alt="{alt}" height="{height}">"#));
            }
            None => out.push(c),
        }
    }
}

/// `iconizeText`: `text.replace(/^.*$/gm, …)` — построчно, терминаторы как есть.
fn iconize_text(text: &str, base: &str, out: &mut String) {
    let mut start = 0;
    for (i, c) in text.char_indices() {
        if is_lt(c) {
            iconize_line(&text[start..i], base, out);
            out.push(c);
            start = i + c.len_utf8();
        }
    }
    iconize_line(&text[start..], base, out);
}

/// `^` в режиме `m`: начало текста или позиция после терминатора.
fn at_line_start(s: &str, i: usize) -> bool {
    i == 0 || s[..i].chars().next_back().is_some_and(is_lt)
}

/// `$` в режиме `m`: конец текста или позиция перед терминатором.
fn at_line_end(s: &str, i: usize) -> bool {
    s[i..].chars().next().is_none_or(is_lt)
}

/// `^ {0,3}<ограда>[ \t]*$` в начале строки `p`: длина ограды из символов `fc` и конец совпадения.
fn closing_fence_at(s: &str, p: usize, fc: char) -> Option<(usize, usize)> {
    let rest = &s[p..];
    let line = rest.trim_start_matches(' ');
    if rest.len() - line.len() > 3 {
        return None;
    }
    let after = line.trim_start_matches(fc);
    let end = s.len() - after.trim_start_matches([' ', '\t']).len();
    at_line_end(s, end).then_some((line.len() - after.len(), end))
}

/// Альтернатива 2 `PROTECTED_RE`: fenced-блок, начинающийся ровно в `i`.
/// `` `{3,} `` жадный с возвратом: сперва самая длинная ограда, потом короче (остаток
/// уходит в `[^\n]*` строки-открытия) — как перебор движка JS.
fn fenced_at(s: &str, i: usize) -> Option<usize> {
    if !at_line_start(s, i) {
        return None;
    }
    let rest = &s[i..];
    let spaces = rest.len() - rest.trim_start_matches(' ').len();
    if spaces > 3 {
        return None;
    }
    let after_spaces = &rest[spaces..];
    let fc = after_spaces.chars().next().filter(|c| *c == '`' || *c == '~')?;
    let run = after_spaces.len() - after_spaces.trim_start_matches(fc).len();
    if run < 3 {
        return None;
    }
    let fence_start = i + spaces;
    // `[^\n]*\n` — до первого `\n` (не любого терминатора).
    let body_start = s[fence_start..].find('\n')? + fence_start + 1;
    // Перебор JS берёт самую длинную из подходящих оград, а для неё — первую закрывающую строку.
    let mut best: Option<(usize, usize)> = None;
    let mut p = body_start;
    loop {
        if let Some((n, end)) = closing_fence_at(s, p, fc) {
            if n == run {
                return Some(end);
            }
            if (3..run).contains(&n) && best.is_none_or(|(longest, _)| n > longest) {
                best = Some((n, end));
            }
        }
        match s[p..].char_indices().find(|(_, c)| is_lt(*c)) {
            Some((k, c)) => p += k + c.len_utf8(),
            None => return best.map(|(_, end)| end),
        }
    }
}

/// `PROTECTED_RE` в позиции `i`: конец защищённого участка или `None`.
fn protected_at(s: &str, i: usize) -> Option<usize> {
    let rest = &s[i..];
    // `<!--[\s\S]*?-->`
    if let Some(body) = rest.strip_prefix("<!--") {
        if let Some(k) = body.find("-->") {
            return Some(i + 4 + k + 3);
        }
    }
    if let Some(end) = fenced_at(s, i) {
        return Some(end);
    }
    // `` `[^`\n]+` ``
    if let Some(inner) = rest.strip_prefix('`') {
        let len = inner.find(['`', '\n']).filter(|k| *k > 0)?;
        if inner[len..].starts_with('`') {
            return Some(i + 1 + len + 1);
        }
    }
    None
}

/// Заменяет известные эмодзи видимого текста на `<img>` с базой `base_url`
/// (`iconize`, `lib/icons.mjs`). Пустая база — текст без изменений.
pub fn iconize(markdown: &str, base_url: &str) -> String {
    let base = crate::findings::js_trim(base_url).trim_end_matches('/');
    if base.is_empty() || markdown.is_empty() {
        return markdown.to_string();
    }
    let mut out = String::with_capacity(markdown.len());
    let mut last = 0;
    let mut i = 0;
    while i < markdown.len() {
        if let Some(end) = protected_at(markdown, i) {
            iconize_text(&markdown[last..i], base, &mut out);
            out.push_str(&markdown[i..end]);
            last = end;
            i = end;
        } else {
            i += markdown[i..].chars().next().map_or(1, char::len_utf8);
        }
    }
    iconize_text(&markdown[last..], base, &mut out);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const BASE: &str = "https://x/icons/";

    #[test]
    fn heading_and_text_have_different_heights() {
        assert_eq!(
            iconize("> ## 🤖 t\n⚖ a", BASE),
            "> ## <img src=\"https://x/icons/bot.svg\" alt=\"🤖\" height=\"20\"> t\n\
             <img src=\"https://x/icons/jury.svg\" alt=\"⚖\u{FE0F}\" height=\"16\"> a"
        );
    }

    #[test]
    fn comments_and_code_are_untouched() {
        for s in ["<!-- ns-data:{\"t\":\"🔴\"} -->", "```suggestion\n🔴\n```", "`🔴`", "~~~~\n🔴\n~~~\n~~~~"] {
            assert_eq!(iconize(s, BASE), s);
        }
        // Незакрытая ограда — обычный текст.
        assert!(iconize("```\n🔴", BASE).contains("<img"));
    }

    #[test]
    fn empty_base_is_a_no_op() {
        assert_eq!(iconize("🔴", "  "), "🔴");
    }
}
