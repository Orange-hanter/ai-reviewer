//! Изменился ли сам символ (BLV-014): сравнение объявления до и после PR.
//!
//! Blast-находка «код вне PR зависит от `S`» имеет смысл, только если PR меняет `S`. Список
//! символов под blast-radius (`diff::collect_blast_symbols`) отвечает на более слабый вопрос —
//! «чьё имя рядом с правкой»: новый экспорт, дописанный под `TextInput`, правка комментария над
//! типом, строка `export { a, b }` с добавленным `b` давали находки про нетронутые символы.
//!
//! Здесь по диффу и полному тексту файла восстанавливается прежняя версия, обе режутся на
//! объявления верхнего уровня, и у символа сравнивается текст без комментариев и пробелов.
//!
//! Разбор намеренно приблизительный, без грамматики языка, поэтому правило одно: не уверены —
//! символ остаётся (`Change::Unknown`). Снимает только совпадение объявлений.

use std::collections::{BTreeMap, HashSet};
use std::sync::OnceLock;

use indexmap::IndexMap;
use regex::Regex;

use crate::diff::{is_code_path, parse_diff_git_path, parse_diff_new_path, parse_hunk_start};

/// Что PR сделал с символом. Порядок — по силе: из нескольких файлов берётся наибольшее.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Change {
    /// Объявление и всё, на что оно опирается в своём файле, прежние.
    Unchanged,
    /// Экспорт появился в этом PR: код, не изменённый в PR, на него опираться не мог. Граф
    /// приписывает такому символу импортёров всего файла.
    Added,
    /// Сигнатура прежняя, изменено тело (или то, на что оно опирается в файле).
    Body,
    /// Разобрать не удалось — считаем изменённым.
    Unknown,
    /// Изменена сигнатура, форма типа или класса; экспорт удалён, перенесён или переименован.
    Signature,
}

impl Change {
    pub fn as_str(self) -> &'static str {
        match self {
            Change::Unchanged => "unchanged",
            Change::Added => "added",
            Change::Body => "body",
            Change::Unknown => "unknown",
            Change::Signature => "signature",
        }
    }
}

// ---------------------------------------------------------------------------
// Версии файла до и после PR
// ---------------------------------------------------------------------------

#[derive(Default)]
struct FileHunks<'a> {
    added: bool,
    deleted: bool,
    /// (первая строка RIGHT-стороны, строки хунка с префиксом)
    hunks: Vec<(u64, Vec<&'a str>)>,
}

fn file_hunks(diff: &str) -> IndexMap<String, FileHunks<'_>> {
    let mut out: IndexMap<String, FileHunks> = IndexMap::new();
    let mut git_path: Option<String> = None;
    let mut cur: Option<String> = None;
    let (mut added, mut deleted, mut in_hunk) = (false, false, false);
    for raw in diff.split('\n') {
        if raw.starts_with("diff --git") {
            git_path = parse_diff_git_path(raw);
            cur = None;
            (added, deleted, in_hunk) = (false, false, false);
            continue;
        }
        if !in_hunk {
            if raw.starts_with("new file mode ") {
                added = true;
            } else if raw.starts_with("deleted file mode ") {
                deleted = true;
            } else if raw.starts_with("+++ ") {
                cur = parse_diff_new_path(raw).or_else(|| if deleted { git_path.clone() } else { None });
                if let Some(p) = &cur {
                    let e = out.entry(p.clone()).or_default();
                    e.added = added;
                    e.deleted = deleted;
                }
                continue;
            }
        }
        if let Some(n) = parse_hunk_start(raw) {
            in_hunk = true;
            if let Some(e) = cur.as_ref().and_then(|p| out.get_mut(p)) {
                e.hunks.push((n, Vec::new()));
            }
            continue;
        }
        if in_hunk && !raw.starts_with('\\') {
            if let Some((_, lines)) = cur.as_ref().and_then(|p| out.get_mut(p)).and_then(|e| e.hunks.last_mut()) {
                lines.push(raw);
            }
        }
    }
    out
}

/// Тело записи readChangedFiles (`### path` + кавычки) либо сам текст. `None` — файл показан не
/// целиком: по обрезанному тексту нельзя сказать, что объявление прежнее.
fn entry_body(entry: &str) -> Option<&str> {
    if !entry.starts_with("### ") {
        return Some(entry);
    }
    let (_, rest) = entry.split_once("\n```\n")?;
    let body = rest.strip_suffix("\n```")?;
    let last = body.rsplit('\n').next().unwrap_or("");
    if last.starts_with("… (first ") {
        None
    } else {
        Some(body)
    }
}

