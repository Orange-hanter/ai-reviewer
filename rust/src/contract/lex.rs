//! Лексер для сравнения объявлений (BLV-014): отделяет комментарии от кода.
//!
//! Текст диффа пишет автор PR, а результат решает, увидит ли verifier находку, поэтому ошибка
//! разбора допустима только в одну сторону. Комментарий вырезается, лишь когда его начало
//! однозначно; иначе он остаётся в тексте и сравнивается как код. Файл, где границы литералов не
//! определить (незакрытый шаблон, непарные скобки, `/` — то ли деление, то ли регулярка со
//! скобкой или кавычкой), не разбирается вовсе — `None`.
//!
//! JSX. Текст элемента от кода без грамматики не отличить, поэтому держится одно правило: выйти из
//! текста в код можно только через `{` или `<`. Пока внутри объявления встречалось начало тега,
//! кусок, принятый за литерал или комментарий и содержащий `{` или `<`, — отказ: он мог начаться в
//! тексте, а кончиться в коде. Сырых `{` и `}` в тексте быть не может, так что тег вне фигурных
//! скобок — тоже отказ, а внутри них граница объявления надёжна.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lang {
    /// `.ts`, `.mjs` и подобные: JSX в них быть не может.
    Ts,
    /// `.tsx`, `.jsx`, `.js`: возможен текст JSX, где `/*`, `//` и кавычки ничего не значат.
    Jsx,
    Py,
}

impl Lang {
    pub fn of(path: &str) -> Lang {
        let p = path.to_lowercase();
        if p.ends_with(".py") || p.ends_with(".pyi") {
            Lang::Py
        } else if p.ends_with(".tsx") || p.ends_with(".jsx") || p.ends_with(".js") {
            Lang::Jsx
        } else {
            Lang::Ts
        }
    }
}

pub struct Lexed {
    /// Код без комментариев. Содержимое литералов сохранено, но всё, кроме букв и цифр, сдвинуто
    /// в область частного использования: скобка, пробел и перевод строки в литерале не
    /// принимаются за код и не нормализуются.
    pub text: String,
    /// Для каждой строки `text`: начинается ли она вне скобок.
    pub top: Vec<bool>,
}

const MAX_NESTING: usize = 32;

pub fn is_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_' || c == '$'
}

fn literal(c: char) -> char {
    if c.is_ascii() && !is_word(c) {
        char::from_u32(0xE000 + c as u32).unwrap_or(c)
    } else {
        c
    }
}

/// Конец однострочного литерала (позиция за кавычкой); `Err` — кавычка не закрыта до конца строки.
fn string_end(c: &[char], start: usize) -> Result<usize, usize> {
    let mut i = start + 1;
    while i < c.len() && c[i] != '\n' {
        if c[i] == '\\' {
            i += 2;
            continue;
        }
        if c[i] == c[start] {
            return Ok(i + 1);
        }
        i += 1;
    }
    Err(i.min(c.len()))
}

/// Дальше этого `/` не ищем конец регулярки: каждый `/` просматривает остаток строки, и на длинной
/// строке (минифицированный файл) время росло бы квадратично.
const MAX_SLASH_LINE: usize = 5_000;

enum Slash {
    /// Регулярка, конец — за флагами не следим.
    Regex(usize),
    Division,
    /// Может быть и тем и другим, но на границы литералов и скобок это не влияет.
    Unsure,
}

