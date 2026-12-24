//! Лексер для сравнения объявлений (BLV-014): отделяет комментарии от кода.
//!
//! Текст диффа пишет автор PR, а результат решает, увидит ли verifier находку, поэтому ошибка
//! разбора допустима только в одну сторону. Комментарий вырезается, лишь когда его начало
//! однозначно; иначе он остаётся в тексте и сравнивается как код. Файл, где границы литералов не
//! определить (незакрытый шаблон, непарные скобки), не разбирается вовсе — `None`.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lang {
    /// `.ts`, `.mjs` и подобные: JSX в них быть не может.
    Ts,
    /// `.tsx`, `.jsx`, `.js`: в тексте JSX `/*`, `//` и кавычки — просто текст.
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

/// Конец регулярки, если `/` в `c[start]` её открывает: по предыдущему значащему символу и
/// закрывающему `/` вне класса в той же строке.
fn regex_end(c: &[char], start: usize) -> Option<usize> {
    let before = c[..start].iter().rposition(|ch| !ch.is_whitespace());
    if let Some(p) = before {
        if is_word(c[p]) {
            let from = c[..p].iter().rposition(|&ch| !is_word(ch)).map_or(0, |k| k + 1);
            let word: String = c[from..=p].iter().collect();
            if !matches!(word.as_str(), "return" | "typeof" | "case" | "in" | "of" | "delete" | "void" | "throw" | "else" | "do" | "yield" | "await") {
                return None;
            }
        } else if !"(,=:[!&|?{;+-*%~^>".contains(c[p]) {
            return None;
        }
    }
    let mut class = false;
    let mut i = start + 1;
    while i < c.len() && c[i] != '\n' {
        match c[i] {
            '\\' => i += 1,
            '[' => class = true,
            ']' => class = false,
            '/' if !class => return Some(i + 1),
            _ => {}
        }
        i += 1;
    }
    None
}

/// Конец шаблонной строки вместе со вложенными `${…}`; `None` — границу не определить.
fn template_end(c: &[char], start: usize, nesting: usize) -> Option<usize> {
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
                let mut depth = 1;
                while depth > 0 {
                    match *c.get(i)? {
                        '{' => depth += 1,
                        '}' => depth -= 1,
                        '`' => {
                            i = template_end(c, i, nesting + 1)?;
                            continue;
                        }
                        '\'' | '"' => {
                            i = string_end(c, i).ok()?;
                            continue;
                        }
                        '/' if matches!(c.get(i + 1), Some('/' | '*')) => return None,
                        '/' => {
                            if let Some(end) = regex_end(c, i) {
                                i = end;
                                continue;
                            }
                        }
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

struct Out {
    text: String,
    top: Vec<bool>,
    depth: i64,
    /// Последний значащий символ кода.
    prev: Option<char>,
    /// В этой строке был `/`, который мог открыть нераспознанную регулярку, либо f-строка.
    doubt: bool,
    line_start: bool,
}

impl Out {
    fn code(&mut self, ch: char) {
        match ch {
            '(' | '[' | '{' => self.depth += 1,
            ')' | ']' | '}' => self.depth -= 1,
            _ => {}
        }
        self.text.push(ch);
        if ch == '\n' {
            self.top.push(self.depth <= 0);
            self.doubt = false;
            self.line_start = true;
            return;
        }
        self.line_start = false;
        if !ch.is_whitespace() {
            self.prev = Some(ch);
        }
    }

    fn literal(&mut self, part: &[char]) {
        self.text.extend(part.iter().map(|&ch| literal(ch)));
        self.prev = part.last().copied().or(self.prev);
        self.line_start = false;
    }

    /// Комментарий здесь — точно комментарий?
    fn comment_is_certain(&self, lang: Lang) -> bool {
        if self.doubt {
            return false;
        }
        lang != Lang::Jsx
            || self.prev == Some('{')
            || (self.depth <= 0 && self.line_start && matches!(self.prev, None | Some(';' | '}')))
    }
}

pub fn lex(text: &str, lang: Lang) -> Option<Lexed> {
    let c: Vec<char> = text.chars().collect();
    let mut out = Out { text: String::new(), top: vec![true], depth: 0, prev: None, doubt: false, line_start: true };
    let line_end = |from: usize| c[from..].iter().position(|&ch| ch == '\n').map_or(c.len(), |n| from + n);
    let mut i = 0;
    while i < c.len() {
        let ch = c[i];
        let next = c.get(i + 1).copied();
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
            if out.comment_is_certain(lang) {
                out.text.push(' ');
            } else {
                out.literal(&c[i..end]);
            }
            i = end;
            continue;
        }
        let end = match ch {
            '"' | '\'' if lang == Lang::Py => {
                let from = c[..i].iter().rposition(|&p| !is_word(p)).map_or(0, |k| k + 1);
                out.doubt |= c[from..i].iter().any(|p| matches!(p, 'f' | 'F' | 't' | 'T'));
                if next == Some(ch) && c.get(i + 2) == Some(&ch) {
                    let mut k = i + 3;
                    while c.get(k..k + 3)? != [ch; 3] {
                        k += if c[k] == '\\' { 2 } else { 1 };
                    }
                    Some(k + 3)
                } else {
                    Some(string_end(&c, i).ok()?)
                }
            }
            '"' | '\'' => match string_end(&c, i) {
                Ok(end) => Some(end),
                // апостроф в тексте JSX
                Err(end) if lang == Lang::Jsx => Some(end),
                Err(_) => return None,
            },
            '`' if lang != Lang::Py => {
                if out.doubt {
                    return None;
                }
                Some(template_end(&c, i, 0)?)
            }
            '/' if lang != Lang::Py => {
                let end = regex_end(&c, i);
                out.doubt |= end.is_none();
                end
            }
            _ => None,
        };
        if let Some(end) = end {
            out.literal(&c[i..end]);
            i = end;
        } else {
            out.code(ch);
            i += 1;
        }
    }
    (out.depth == 0).then_some(Lexed { text: out.text, top: out.top })
}