/// Пара «до / после». `None` — хунки не сошлись с текстом файла.
fn versions(h: &FileHunks, entry: Option<&str>) -> Option<(String, String)> {
    let side = |drop: char| {
        let lines = h.hunks.iter().flat_map(|(_, ls)| ls.iter()).filter(|l| !l.starts_with(drop));
        lines.map(|l| l.get(1..).unwrap_or("")).collect::<Vec<_>>().join("\n")
    };
    if h.added {
        return Some((String::new(), side('-')));
    }
    if h.deleted {
        return Some((side('+'), String::new()));
    }
    let new_text = entry_body(entry?)?;
    let new_lines: Vec<&str> = new_text.split('\n').collect();
    let mut old: Vec<&str> = Vec::new();
    let mut at = 0usize; // сколько строк новой версии уже перенесено
    for (start, lines) in &h.hunks {
        let has_new = lines.iter().any(|l| l.starts_with('+') || l.starts_with(' '));
        // `@@ -a,b +c,0 @@` — c указывает на строку ПЕРЕД удалением
        let from = if has_new { (*start as usize).checked_sub(1)? } else { *start as usize };
        if from < at || from > new_lines.len() {
            return None;
        }
        old.extend(&new_lines[at..from]);
        at = from;
        for l in lines {
            // хвостовой `\n` диффа даёт пустой элемент — не строка хунка
            let Some(kind) = l.chars().next() else { continue };
            let text = l.get(1..)?;
            if kind != '-' {
                if *new_lines.get(at)? != text {
                    return None;
                }
                at += 1;
            }
            if kind != '+' {
                old.push(text);
            }
        }
    }
    old.extend(&new_lines[at..]);
    Some((old.join("\n"), new_text.to_string()))
}

// ---------------------------------------------------------------------------
// Объявления верхнего уровня
// ---------------------------------------------------------------------------

/// Выход лексера: текст без комментариев (число строк прежнее) и признак «строка начинается
/// внутри многострочной строки или комментария» — `export` в её колонке 0 не объявление.
struct Stripped {
    text: String,
    inside: Vec<bool>,
}

impl Stripped {
    fn push(&mut self, ch: char, multiline: bool) {
        self.text.push(ch);
        if ch == '\n' {
            self.inside.push(multiline);
        }
    }
}

fn strip_comments(text: &str, py: bool) -> Stripped {
    let c: Vec<char> = text.chars().collect();
    let mut out = Stripped { text: String::with_capacity(text.len()), inside: vec![false] };
    let mut i = 0;
    while i < c.len() {
        let ch = c[i];
        let next = c.get(i + 1).copied();
        if ch == '\\' {
            out.push(ch, false);
            if let Some(n) = next {
                out.push(n, false);
            }
            i += 2;
            continue;
        }
        // `https://` в тексте JSX — не комментарий
        let line_comment = if py { ch == '#' } else { ch == '/' && next == Some('/') && (i == 0 || c[i - 1] != ':') };
        if line_comment {
            while i < c.len() && c[i] != '\n' {
                i += 1;
            }
            continue;
        }
        if !py && ch == '/' && next == Some('*') {
            i += 2;
            while i < c.len() && !(c[i] == '*' && c.get(i + 1) == Some(&'/')) {
                if c[i] == '\n' {
                    out.push('\n', true);
                }
                i += 1;
            }
            i += 2;
            continue;
        }
        if matches!(ch, '\'' | '"') || (!py && ch == '`') {
            i = copy_string(&c, i, py, &mut out);
            continue;
        }
        out.push(ch, false);
        i += 1;
    }
    out
}