/// Что открывает `/` в `c[start]`; `before` — предшествующий код с конца. `None` — неясно, и от
/// ответа зависит разбор остатка строки.
fn slash(before: impl Iterator<Item = char>, c: &[char], start: usize) -> Option<Slash> {
    let mut before = before.skip_while(|ch| ch.is_whitespace()).peekable();
    let prev = before.peek().copied();
    let regex_expected = match prev {
        None => Some(true),
        Some(ch) if is_word(ch) => {
            let mut word: Vec<char> = Vec::new();
            while let Some(w) = before.next_if(|&w| is_word(w)) {
                word.push(w);
            }
            let word: String = word.iter().rev().collect();
            let mut owner = before.skip_while(|ch| ch.is_whitespace());
            let owner = (owner.next(), owner.next());
            match (word.as_str(), owner.0) {
                // `...typeof /x/`, `1. in /x/` — точка не от обращения к свойству; простое имя после
                // неё всё равно кончает выражение, а о ключевом слове судить не берёмся
                (_, Some('.')) if owner.1.is_none_or(|ch| ch == '.' || ch.is_ascii_digit()) => None,
                // `x.return`, `x . return`, `#return` — свойство, а не ключевое слово
                (_, Some('.' | '#')) => Some(false),
                // перед словом — оставленный комментарий или литерал
                (_, Some('\u{E000}'..='\u{E07F}')) => None,
                (
                    "return" | "typeof" | "case" | "delete" | "void" | "throw" | "else" | "default" | "extends"
                    | "instanceof" | "new" | "in",
                    _,
                ) => Some(true),
                // зарезервированы, но выражение могут и заканчивать, и нет
                (
                    "do" | "of" | "yield" | "await" | "async" | "if" | "while" | "for" | "with" | "function" | "class"
                    | "const" | "let" | "var" | "import" | "export" | "from" | "as" | "is" | "satisfies" | "keyof"
                    | "get" | "set" | "static" | "switch" | "try" | "finally" | "catch" | "break" | "continue"
                    | "debugger" | "enum" | "interface" | "type" | "infer" | "readonly" | "unique" | "asserts",
                    _,
                ) => None,
                _ => Some(false),
            }
        }
        Some('>') => {
            before.next();
            if before.peek() == Some(&'=') { Some(true) } else { None }
        }
        Some(']') => Some(false),
        Some(ch) if "(,=:[&|?{;~^".contains(ch) => Some(true),
        // `)`, `}`, `++`, `--`, `!` после выражения, конец литерала
        _ => None,
    };
    if regex_expected == Some(false) {
        return Some(Slash::Division);
    }
    let mut class = false;
    let mut i = start + 1;
    while i < c.len() && c[i] != '\n' {
        match c[i] {
            '\\' => i += 1,
            '[' => class = true,
            ']' => class = false,
            '/' if !class => break,
            _ => {}
        }
        i += 1;
    }
    let closed = c.get(i) == Some(&'/');
    if regex_expected == Some(true) {
        return closed.then_some(Slash::Regex(i + 1));
    }
    // Граница класса сама под вопросом, поэтому смотрим весь остаток строки, где есть ещё `/`.
    let rest = c[start + 1..].split(|&ch| ch == '\n').next().unwrap_or(&[]);
    let Some(last) = rest.iter().rposition(|&ch| ch == '/') else {
        return Some(Slash::Division);
    };
    if rest[..last].iter().any(|ch| "()[]{}'\"`\\".contains(*ch)) {
        return None;
    }
    // `/a/*1` и `/a//1 + `…`: начало комментария или шаблона здесь мнимое, а конец — в других строках.
    if rest.contains(&'`') || rest.windows(2).any(|w| w == ['/', '*']) {
        return None;
    }
    Some(Slash::Unsure)
}

/// `/` из `</p>` или `<br />`. То же начало бывает у регулярки (`a </b>}/`), поэтому кусок до
/// следующего `/` в строке не должен содержать ни непарных скобок, ни кавычек.
fn jsx_tag_slash(c: &[char], i: usize) -> bool {
    if !(c.get(i + 1) == Some(&'>') || (i > 0 && c[i - 1] == '<')) {
        return false;
    }
    let rest = c[i + 1..].split(|&ch| ch == '\n').next().unwrap_or(&[]);
    match rest.iter().position(|&ch| ch == '/') {
        Some(end) => balanced(&rest[..end]) && !rest[..end].iter().any(|ch| "'\"`\\".contains(*ch)),
        None => true,
    }
}

/// Конец шаблонной строки вместе со вложенными `${…}`; `None` — границу не определить.
fn template_end(c: &[char], start: usize, nesting: usize, lang: Lang) -> Option<usize> {
    if nesting > MAX_NESTING {
        return None;
    }
    let mut i = start + 1;
    while i < c.len() {
        match c[i] {
            '\\' => i += 2,
            '`' => return Some(i + 1),
            '$' if c.get(i + 1) == Some(&'{') => {
                i += 2;
                let expr = i;
                let mut depth = 1;
                while depth > 0 {
                    match *c.get(i)? {
                        '{' => depth += 1,
                        '}' => depth -= 1,
                        '`' => {
                            i = template_end(c, i, nesting + 1, lang)?;
                            continue;
                        }
                        '\'' | '"' => {
                            i = string_end(c, i).ok()?;
                            continue;
                        }
                        // тег внутри `${…}`: дальше возможен текст JSX, где кавычки ничего не значат
                        '<' if lang == Lang::Jsx => return None,
                        '/' if matches!(c.get(i + 1), Some('/' | '*')) => return None,
                        '/' => match slash(c[expr..i].iter().rev().copied(), c, i)? {
                            Slash::Regex(end) => {
                                i = end;
                                continue;
                            }
                            Slash::Division => {}
                            Slash::Unsure => return None,
                        },
                        _ => {}
                    }
                    i += 1;
                }
            }
            _ => i += 1,
        }
    }
    None
}

/// Конец строки Python; `None` — границу не определить. В f- и t-строке поля `{…}` разбираются
/// отдельно: с 3.12 внутри них допустимы те же кавычки.
fn py_string_end(c: &[char], start: usize, nesting: usize) -> Option<usize> {
    if nesting > MAX_NESTING {
        return None;
    }
    let q = c[start];
    let from = c[..start].iter().rposition(|&p| !is_word(p)).map_or(0, |k| k + 1);
    let prefix: String = c[from..start].iter().collect::<String>().to_lowercase();
    let fields = match prefix.as_str() {
        "f" | "t" | "fr" | "rf" | "tr" | "rt" => true,
        // слово вплотную к кавычке — `return"x"`, `in"x"`
        "" | "r" | "b" | "u" | "br" | "rb" | "return" | "in" | "not" | "and" | "or" | "is" | "if" | "else" | "yield"
        | "await" | "case" | "import" | "print" | "assert" | "raise" | "del" | "for" | "while" | "lambda" => false,
        _ => return None,
    };
    let len = if c.get(start + 1) == Some(&q) && c.get(start + 2) == Some(&q) { 3 } else { 1 };
    let mut i = start + len;
    loop {
        let ch = *c.get(i)?;
        if ch == q && (len == 1 || c.get(i..i + 3) == Some(&[q; 3])) {
            return Some(i + len);
        }
        match ch {
            '\n' if len == 1 => return None,
            '\\' if fields && c.get(i + 1) == Some(&'{') => return None,
            '\\' => i += 2,
            '{' if fields && c.get(i + 1) == Some(&'{') => i += 2,
            '{' if fields => {
                i += 1;
                let mut depth = 1;
                while depth > 0 {
                    match *c.get(i)? {
                        '{' => depth += 1,
                        '}' => depth -= 1,
                        '#' | '\\' => return None,
                        '\n' if len == 1 => return None,
                        '"' | '\'' => {
                            i = py_string_end(c, i, nesting + 1)?;
                            continue;
                        }
                        _ => {}
                    }
                    i += 1;
                }
            }
            _ => i += 1,
        }
    }
}

/// Скобки внутри куска парны: если он на деле не литерал, счёт глубины не собьётся.
fn balanced(part: &[char]) -> bool {
    let mut depth = 0i64;
    for ch in part {
        match ch {
            '(' | '[' | '{' => depth += 1,
            ')' | ']' | '}' => depth -= 1,
            _ => {}
        }
        if depth < 0 {
            return false;
        }
    }
    depth == 0
}