/// Копирует строковый литерал, начинающийся в `c[i]`; возвращает позицию за ним. Незакрытая
/// однострочная кавычка (апостроф в тексте JSX) кончается вместе со строкой.
fn copy_string(c: &[char], start: usize, py: bool, out: &mut Stripped) -> usize {
    let q = c[start];
    let closes = |i: usize, len: usize| (0..len).all(|k| c.get(i + k) == Some(&q));
    let len = if py && closes(start, 3) { 3 } else { 1 };
    let multiline = len == 3 || q == '`';
    (0..len).for_each(|_| out.push(q, false));
    let mut i = start + len;
    while i < c.len() {
        if c[i] == '\n' && !multiline {
            break;
        }
        if closes(i, len) {
            (0..len).for_each(|_| out.push(q, false));
            return i + len;
        }
        out.push(c[i], multiline);
        if c[i] == '\\' && i + 1 < c.len() {
            i += 1;
            out.push(c[i], multiline);
        }
        i += 1;
    }
    i
}

fn is_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_' || c == '$'
}

/// Пробелы остаются только между двумя словами; висячая запятая перед закрывающей скобкой
/// убирается. В Python отступ — часть смысла, строки остаются как есть.
fn normalize(text: &str, py: bool) -> String {
    if py {
        return text.lines().map(str::trim_end).filter(|l| !l.is_empty()).collect::<Vec<_>>().join("\n");
    }
    let mut out = String::with_capacity(text.len());
    let mut space = false;
    for ch in text.chars() {
        if ch.is_whitespace() {
            space = true;
            continue;
        }
        if space && is_word(ch) && out.chars().next_back().is_some_and(is_word) {
            out.push(' ');
        }
        space = false;
        if matches!(ch, ')' | ']' | '}') && out.ends_with(',') {
            out.pop();
        }
        out.push(ch);
    }
    out
}

#[derive(Default)]
struct Decl {
    names: Vec<String>,
    exported: bool,
    /// `export { a, b as c }` / `export { a } from './x'`: имя → запись списка + источник.
    clause: Vec<(String, String)>,
    text: String,
}

fn starts_decl(line: &str, py: bool) -> bool {
    static JS: OnceLock<Regex> = OnceLock::new();
    static PY: OnceLock<Regex> = OnceLock::new();
    let re = if py {
        PY.get_or_init(|| {
            Regex::new(r"^(?:@|(?:async\s+)?def\s|class\s|import\s|from\s|[A-Za-z_][A-Za-z0-9_]*\s*(?::[^=]*)?=[^=])").unwrap()
        })
    } else {
        JS.get_or_init(|| {
            Regex::new(r"^(?:@|(?:export|import|function|const|let|var|class|type|interface|enum|declare|namespace|abstract\s+class|async\s+function)(?-u:\b))").unwrap()
        })
    };
    re.is_match(line)
}

/// Режет текст на объявления: новое начинается в колонке 0 с ключевого слова. Прочие строки
/// колонки 0 (закрывающие скобки, вызовы) остаются у предыдущего — шире точного, зато символ
/// от этого только чаще считается изменённым. Декоратор принадлежит следующему объявлению.
fn declarations(text: &str, py: bool) -> Vec<Decl> {
    let stripped = strip_comments(text, py);
    let mut chunks: Vec<Vec<&str>> = vec![Vec::new()];
    let mut decorated = false;
    for (line, inside) in stripped.text.split('\n').zip(&stripped.inside) {
        if !inside && starts_decl(line, py) {
            if !decorated {
                chunks.push(Vec::new());
            }
            decorated = line.starts_with('@');
        }
        chunks.last_mut().expect("есть первый кусок").push(line);
    }
    chunks.iter().map(|c| parse_decl(&c.join("\n"), py)).collect()
}