/// Может ли `<` открыть тег; `before` — предшествующий код с конца. Вплотную после имени это
/// сравнение или аргументы типа.
fn opens_tag(before: impl Iterator<Item = char>) -> bool {
    let word: Vec<char> = before.take_while(|&ch| is_word(ch)).take(12).collect();
    let word: String = word.iter().rev().collect();
    matches!(
        word.as_str(),
        "" | "return" | "default" | "case" | "else" | "yield" | "await" | "do" | "in" | "of" | "typeof" | "void" | "delete"
            | "throw" | "new" | "extends" | "instanceof"
    )
}

struct Out {
    text: String,
    top: Vec<bool>,
    /// Открытые скобки.
    open: Vec<char>,
    /// После начала объявления был `<`, который мог открыть тег: дальше возможен текст JSX.
    jsx: bool,
    /// В этой строке был `/`, о котором неясно, деление это или регулярка.
    doubt: bool,
}

impl Out {
    /// `None` — скобки непарны.
    fn code(&mut self, ch: char) -> Option<()> {
        match ch {
            '(' | '[' | '{' => self.open.push(ch),
            ')' => self.open.pop().filter(|&o| o == '(').map(drop)?,
            ']' => self.open.pop().filter(|&o| o == '[').map(drop)?,
            '}' => self.open.pop().filter(|&o| o == '{').map(drop)?,
            _ => {}
        }
        self.text.push(ch);
        if ch == '\n' {
            self.top.push(self.open.is_empty());
            self.doubt = false;
            self.jsx = self.jsx && !self.open.is_empty();
        }
        Some(())
    }

    fn literal(&mut self, part: &[char]) {
        self.text.extend(part.iter().map(|&ch| literal(ch)));
    }
}

pub fn lex(text: &str, lang: Lang) -> Option<Lexed> {
    let c: Vec<char> = text.replace("\r\n", "\n").chars().collect();
    // Для языка это конец строки (и комментария), для диффа — обычный символ.
    if c.iter().any(|ch| matches!(ch, '\r' | '\u{2028}' | '\u{2029}' | '\u{c}')) {
        return None;
    }
    let mut out = Out { text: String::new(), top: vec![true], open: Vec::new(), jsx: false, doubt: false };
    let line_end = |from: usize| c[from..].iter().position(|&ch| ch == '\n').map_or(c.len(), |n| from + n);
    let mut i = 0;
    while i < c.len() {
        let ch = c[i];
        let next = c.get(i + 1).copied();
        // Перенос инструкции Python: дальше та же логическая строка.
        if lang == Lang::Py && ch == '\\' && next == Some('\n') {
            // В отступе склейка дала бы другую глубину блока, чем видит Python.
            if out.text.rsplit('\n').next().is_none_or(|line| line.trim().is_empty()) {
                return None;
            }
            out.text.push(' ');
            i += 2;
            continue;
        }
        let comment = match (lang, ch, next) {
            (Lang::Py, '#', _) => Some(line_end(i)),
            (Lang::Py, ..) => None,
            (_, '/', Some('/')) => Some(line_end(i)),
            (_, '/', Some('*')) => {
                let body = c.get(i + 2..)?;
                Some(i + 4 + body.windows(2).position(|w| w == ['*', '/'])?)
            }
            _ => None,
        };
        if let Some(end) = comment {
            // `{` из текста JSX выводит в код, поэтому `{/* … */}` — всегда комментарий
            let in_text = out.jsx && !out.text.trim_end().ends_with('{');
            if in_text && c[i..end].iter().any(|ch| matches!(ch, '{' | '<')) {
                return None;
            }
            if !in_text && !out.doubt {
                // Перевод строки внутри `/* */` кончает инструкцию так же, как обычный.
                if c[i..end].contains(&'\n') {
                    out.code('\n')?;
                } else {
                    out.text.push(' ');
                }
            } else {
                // Вне скобок по концу строки решается, кончилось ли объявление, а `// …` его скрыл бы.
                if out.open.is_empty() || !balanced(&c[i..end]) {
                    return None;
                }
                out.literal(&c[i..end]);
            }
            i = end;
            continue;
        }
        let end = match ch {
            '"' | '\'' if lang == Lang::Py => Some(py_string_end(&c, i, 0)?),
            '"' | '\'' => Some(string_end(&c, i).ok()?),
            '`' if lang != Lang::Py => {
                if out.doubt {
                    return None;
                }
                Some(template_end(&c, i, 0, lang)?)
            }
            '/' if lang != Lang::Py => {
                if c.len() - i > MAX_SLASH_LINE && !c[i..i + MAX_SLASH_LINE].contains(&'\n') {
                    return None;
                }
                if out.jsx && jsx_tag_slash(&c, i) {
                    None
                } else {
                    match slash(out.text.chars().rev(), &c, i)? {
                        Slash::Regex(end) => Some(end),
                        Slash::Division => None,
                        Slash::Unsure => {
                            out.doubt = true;
                            None
                        }
                    }
                }
            }
            '<' if lang == Lang::Jsx && opens_tag(out.text.chars().rev()) => {
                if !out.open.contains(&'{') {
                    return None;
                }
                out.jsx = true;
                None
            }
            _ => None,
        };
        if let Some(end) = end {
            // `\\` в тексте и в атрибуте тега ничего не экранирует
            if out.jsx && c[i..end].iter().any(|ch| matches!(ch, '{' | '<' | '\\')) {
                return None;
            }
            out.literal(&c[i..end]);
            i = end;
        } else {
            out.code(ch)?;
            i += 1;
        }
    }
    out.open.is_empty().then_some(Lexed { text: out.text, top: out.top })
}