fn parse_decl(raw: &str, py: bool) -> Decl {
    static NAME: OnceLock<Regex> = OnceLock::new();
    static VARS: OnceLock<Regex> = OnceLock::new();
    static CLAUSE: OnceLock<Regex> = OnceLock::new();
    static PY_NAME: OnceLock<Regex> = OnceLock::new();
    let mut d = Decl { text: normalize(raw, py), ..Decl::default() };
    if raw.starts_with("import") || (py && raw.starts_with("from")) {
        return d;
    }
    if py {
        let re = PY_NAME.get_or_init(|| {
            Regex::new(r"(?m)^(?:(?:async\s+)?def\s+|class\s+)?([A-Za-z_][A-Za-z0-9_]*)\s*[(:=]").unwrap()
        });
        if let Some(m) = re.captures(raw) {
            d.exported = !m[1].starts_with('_');
            d.names.push(m[1].to_string());
        }
        return d;
    }
    let clause = CLAUSE.get_or_init(|| Regex::new(r"^export\s*(?:type\s*)?\{([^}]*)\}\s*(from\s*[^\s;]+)?").unwrap());
    if let Some(m) = clause.captures(raw) {
        let from = m.get(2).map_or("", |g| g.as_str());
        for item in m[1].split(',') {
            let item = normalize(item, false);
            let local = item.strip_prefix("type ").unwrap_or(&item).split(' ').next().unwrap_or("");
            if !local.is_empty() {
                d.clause.push((local.to_string(), format!("{item} {from}")));
            }
        }
        return d;
    }
    let vars = VARS.get_or_init(|| Regex::new(r"(?m)^(export\s+)?(?:const|let|var)\s*([\[{][^=]*)=").unwrap());
    let name = NAME.get_or_init(|| {
        Regex::new(r"(?m)^(export\s+)?(?:default\s+)?(?:declare\s+)?(?:abstract\s+)?(?:async\s+)?(?:const\s+enum\s|function\s*\*|function\s|class\s|interface\s|type\s|enum\s|namespace\s|const\s|let\s|var\s)\s*([A-Za-z_$][A-Za-z0-9_$]*)").unwrap()
    });
    if let Some(m) = vars.captures(raw) {
        d.exported = m.get(1).is_some();
        d.names = m[2].split(|c| !is_word(c)).filter(|w| !w.is_empty()).map(str::to_string).collect();
    } else if let Some(m) = name.captures(raw) {
        d.exported = m.get(1).is_some();
        d.names.push(m[2].to_string());
    }
    d
}

struct Module {
    /// Имя → объявление (перегрузки и пара «тип + значение» — подряд).
    exports: BTreeMap<String, String>,
    private: BTreeMap<String, String>,
}

impl Module {
    fn all(&self) -> BTreeMap<&str, (&str, &str)> {
        let mut all: BTreeMap<&str, (&str, &str)> = BTreeMap::new();
        for (n, t) in &self.exports {
            all.entry(n).or_default().0 = t;
        }
        for (n, t) in &self.private {
            all.entry(n).or_default().1 = t;
        }
        all
    }
}

fn module(text: &str, py: bool) -> Module {
    let mut m = Module { exports: BTreeMap::new(), private: BTreeMap::new() };
    let decls = declarations(text, py);
    for d in &decls {
        let into = if d.exported { &mut m.exports } else { &mut m.private };
        for n in &d.names {
            let e = into.entry(n.clone()).or_default();
            e.push_str(&d.text);
            e.push('\n');
        }
    }
    for (local, item) in decls.iter().flat_map(|d| &d.clause) {
        // `function a…` + `export { a }`: сравнивать надо и объявление, и запись списка
        let body = m.private.remove(local).unwrap_or_default();
        let e = m.exports.entry(local.clone()).or_default();
        e.push_str(&body);
        e.push_str(&format!("export {item}\n"));
    }
    m
}

/// Имена файла, объявление которых PR изменил, и всё, что на них опирается: `hasCapability` с
/// прежним телом отвечает иначе, если изменена таблица `CAPABILITIES`.
fn changed_names(old: &Module, new: &Module) -> HashSet<String> {
    let (was, now) = (old.all(), new.all());
    let mut changed: HashSet<String> =
        was.keys().chain(now.keys()).filter(|n| was.get(*n) != now.get(*n)).map(|n| n.to_string()).collect();
    loop {
        let before = changed.len();
        for (&n, t) in &now {
            if !changed.contains(n) && (mentions(t.0, &changed) || mentions(t.1, &changed)) {
                changed.insert(n.to_string());
            }
        }
        if changed.len() == before {
            return changed;
        }
    }
}

fn mentions(text: &str, names: &HashSet<String>) -> bool {
    !names.is_empty() && text.split(|c| !is_word(c)).any(|w| names.contains(w))
}

/// Сигнатура функции из нормализованного объявления; `None` — не функция (тип, класс, значение):
/// там любое изменение считается изменением контракта.
fn signature(decl: &str, py: bool) -> Option<&str> {
    static HEAD: OnceLock<Regex> = OnceLock::new();
    let re = HEAD.get_or_init(|| {
        Regex::new(r"^(?:@[^\n]*\n)*(?:export )?(?:default )?(?:async )?(?:(?:def|function)[ *]*[\w$]*|(?:const|let|var) [\w$]+(?::[^=]*)?=(?:async ?)?(?:function[ *]*[\w$]*)?)(?:<[^(]*>)?\(").unwrap()
    });
    let mut i = re.find(decl)?.end();
    let b = decl.as_bytes();
    let mut depth = 1usize;
    while depth > 0 {
        match b.get(i)? {
            b'(' | b'[' | b'{' => depth += 1,
            b')' | b']' | b'}' => depth -= 1,
            _ => {}
        }
        i += 1;
    }
    // Возвращаемый тип: до `{` тела или `=>`. Скобка типа стоит после `:|&<,(`, тела — нет.
    let mut depth = 0i32;
    while let Some(&ch) = b.get(i) {
        let prev = b[i - 1];
        let brace_of_type = matches!(prev, b':' | b'|' | b'&' | b'<' | b',' | b'(');
        match ch {
            b'=' if depth == 0 && b.get(i + 1) == Some(&b'>') => return Some(&decl[..i]),
            b':' if py && depth == 0 => return Some(&decl[..i]),
            b'{' if depth == 0 && !brace_of_type => return Some(&decl[..i]),
            b'(' | b'[' | b'{' | b'<' => depth += 1,
            b')' | b']' | b'}' => depth -= 1,
            b'>' if prev != b'=' => depth -= 1,
            _ => {}
        }
        i += 1;
    }
    None
}

fn compare(old: &Module, new: &Module, changed: &HashSet<String>, name: &str, py: bool) -> Option<Change> {
    let (a, b) = match (old.exports.get(name), new.exports.get(name)) {
        (None, None) => return None,
        (Some(a), Some(b)) => (a, b),
        // было в файле без `export` — могло уходить наружу иначе (`module.exports`)
        (None, Some(_)) if !old.private.contains_key(name) => return Some(Change::Added),
        _ => return Some(Change::Signature),
    };
    if !changed.contains(name) {
        return Some(Change::Unchanged);
    }
    // само имя символа стоит в его же объявлении — в сигнатуре ищем остальные
    let others = |s: &str| s.split(|c| !is_word(c)).any(|w| w != name && changed.contains(w));
    Some(match (signature(a, py), signature(b, py)) {
        (Some(x), Some(y)) if x == y && !others(y) => Change::Body,
        _ => Change::Signature,
    })
}