/// Тот же текст, где символы комментариев заменены пробелом, а литералов — U+E000; переводы строк и
/// номера символов в строке прежние. Нужен, чтобы закомментированное объявление или строка внутри
/// шаблона не сошли за код (RFC 25). `None` — границу литерала не определить; правила сомнений те
/// же, что у `lex`, но парность скобок не требуется.
pub fn mask(text: &str, lang: Lang) -> Option<String> {
    const LITERAL: char = '\u{E000}';
    let c: Vec<char> = text.chars().collect();
    // Одиночный `\r` кончает строку (и `//`) для языка, но не для диффа.
    let lone_cr = |i: usize| c[i] == '\r' && c.get(i + 1) != Some(&'\n');
    if (0..c.len()).any(|i| matches!(c[i], '\u{2028}' | '\u{2029}' | '\u{c}') || lone_cr(i)) {
        return None;
    }
    let mut out: Vec<char> = Vec::with_capacity(c.len());
    // глубина `{}`, был ли внутри неё тег, есть ли в строке неясный `/`
    let (mut depth, mut jsx, mut doubt) = (0i64, false, false);
    let mut i = 0;
    while i < c.len() {
        let ch = c[i];
        let next = c.get(i + 1).copied();
        let line_end = || c[i..].iter().position(|&ch| ch == '\n').map_or(c.len(), |n| i + n);
        let comment = match (lang, ch, next) {
            (Lang::Py, '#', _) => Some(line_end()),
            (Lang::Py, ..) => None,
            (_, '/', Some('/')) => Some(line_end()),
            (_, '/', Some('*')) => Some(i + 4 + c[i + 2..].windows(2).position(|w| w == ['*', '/'])?),
            _ => None,
        };
        let mut fill = ' ';
        let end = if let Some(end) = comment {
            let in_text = jsx && out.iter().rev().find(|ch| !ch.is_whitespace()) != Some(&'{');
            if in_text && c[i..end].iter().any(|ch| matches!(ch, '{' | '<')) {
                return None;
            }
            Some(end)
        } else {
            fill = LITERAL;
            let end = match ch {
                '"' | '\'' if lang == Lang::Py => Some(py_string_end(&c, i, 0)?),
                '"' | '\'' => match string_end(&c, i) {
                    Ok(end) => Some(end),
                    // Апостроф в тексте JSX. После `=` это многострочный атрибут, после скобки или
                    // оператора — код: приняв такую кавычку за текст, увидели бы код внутри литерала.
                    Err(_) if jsx && !out.iter().rev().find(|ch| !ch.is_whitespace()).is_some_and(|ch| "=([{,:;?!&|+".contains(*ch)) => None,
                    Err(_) => return None,
                },
                '`' if doubt => return None,
                '`' if lang != Lang::Py => Some(template_end(&c, i, 0, lang)?),
                '/' if lang != Lang::Py => {
                    if c.len() - i > MAX_SLASH_LINE && !c[i..i + MAX_SLASH_LINE].contains(&'\n') {
                        return None;
                    }
                    if jsx && jsx_tag_slash(&c, i) {
                        None
                    } else {
                        match slash(out.iter().rev().copied(), &c, i)? {
                            Slash::Regex(end) => Some(end),
                            Slash::Division => None,
                            Slash::Unsure => {
                                doubt = true;
                                None
                            }
                        }
                    }
                }
                '<' if lang == Lang::Jsx && opens_tag(out.iter().rev().copied()) => {
                    // Ниже нуля — граница кода потеряна раньше; обнулять счёт нельзя, это скрыло бы сбой.
                    if depth <= 0 {
                        return None;
                    }
                    jsx = true;
                    None
                }
                _ => None,
            };
            if end.is_some_and(|end| jsx && c[i..end].iter().any(|ch| matches!(ch, '{' | '<' | '\\'))) {
                return None;
            }
            end
        };
        if let Some(end) = end {
            out.extend(c[i..end].iter().map(|&ch| if ch == '\n' { ch } else { fill }));
            i = end;
            continue;
        }
        match ch {
            '{' => depth += 1,
            '}' => depth -= 1,
            '\n' => {
                doubt = false;
                jsx = jsx && depth > 0;
            }
            _ => {}
        }
        out.push(ch);
        i += 1;
    }
    Some(out.into_iter().collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mask_keeps_lines_and_columns() {
        let text = "a('é', /x`/); // `\r\n/* b\n*/ c(`\n${d}`);\n";
        let out = mask(text, Lang::Ts).unwrap();
        assert_eq!(out.chars().count(), text.chars().count());
        let lines: Vec<String> = out.split('\n').map(|l| l.replace('\u{E000}', "·")).collect();
        assert_eq!(lines, ["a(···, ····);      ", "    ", "   c(·", "·····);", ""]);
        assert_eq!(mask("x = 1  # it's\ny = \"\"\"\n# z\n\"\"\"\n", Lang::Py).unwrap().replace('\u{E000}', "·"), "x = 1        \ny = ···\n···\n···\n");
    }

    #[test]
    fn mask_refuses_when_jsx_text_could_open_a_literal() {
        let page = |text: &str| format!("export function P() {{\n  return <p>{text}</p>;\n}}\n");
        let ok = mask(&page("don't {/* <b> */}<br /> http://x"), Lang::Jsx);
        assert!(ok.is_none(), "`//` до закрывающего тега: {ok:?}");
        assert!(mask(&page("don't {/* <b> */}<br />"), Lang::Jsx).is_some());
        for text in ["`", "// {/*", "' {/* '", "/* <b> */", "` {x} `"] {
            assert!(mask(&page(text), Lang::Jsx).is_none(), "{text}");
        }
        for quote in ["</p><p title=\"\n  function check() {\n  }\n\">", "</p><p title= '\n  }\n'>", "{f(\"x}", "{a ? 'x}"] {
            assert!(mask(&page(quote), Lang::Jsx).is_none(), "кавычка в коде или атрибуте: {quote}");
        }
        for quote in ["it's", "\"long\n  quote\"", "a{b}'s"] {
            assert!(mask(&page(quote), Lang::Jsx).is_some(), "кавычка в тексте: {quote}");
        }
        assert!(mask(&format!("}}\n{}", page("x")), Lang::Jsx).is_none(), "лишняя закрывающая скобка");
        assert!(mask("a(); // x\r/*\nb();\n*/\n", Lang::Ts).is_none(), "одиночный CR кончает `//`");
        assert!(mask("a(); // x\r\nb();\r\n", Lang::Ts).is_some());
        assert!(mask("const a = `;\n", Lang::Ts).is_none());
        assert!(mask("const a = 1; /* x\n", Lang::Ts).is_none());
    }
}