/// Что PR сделал с каждым из `symbols`. Символ, объявленный в нескольких файлах PR, получает
/// самое сильное изменение; не найденный ни в одном разобранном файле — `Unknown`.
pub fn classify_symbols(
    diff: &str,
    content_map: Option<&IndexMap<String, String>>,
    symbols: &[String],
) -> IndexMap<String, Change> {
    let mut modules = Vec::new();
    let mut unparsed: HashSet<&str> = HashSet::new();
    for (path, h) in &file_hunks(diff) {
        if !is_code_path(path) {
            continue;
        }
        let py = path.ends_with(".py") || path.ends_with(".pyi");
        let entry = content_map.and_then(|m| m.get(path)).map(String::as_str);
        if let Some((old, new)) = versions(h, entry) {
            let (old, new) = (module(&old, py), module(&new, py));
            let changed = changed_names(&old, &new);
            modules.push((old, new, changed, py));
        } else {
            let lines = h.hunks.iter().flat_map(|(_, l)| l.iter());
            unparsed.extend(lines.flat_map(|l| l.split(|c| !is_word(c))));
        }
    }
    let classify = |s: &String| {
        let found = modules.iter().filter_map(|(o, n, ch, py)| compare(o, n, ch, s, *py)).max();
        match found {
            // Имя есть и в файле, который не разобрать: «не менялся» уже не доказано.
            Some(c) if c == Change::Signature || !unparsed.contains(s.as_str()) => c,
            _ => Change::Unknown,
        }
    };
    symbols.iter().map(|s| (s.clone(), classify(s))).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Файл до и после → дифф одним хунком и вид изменения символа.
    fn change_in(path: &str, old: &str, new: &str, symbol: &str) -> Change {
        let sign = |s: &str, c: char| s.split('\n').map(|l| format!("{c}{l}\n")).collect::<String>();
        let diff = format!(
            "diff --git a/{path} b/{path}\n--- a/{path}\n+++ b/{path}\n@@ -1,{} +1,{} @@\n{}{}",
            old.split('\n').count(),
            new.split('\n').count(),
            sign(old, '-'),
            sign(new, '+')
        );
        let map = IndexMap::from([(path.to_string(), format!("### {path}\n```\n{new}\n```"))]);
        classify_symbols(&diff, Some(&map), &[symbol.to_string()])[symbol]
    }

    fn change(old: &str, new: &str, symbol: &str) -> Change {
        change_in("a.ts", old, new, symbol)
    }

    // --- случаи Orakul, где verifier отклонял находку: символ не изменён ---

    #[test]
    fn neighbour_export_does_not_change_symbol() {
        let old = "export function TextInput(p: P) {\n  return p;\n}\n";
        let new = format!("{old}\nexport function PasswordInput(p: P) {{\n  return TextInput(p);\n}}\n");
        assert_eq!(change(old, &new, "TextInput"), Change::Unchanged);
        assert_eq!(change(old, &new, "PasswordInput"), Change::Added);
    }

    #[test]
    fn comment_and_layout_do_not_change_symbol() {
        let old = "/** не более 10 */\nexport interface PosOrderItem {\n  id: string; // ключ\n  url: 'http://a';\n}\n";
        let new = "/**\n * не более 60\n * export function fake() {}\n */\nexport interface PosOrderItem {\n\n  /* @example 1 */\n  id: string;\n  url: 'http://a';\n}\n";
        assert_eq!(change(old, new, "PosOrderItem"), Change::Unchanged);
        let (old, new) = ("export const f = (a: A, b: B) => a;\n", "export const f = (\n  a: A,\n  b: B,\n) => a;\n");
        assert_eq!(change(old, new, "f"), Change::Unchanged);
    }

    #[test]
    fn export_list_neighbour_does_not_change_symbol() {
        let old = "function visitIdOf(x: X) { return x.id; }\nexport { visitIdOf };\n";
        let new = "function visitIdOf(x: X) { return x.id; }\nfunction b() {}\nexport { visitIdOf, b };\n";
        assert_eq!(change(old, new, "visitIdOf"), Change::Unchanged);
        let (old, new) = ("export { getAccessToken } from './token.ts';\n", "export { getAccessToken, clear } from './token.ts';\n");
        assert_eq!(change(old, new, "getAccessToken"), Change::Unchanged);
        assert_eq!(change(old, "export { getAccessToken } from './t2.ts';\n", "getAccessToken"), Change::Signature);
    }

    // --- изменение обязано остаться ---

    #[test]
    fn changed_signature_is_kept() {
        // оба gold-случая RFC 21: async без await у вызова, другой дефолт параметра
        let old = "export function getTgToken() {\n  return t;\n}\n";
        assert_eq!(change(old, "export async function getTgToken() {\n  return t;\n}\n", "getTgToken"), Change::Signature);
        let old = "def update_status(session, *, strict: bool = False) -> Task:\n    return 1\n";
        let new = "def update_status(session, *, strict: bool = True) -> Task:\n    return 1\n";
        assert_eq!(change_in("a.py", old, new, "update_status"), Change::Signature);
        let old = "export function f(a: A): { x: number } {\n  return g(a);\n}\n";
        assert_eq!(change(old, "export function f(a: A): { x: string } {\n  return g(a);\n}\n", "f"), Change::Signature);
        assert_eq!(change("export type Role = 'a';\n", "export type Role = 'a' | 'b';\n", "Role"), Change::Signature);
    }

    #[test]
    fn removed_renamed_and_moved_exports_are_kept() {
        assert_eq!(change("export function f() {}\n", "export function g() {}\n", "f"), Change::Signature);
        assert_eq!(change("export function f() {}\n", "function f() {}\n", "f"), Change::Signature);
        assert_eq!(change("function f() {}\nmodule.exports = { f };\n", "export function f() {}\n", "f"), Change::Signature);
        // переехал в новый файл того же PR: старый путь импорта сломан
        let diff = "diff --git a/a.ts b/a.ts\ndeleted file mode 100644\n--- a/a.ts\n+++ /dev/null\n@@ -1 +0,0 @@\n-export function f() {}\n\
diff --git a/b.ts b/b.ts\nnew file mode 100644\n--- /dev/null\n+++ b/b.ts\n@@ -0,0 +1 @@\n+export function f() {}\n";
        assert_eq!(classify_symbols(diff, None, &["f".into()])["f"], Change::Signature);
    }

    #[test]
    fn changed_body_and_helpers_are_kept() {
        let old = "export function f(a: A): B {\n  return a.x;\n}\n";
        assert_eq!(change(old, "export function f(a: A): B {\n  return a.y;\n}\n", "f"), Change::Body);
        // строка внутри литерала — не комментарий
        let old = "export function f(a: A) {\n  return 'x // 1';\n}\n";
        assert_eq!(change(old, "export function f(a: A) {\n  return 'x // 2';\n}\n", "f"), Change::Body);
        // hasCapability прежняя, таблица, из которой она отвечает, — нет (Orakul #1028)
        let f = "export function hasCapability(r: R, c: C) {\n  return CAPS[c].includes(r);\n}\n";
        let (old, new) = (format!("export const CAPS = {{ a: [1] }};\n{f}"), format!("export const CAPS = {{ a: [2] }};\n{f}"));
        assert_eq!(change(&old, &new, "hasCapability"), Change::Body);
        // помощник второго порядка
        let f = "const base = () => N;\nexport function f() {\n  return base();\n}\n";
        assert_eq!(change(&format!("const N = 1;\n{f}"), &format!("const N = 2;\n{f}"), "f"), Change::Body);
        // неэкспортированный тип параметра — контракт
        let f = "export function f(p: Props) {\n  return p;\n}\n";
        let (old, new) = (format!("interface Props {{ a: 1 }}\n{f}"), format!("interface Props {{ a: 2 }}\n{f}"));
        assert_eq!(change(&old, &new, "f"), Change::Signature);
    }

    #[test]
    fn column_zero_text_in_template_stays_in_symbol() {
        let old = "export function sql() {\n  return `\nconst a = 1\n`;\n}\n";
        assert_eq!(change(old, "export function sql() {\n  return `\nconst a = 2\n`;\n}\n", "sql"), Change::Body);
    }

    #[test]
    fn python_decorator_and_indent_belong_to_symbol() {
        let old = "@route('/a')\ndef view(x):\n    if x:\n        a()\n    b()\n";
        assert_ne!(change_in("v.py", old, &old.replace("'/a'", "'/b'"), "view"), Change::Unchanged);
        assert_eq!(change_in("v.py", old, &old.replace("\n    b()", "\n        b()"), "view"), Change::Body);
        assert_eq!(change_in("v.py", old, &format!("{old}\n\ndef other():\n    pass\n"), "view"), Change::Unchanged);
    }

    #[test]
    fn uncertain_parse_keeps_symbol() {
        let diff = "diff --git a/a.ts b/a.ts\n--- a/a.ts\n+++ b/a.ts\n@@ -1,1 +1,2 @@\n export function f() {}\n+export function g() {}\n";
        let one = |entry: Option<&str>| {
            let map = entry.map(|e| IndexMap::from([("a.ts".to_string(), e.to_string())]));
            classify_symbols(diff, map.as_ref(), &["f".into()])["f"]
        };
        assert_eq!(one(Some("### a.ts\n```\nexport function f() {}\nexport function g() {}\n```")), Change::Unchanged);
        assert_eq!(one(None), Change::Unknown, "файла нет в контексте");
        assert_eq!(one(Some("### a.ts\n```\nдругой текст\n```")), Change::Unknown, "хунк не сошёлся");
        let cut = "### a.ts\n```\nexport function f() {}\nexport function g() {}\n… (first 2 of 900 lines shown)\n```";
        assert_eq!(one(Some(cut)), Change::Unknown, "файл показан не целиком");
        assert_eq!(classify_symbols(diff, None, &["zzz".into()])["zzz"], Change::Unknown);
    }

    #[test]
    fn several_hunks_restore_old_version() {
        let new = "export function a() {\n  return 2;\n}\n\nexport function b() {\n  return 1;\n}\n";
        let diff = "diff --git a/a.ts b/a.ts\n--- a/a.ts\n+++ b/a.ts\n@@ -2 +2 @@ export function a() {\n-  return 1;\n+  return 2;\n@@ -6 +5,0 @@ export function b() {\n-  // старое\n";
        let map = IndexMap::from([("a.ts".to_string(), new.to_string())]);
        let r = classify_symbols(diff, Some(&map), &["a".into(), "b".into()]);
        assert_eq!((r["a"], r["b"]), (Change::Body, Change::Unchanged));
    }
}
