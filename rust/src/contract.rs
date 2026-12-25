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
//! символ остаётся (`Change::Unknown`). Снимает только совпадение объявлений. Текст пишет автор PR,
//! и спрятать правку от сравнения не должно быть возможно — см. `lex`.

use std::collections::{BTreeMap, HashSet};
use std::sync::OnceLock;

use indexmap::IndexMap;
use regex::Regex;

pub(crate) mod lex;

use lex::{is_word, lex, Lang};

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
    renamed: bool,
    /// (первая строка RIGHT-стороны, строки хунка с префиксом)
    hunks: Vec<(u64, Vec<&'a str>)>,
}

fn file_hunks(diff: &str) -> IndexMap<String, FileHunks<'_>> {
    let mut out: IndexMap<String, FileHunks> = IndexMap::new();
    let mut git_path: Option<String> = None;
    let mut cur: Option<String> = None;
    let (mut added, mut deleted, mut renamed, mut in_hunk) = (false, false, false, false);
    for raw in diff.split('\n') {
        if raw.starts_with("diff --git") {
            git_path = parse_diff_git_path(raw);
            cur = None;
            (added, deleted, renamed, in_hunk) = (false, false, false, false);
            continue;
        }
        if !in_hunk {
            if raw.starts_with("new file mode ") {
                added = true;
            } else if raw.starts_with("deleted file mode ") {
                deleted = true;
            } else if raw.starts_with("rename from ") {
                renamed = true;
            } else if raw.starts_with("+++ ") {
                cur = parse_diff_new_path(raw).or_else(|| if deleted { git_path.clone() } else { None });
                if let Some(p) = &cur {
                    let e = out.entry(p.clone()).or_default();
                    e.added = added;
                    e.deleted = deleted;
                    e.renamed = renamed;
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

/// Убирает разницу в пробелах, которая не меняет смысла. Сохраняется всё, что смысл несёт:
/// пробел между словами и между `+`/`-`, перевод строки после `return` (подстановка `;`) и у
/// `++`/`--`; в файлах с JSX — сам факт пробела или переноса; в Python — отступы.
fn normalize(text: &str, lang: Lang) -> String {
    if lang == Lang::Py {
        return text.split('\n').map(str::trim_end).filter(|l| !l.is_empty()).collect::<Vec<_>>().join("\n");
    }
    let mut out = String::with_capacity(text.len());
    let mut gap = String::new();
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch.is_whitespace() {
            gap.push(ch);
            continue;
        }
        if !gap.is_empty() && !out.is_empty() {
            out.push_str(separator(&out, ch, chars.peek().copied(), gap.contains('\n'), lang));
        }
        gap.clear();
        if lang == Lang::Ts && matches!(ch, ')' | ']' | '}') && out.ends_with(',') {
            // `[,]` и `[a,,]` — дырки массива, а не висячая запятая
            if !matches!(out[..out.len() - 1].chars().next_back(), None | Some('(' | '[' | '{' | ',')) {
                out.pop();
            }
        }
        out.push(ch);
    }
    out
}

fn separator(out: &str, ch: char, next: Option<char>, newline: bool, lang: Lang) -> &'static str {
    let prev = out.chars().next_back().unwrap_or(' ');
    let last_word = out.rsplit(|c| !is_word(c)).next().unwrap_or("");
    let step = |a: char, b: Option<char>| matches!(a, '+' | '-') && b == Some(a);
    // `return⏎x`, `async⏎x() {}`, `type⏎X`: между словами перевод строки может кончить инструкцию
    let restricted = matches!(last_word, "return" | "throw" | "break" | "continue" | "yield")
        || (is_word(prev) && (is_word(ch) || matches!(ch, '*' | '#' | '[' | '@' | '\\' | '\u{E000}'..='\u{E07F}')))
        || step(ch, next)
        || out.ends_with("++")
        || out.ends_with("--");
    match (newline, lang) {
        (true, Lang::Jsx) => "\n",
        (false, Lang::Jsx) => " ",
        (true, _) if restricted => "\n",
        _ if (is_word(prev) && is_word(ch)) || (matches!(ch, '+' | '-') && matches!(prev, '+' | '-')) => " ",
        _ => "",
    }
}

#[derive(Default)]
struct Decl {
    names: Vec<String>,
    exported: bool,
    /// `export { a, b as c }` / `export { a } from './x'`: имя → запись списка + источник.
    clause: Vec<(String, String)>,
    /// Связывания `import`: имя → запись + источник. Сменился источник — сменилось и поведение
    /// того, кто имя использует.
    imports: Vec<(String, String)>,
    text: String,
}

fn starts_decl(line: &str, lang: Lang) -> bool {
    static JS: OnceLock<Regex> = OnceLock::new();
    static PY: OnceLock<Regex> = OnceLock::new();
    let re = if lang == Lang::Py {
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

/// Режет текст на объявления: новое начинается в колонке 0 вне скобок с ключевого слова. Прочие
/// строки остаются у предыдущего — шире точного, зато символ от этого только чаще считается
/// изменённым. Декоратор принадлежит следующему объявлению.
///
/// Второе значение — инструкции верхнего уровня (`f.timeout = 5`, `Object.assign(f, …)`): они
/// меняют названные в них символы, где бы ни стояли.
/// Код обрывается посреди выражения: `export const f =`, `a ||`, `typeof`. Ключевое слово
/// объявления на следующей строке тогда — его продолжение (`function g() {…}`).
fn unfinished(chunk: &[&str]) -> bool {
    let Some(line) = chunk.iter().rev().map(|l| l.trim_end()).find(|l| !l.is_empty()) else {
        return false;
    };
    if line.ends_with('>') && !line.ends_with("=>") {
        // `type A = Array<B>` без точки с запятой; иначе это может быть сравнение
        static ALIAS: OnceLock<Regex> = OnceLock::new();
        let alias = ALIAS.get_or_init(|| Regex::new(r"^(?:export\s+)?(?:declare\s+)?type\s").unwrap());
        return !chunk.iter().any(|l| alias.is_match(l));
    }
    let word = line.rsplit(|c| !is_word(c)).next().unwrap_or("");
    line.ends_with(|c| "=,?:([{+-*/%&|^!~<>.".contains(c))
        || matches!(
            word,
            "default" | "extends" | "implements" | "return" | "typeof" | "void" | "delete" | "throw" | "new" | "in" | "of"
                | "instanceof" | "await" | "yield" | "as" | "is" | "satisfies" | "keyof" | "case" | "else" | "do" | "async"
                | "export" | "import" | "from" | "let" | "const" | "var" | "function" | "class" | "type" | "interface"
                | "enum" | "declare" | "abstract" | "namespace" | "readonly" | "infer" | "static"
        )
}

fn declarations(text: &str, lang: Lang) -> Option<(Vec<Decl>, Vec<String>)> {
    let lexed = lex(text, lang)?;
    let mut chunks: Vec<Vec<&str>> = vec![Vec::new()];
    let mut statements: Vec<Vec<&str>> = Vec::new();
    let mut in_statement = false;
    let mut decorated = false;
    for (line, &top) in lexed.text.split('\n').zip(&lexed.top) {
        if top && starts_decl(line, lang) {
            if lang != Lang::Py && chunks.last().is_some_and(|chunk| unfinished(chunk)) {
                return None;
            }
            if !decorated {
                chunks.push(Vec::new());
            }
            decorated = line.starts_with('@');
            in_statement = false;
        } else if top && line.trim_start().starts_with(|c| is_word(c) || c == '(' || c == '[') {
            statements.push(Vec::new());
            in_statement = true;
        }
        if in_statement {
            statements.last_mut()?.push(line);
        }
        chunks.last_mut()?.push(line);
    }
    let mut statements: Vec<String> = statements.iter().map(|s| normalize(&s.join("\n"), lang)).collect();
    let mut decls = Vec::new();
    for chunk in &chunks {
        let d = parse_decl(&chunk.join("\n"), lang);
        if d.names.is_empty() && d.clause.is_empty() && d.imports.is_empty() {
            // `export default f`, `export * from`, неразобранное объявление
            statements.push(d.text);
        } else {
            decls.push(d);
        }
    }
    Some((decls, statements))
}

fn words(s: &str) -> impl Iterator<Item = &str> {
    s.split(|c| !is_word(c)).filter(|w| !w.is_empty())
}

/// `a as b` → (`a`, `b`); `a` → (`a`, `a`). Модификатор `type` не в счёт.
fn binding(item: &str) -> Option<(&str, &str)> {
    let mut w: Vec<&str> = words(item).collect();
    if w.len() > 1 && w[0] == "type" && w[1] != "as" {
        w.remove(0);
    }
    Some((w.first()?, w.last()?))
}

/// Имена инструкции `import` с их записью и источником. Форма не распознана целиком — каждое
/// слово инструкции считается именем и сравнивается весь её текст.
fn imports(raw: &str, lang: Lang) -> Vec<(String, String)> {
    static JS: OnceLock<Regex> = OnceLock::new();
    static PY: OnceLock<Regex> = OnceLock::new();
    // кавычки пути закодированы лексером (E000 + код символа)
    let js = JS.get_or_init(|| {
        Regex::new(r"^import\b([\w$\s,{}*]*)\bfrom\s*([\x{E022}\x{E027}][\w$\x{E000}-\x{E07F}]*)\s*;?\s*$").unwrap()
    });
    let py = PY.get_or_init(|| Regex::new(r"^from[ \t]+([.\w]+)[ \t]+import[ \t]*(?:\(([\w\s,*]*)\)|([\w \t,*]*))\s*$").unwrap());
    let parsed = match lang {
        Lang::Py => py.captures(raw).map(|m| (m.get(2).or(m.get(3)).map_or("", |g| g.as_str()), m.get(1).map_or("", |g| g.as_str()))),
        _ => js.captures(raw).map(|m| (m.get(1).map_or("", |g| g.as_str()), m.get(2).map_or("", |g| g.as_str()))),
    };
    let Some((list, source)) = parsed else {
        let text = normalize(raw, lang);
        return words(raw).map(|w| (w.to_string(), text.clone())).collect();
    };
    list.split([',', '{', '}'])
        .flat_map(|item| {
            let entry = format!("{} {source}", words(item).collect::<Vec<_>>().join(" "));
            words(item).map(move |w| (w.to_string(), entry.clone())).collect::<Vec<_>>()
        })
        .collect()
}

fn parse_decl(raw: &str, lang: Lang) -> Decl {
    static NAME: OnceLock<Regex> = OnceLock::new();
    static VARS: OnceLock<Regex> = OnceLock::new();
    static CLAUSE: OnceLock<Regex> = OnceLock::new();
    static PY_NAME: OnceLock<Regex> = OnceLock::new();
    let mut d = Decl { text: normalize(raw, lang), ..Decl::default() };
    if raw.starts_with("import") || (lang == Lang::Py && raw.starts_with("from")) {
        d.imports = imports(raw, lang);
        return d;
    }
    if lang == Lang::Py {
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
            let Some((local, alias)) = binding(item) else { continue };
            let entry = format!("{} {from}", words(item).collect::<Vec<_>>().join(" "));
            d.clause.push((local.to_string(), entry.clone()));
            // снаружи символ известен под этим именем
            if alias != local {
                d.clause.push((alias.to_string(), entry));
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
        d.names = words(&m[2]).map(str::to_string).collect();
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
    statements: Vec<String>,
    /// `from x import *` Python: какие имена он приносит, не видно, менять он может любое.
    wildcards: Vec<String>,
    /// Экспорт, который по имени не увидеть: `export *`, `module.exports`, `exports.x`.
    opaque: bool,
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

fn module(text: &str, lang: Lang) -> Option<Module> {
    static OPAQUE: OnceLock<Regex> = OnceLock::new();
    let opaque = OPAQUE.get_or_init(|| Regex::new(r"export\s*\*|(?-u:\b)exports(?-u:\b)|__all__|import\s*\*").unwrap());
    let (decls, statements) = declarations(text, lang)?;
    let mut m = Module { exports: BTreeMap::new(), private: BTreeMap::new(), statements, wildcards: Vec::new(), opaque: opaque.is_match(text) };
    if lang == Lang::Py {
        // `\\` в конце строки переносит инструкцию: `from .g \\⏎ import *`
        let joined = text.replace("\\\r\n", " ").replace("\\\n", " ");
        let star = joined.lines().filter(|l| l.contains("import") && l.contains('*'));
        m.wildcards = star.map(|l| l.trim().to_string()).collect();
    }
    for d in &decls {
        let into = if d.exported { &mut m.exports } else { &mut m.private };
        for n in &d.names {
            let e = into.entry(n.clone()).or_default();
            e.push_str(&d.text);
            e.push('\n');
        }
        for (n, item) in &d.imports {
            m.private.entry(n.clone()).or_default().push_str(&format!("import {item}\n"));
        }
    }
    for (local, item) in decls.iter().flat_map(|d| &d.clause) {
        // `function a…` + `export { a }`: сравнивать надо и объявление, и запись списка
        let body = m.private.remove(local).unwrap_or_default();
        let e = m.exports.entry(local.clone()).or_default();
        e.push_str(&body);
        e.push_str(&format!("export {item}\n"));
    }
    Some(m)
}

/// Имена файла, объявление которых PR изменил, и всё, что на них опирается: `hasCapability` с
/// прежним телом отвечает иначе, если изменена таблица `CAPABILITIES`.
fn changed_names(old: &Module, new: &Module) -> HashSet<String> {
    let (was, now) = (old.all(), new.all());
    let mut changed: HashSet<String> =
        was.keys().chain(now.keys()).filter(|n| was.get(*n) != now.get(*n)).map(|n| n.to_string()).collect();
    for (here, there) in [(&old.statements, &new.statements), (&new.statements, &old.statements)] {
        changed.extend(here.iter().filter(|s| !there.contains(s)).flat_map(|s| words(s)).map(str::to_string));
    }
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
    !names.is_empty() && words(text).any(|w| names.contains(w))
}

/// Сигнатура функции из нормализованного объявления; `None` — не функция (тип, класс, значение):
/// там любое изменение считается изменением контракта.
fn signature(decl: &str, lang: Lang) -> Option<&str> {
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
            b':' if lang == Lang::Py && depth == 0 => return Some(&decl[..i]),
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

fn compare(old: &Module, new: &Module, changed: &HashSet<String>, name: &str, lang: Lang) -> Option<Change> {
    let (a, b) = match (old.exports.get(name), new.exports.get(name)) {
        (None, None) => return None,
        (Some(a), Some(b)) => (a, b),
        // файл мог отдавать это имя и раньше, не называя его
        (None, Some(_)) if !old.opaque => return Some(Change::Added),
        _ => return Some(Change::Signature),
    };
    if !changed.contains(name) {
        return Some(Change::Unchanged);
    }
    // само имя символа стоит в его же объявлении — в сигнатуре ищем остальные
    let others = |s: &str| words(s).any(|w| w != name && changed.contains(w));
    Some(match (signature(a, lang), signature(b, lang)) {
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
    let mut before: HashSet<String> = HashSet::new();
    let mut moved: HashSet<String> = HashSet::new();
    for (path, h) in &file_hunks(diff) {
        if !is_code_path(path) {
            continue;
        }
        let lang = Lang::of(path);
        let entry = content_map.and_then(|m| m.get(path)).map(String::as_str);
        let parsed = versions(h, entry).and_then(|(old, new)| Some((module(&old, lang)?, module(&new, lang)?, old)))
            .filter(|(old, new, _)| old.wildcards == new.wildcards);
        if let Some((old, new, old_text)) = parsed {
            let changed = changed_names(&old, &new);
            before.extend(words(&old_text).map(str::to_string));
            if h.renamed {
                moved.extend(old.exports.keys().cloned());
            }
            modules.push((old, new, changed, lang));
        } else {
            unparsed.extend(h.hunks.iter().flat_map(|(_, l)| l.iter()).flat_map(|l| words(l)));
        }
    }
    let classify = |s: &String| {
        let found = modules.iter().filter_map(|(o, n, ch, lang)| compare(o, n, ch, s, *lang)).max();
        match found {
            // Файл переименован: путь импорта у его экспортов стал другим.
            Some(_) if moved.contains(s) => Change::Signature,
            // Имя уже встречалось до PR в его файлах: экспорт не новый, а выставлен иначе.
            Some(Change::Added) if before.contains(s) => Change::Signature,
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

    // --- попытки спрятать правку от сравнения ---

    /// `body` с `@` на месте правки: до — `1`, после — `2`.
    fn hidden(path: &str, body: &str) -> Change {
        change_in(path, &body.replace('@', "1"), &body.replace('@', "2"), "f")
    }

    #[test]
    fn comment_markers_inside_literals_do_not_hide_code() {
        for body in [
            // регулярки с `/*`, `//` и кавычкой
            "export function f(s) {\n  const r = /[/*]/;\n  g(@);\n  return /[*/]/;\n}\n",
            "export function f(s) {\n  return s.split(/[//]/, @);\n}\n",
            "export function f(s) {\n  if (s) /[/*]/.test(s); g(@); /* x */\n}\n",
            "export function f(s) {\n  if (s) /`/.test(s);\n  g(`a //`, @);\n}\n",
            // вложенный шаблон
            "export function f(s) {\n  return `${s ? `//` : ''}` + g(@);\n}\n",
            "export function f(s) {\n  return `${s ? `a` : `//${g(@)}`}`;\n}\n",
            // незакрытый комментарий
            "export function f(s) {\n  return g(@);\n}\n/* хвост\n",
        ] {
            assert_ne!(hidden("a.ts", body), Change::Unchanged, "{body}");
        }
        for body in [
            // текст JSX — не комментарий
            "export function F() {}\nexport function f() {\n  return <p>a /* {g(@)} */ b</p>;\n}\n",
            "export function f() {\n  return (\n    <p>\n      {x}\n      // {g(@)}\n    </p>\n  );\n}\n",
            "export function f() {\n  return <p>don't {g(@)}</p>;\n}\n",
        ] {
            assert_ne!(hidden("a.tsx", body), Change::Unchanged, "{body}");
        }
        assert_ne!(hidden("a.py", "def f(d):\n    return f\"{d[\"#\"]}\" + g(@)\n"), Change::Unchanged);
        let deep = format!("export const f = () => {}1{};\n", "`${".repeat(5000), "}`".repeat(5000));
        assert_eq!(change(&deep, &deep.replace('1', "2"), "f"), Change::Unknown, "глубина ограничена");
    }

    #[test]
    fn meaningful_whitespace_and_commas_are_compared() {
        for (old, new) in [
            ("return 'a b';", "return 'ab';"),
            ("return 'a,)';", "return 'a)';"),
            ("return `a\n  b`;", "return `a b`;"),
            ("return a;", "return\na;"),
            ("a\n++b;", "a++\nb;"),
            ("return a++ + b;", "return a + ++b;"),
            ("return [,];", "return [];"),
        ] {
            let wrap = |b: &str| format!("export function f(a, b) {{\n  {b}\n}}\n");
            assert_eq!(change(&wrap(old), &wrap(new), "f"), Change::Body, "{old} → {new}");
        }
    }

    #[test]
    fn code_outside_declaration_counts() {
        // тело без отступов: `const` в скобках не начинает новое объявление
        assert_eq!(hidden("a.ts", "export function f() {\nconst x = @;\nreturn x;\n}\n"), Change::Body);
        // присваивание свойству символа вдали от объявления
        assert_ne!(hidden("a.ts", "export function f() {}\nexport const b = 1;\nf.limit = @;\n"), Change::Unchanged);
        assert_ne!(hidden("a.ts", "export function f() {}\nconst b = 1;\nObject.assign(f, {\n  limit: @,\n});\n"), Change::Unchanged);
        // тот же помощник из другого модуля
        assert_eq!(hidden("a.ts", "import { g } from './g@';\nexport function f() {\n  return g();\n}\n"), Change::Body);
        let old = "import { g } from './g';\nexport function f() {\n  return g();\n}\n";
        assert_eq!(change(old, &old.replace("{ g }", "{ g, h }"), "f"), Change::Unchanged);
    }

    #[test]
    fn export_known_before_under_other_form_is_not_added() {
        for old in [
            "function g() {}\nexport { g as f };\n",
            "export * from './f';\n",
            "module.exports = require('./f');\n",
            "const all = { f: 1 };\nexport default all;\n",
        ] {
            assert_eq!(change(old, "export function f() {}\n", "f"), Change::Signature, "{old}");
        }
        assert_eq!(change("export const a = 1;\n", "export const a = 1;\nexport function f() {}\n", "f"), Change::Added);
    }

    #[test]
    fn ambiguous_line_ends_slashes_and_strings_do_not_hide_code() {
        for body in [
            // конец строки для языка, но не для диффа
            "export function f(s) {\n  // x\u{2028}  g(@);\n}\n",
            "export function f(s) {\n  // x\r  g(@);\n}\n",
            // деление, похожее на регулярку, и регулярка, похожая на деление
            "export function f(s) {\n  s++ / 2; g('/*'); g(@); g('*/');\n}\n",
            "export function f(s) {\n  s.return / 2; g(@); // a / b\n}\n",
            "export function f(s) {\n  s! / 2 /* / */ + g(@) /* */;\n}\n",
            "export function f(s) {\n  if (s) / b // g(@)\n}\n",
            "export function f(s) {\n  return `${s++ / 2 + '`' + g(@)}`;\n}\n",
            // комментарий перед `/` не решает, регулярка ли это
            "export function f(s) {\n  s // =\n  / 2; g('/*', @); g('*/');\n}\n",
            // скобка в регулярке не закрывает функцию
            "export function f(s) {\n  if (s) /}/.test(s);\nconst x = @;\n  if (s) /{/.test(s);\n}\n",
        ] {
            assert_ne!(hidden("a.ts", body), Change::Unchanged, "{body}");
        }
        for body in [
            "export const f = () => <p>\n  it's {'//'} {g(@)}\n</p>;\n",
            "export function f() {\n  return <p>it's {x && <b>it's</b>}\n  {g(@)}</p>;\n}\n",
            "export function f() {\n  return <p>it's {`\nconst x = @;\n`} it's }</p>;\n}\n",
        ] {
            assert_ne!(hidden("a.tsx", body), Change::Unchanged, "{body}");
        }
        for body in [
            "def f(d):\n    return f\"\"\"{ \"\"\" # \"\"\" }\"\"\" + g(@)\n",
            "def f(d):\n    x = f\"\"\"{d[\"\"\"a\"\"\"]}\n    \"\"\"  # {g(@)}\n    return f\"{d['#']}\" + g(@)\n",
            "def f(d):\n    return rf\"\\{d[\"#\"]}\" + g(@)\n",
        ] {
            assert_ne!(hidden("a.py", body), Change::Unchanged, "{body}");
        }
    }

    #[test]
    fn import_source_with_from_in_path_is_compared() {
        for import in [
            "import { g } from './from@';\n",
            "import g from './a-from-@';\n",
            "import g = require('./g@');\n",
            "import { g } from './g' with { type: '@' };\n",
        ] {
            let body = format!("{import}export function f() {{\n  return g();\n}}\n");
            assert_eq!(hidden("a.ts", &body), Change::Body, "{import}");
        }
        for import in ["from .g@ import g\n", "from . import g@ as g\n", "import g@ as g\n", "from .g import (\n    g@ as g,\n)\n"] {
            let body = format!("{import}\ndef f():\n    return g()\n");
            assert_eq!(hidden("a.py", &body), Change::Body, "{import}");
        }
    }

    #[test]
    fn reserved_words_and_jsx_slashes_do_not_hide_code() {
        // деление и регулярка различаются словом перед `/`; скобка в регулярке не сбивает глубину
        for body in [
            "export function f(s) {\n  if (s) /}/.test(s);\nconst x = @;\n  if (s) /{/.test(s);\n}\n",
            "export function f(s) {\n  s instanceof /}/;\nconst x = @;\n  s instanceof /{/;\n}\n",
            "export function f(s) {\n  s . return / 2; g('/*', @); g('*/') / 3;\n}\n",
            "export function f(s) {\n  this.#return / 2; g('/*', @); g('*/') / 3;\n}\n",
            "export function f(s) {\n  g(...typeof /[/*]/, @); /* */\n}\n",
            "export function f(s) {\n  g(... typeof /[/*]/, @); /* */\n}\n",
            "export function f(s) {\n  1. in /a/*1;\n  s = `*/\n  // ${g(@)}`;\n}\n",
            "export function f(s) {\n  if (s) /a/*1;\n  s = `*/\n  // ${g(@)}`;\n}\n",
            "export function f(s) {\n  if (s) /a//1 + `\n  // ${g(@)}`;\n}\n",
            "export function f(s) {\n  1. in /[/*]/; g(@); /* */\n}\n",
            "export function f(s) {\n  s </}/;\nconst x = @;\n  s </{/;\n}\n",
            "export function f(s) {\n  s </b>}/;\nconst x = @;\n  s </b>{/;\n}\n",
            "export function f(s) {\n  if (s) />}/;\nconst x = @;\n  if (s) />{/;\n}\n",
        ] {
            for path in ["a.ts", "a.js", "a.tsx"] {
                assert_ne!(hidden(path, body), Change::Unchanged, "{path}: {body}");
            }
        }
        let page = "export function f() {\n  return <p><b>{x}</b><br /></p>;\n}\n";
        assert_eq!(change_in("a.tsx", page, &format!("{page}export const y = 1;\n"), "f"), Change::Unchanged);
    }

    #[test]
    fn python_continuation_in_indent_is_not_indent() {
        // отступ второй версии — 4, а не 8: вызов вышел из-под `if`
        let old = "def f(u):\n    if u:\n        log()\n        grant()\n";
        for cont in ["    \\\n   grant()\n", "    \\\n    grant()\n", "\\\n        grant()\n"] {
            let new = format!("def f(u):\n    if u:\n        log()\n{cont}");
            assert_ne!(change_in("a.py", old, &new, "f"), Change::Unchanged, "{new}");
        }
    }

    #[test]
    fn python_prefixes_and_star_imports() {
        for body in [
            "def f(d):\n    return\"{\" + g(@) + \"}\"\n",
            "def f(d):\n    return d if\"{\" else g(@) # }\"\n",
            "from .g@ import *\n\ndef f():\n    return g()\n",
            "from .g@ \\\n    import *\n\ndef f():\n    return g()\n",
            "from .g@ \\\nimport g\n\ndef f():\n    return g()\n",
            "from \\\n.g@ \\\nimport g\n\ndef f():\n    return g()\n",
            "\\\nfrom .g@ import g\n\ndef f():\n    return g()\n",
            "def f():\n    return g() + \\\nh(@)\n",
            "from .g@ import \\\n    *\n\ndef f():\n    return g()\n",
        ] {
            assert_ne!(hidden("a.py", body), Change::Unchanged, "{body}");
        }
    }

    #[test]
    fn jsx_text_does_not_split_function() {
        // во всех случаях `const x = …` в колонке 0 лежит внутри `f`
        for body in [
            "export function f(s) {\n  const a = <p>' {/'/.test(s)}\n  </p>;\nconst x = g(@);\n  const b = <p>{s && <b>' </b>} '</p>;\n  return x;\n}\n",
            "export function f(s) {\n  const a = <p>' {/}'/.test(s)}\n  </p>;\nconst x = g(@);\n  const b = <p>{s && <b>' </b>} '</p>;\n  return x;\n}\n",
            "export function f(s) {\n  const a = <p>' {/* }' */ s}\n  </p>;\nconst x = g(@);\n  const b = <p>{s && <b>' </b>} '</p>;\n  return x;\n}\n",
            "export function f(s) {\n  const a = <p>' {`'}`}\n  </p>;\nconst x = g(@);\n  const b = <p>{s && <b>' </b>} '</p>;\n  return x;\n}\n",
            "export function f(s) {\n  const a = <p>' <b title='}'></b></p>;\nconst x = g(@);\n  const b = <p>{s && <b>' </b>} '</p>;\n  return x;\n}\n",
            "export function f(s) {\n  const a = <p title=\"\n}\n\">a</p>;\nconst x = g(@);\n  const b = <p title=\"\n{\n\">b</p>;\n}\n",
            "export function f(s) {\n  const a = <p title=\"\\\" id=\"}\">a</p>;\nconst x = g(@);\n  const b = <p>{s && <b>' </b>} '</p>;\n}\n",
            "export function f(s) {\n  const a = <p>// {`\n}\nconst x = 1;\n`}</p>;\nconst y = g(@);\n}\n",
            "export function f(s) {\n  return `${<p>`;\n}\nconst x = @;\n`</p>}`;\n}\n",
            "export function f(s) {\n  const a = `${<p>' {`'}`}</p>}`;\n}\nconst x = @;\n`;\n}\n",
            "export const f = () => (<p>)\nconst x = {g(@)} (\n</p>);\n",
            "export const f = () => <p>a;\nconst x = {g(@)};\n</p>;\n",
        ] {
            for path in ["a.tsx", "a.js"] {
                assert_ne!(hidden(path, body), Change::Unchanged, "{path}: {body}");
            }
        }
    }

    #[test]
    fn line_break_in_block_comment_ends_statement() {
        for path in ["a.ts", "a.js", "a.tsx"] {
            for (old, new) in [("return /* */ g()", "return /*\n*/ g()"), ("return g()", "return /*\n*/ g()"), ("s /* */ ++\n  s", "s /*\n*/ ++\n  s")] {
                let body = |v: &str| format!("export function f(s) {{\n  {v};\n}}\n");
                assert_ne!(change_in(path, &body(old), &body(new), "f"), Change::Unchanged, "{path}: {new}");
            }
            for member in ["g", "*g", "#g", "[g]", "'g'"] {
                let class = |v: &str| format!("export class A {{\n  async{v}{member}() {{}}\n}}\n");
                assert_ne!(change_in(path, &class(" "), &class("\n  "), "A"), Change::Unchanged, "{path} {member}");
            }
        }
    }

    #[test]
    fn declaration_keyword_after_unfinished_line_is_not_a_boundary() {
        for body in [
            "export const f = /*\n*/function g() {\n  return h(@);\n};\n",
            "export const f =\nfunction g() {\n  return h(@);\n};\n",
            "export const f = a ||\nclass {\n  x = h(@);\n};\n",
            "export const f = () =>\nfunction g() {\n  return h(@);\n};\n",
            "export const f = typeof\nfunction g() {\n  return h(@);\n};\n",
            "export const f = a / b + // c / d\nfunction g() {\n  return h(@);\n};\n",
            "export const f = a >\nfunction g() {\n  return h(@);\n};\n",
        ] {
            for path in ["a.ts", "a.js"] {
                assert_ne!(hidden(path, body), Change::Unchanged, "{path}: {body}");
            }
        }
        let types = "export type F = Array<string>\nexport type G = 1\n";
        assert_eq!(change_in("a.ts", types, &types.replace('1', "2"), "F"), Change::Unchanged);
    }

    #[test]
    fn renamed_file_changes_import_path_of_its_exports() {
        let diff = "diff --git a/old.ts b/new.ts\nsimilarity index 90%\nrename from old.ts\nrename to new.ts\n--- a/old.ts\n+++ b/new.ts\n@@ -1,2 +1,2 @@\n export function f() {}\n-const y = 1;\n+const y = 2;\n";
        let map = IndexMap::from([("new.ts".to_string(), "### new.ts\n```\nexport function f() {}\nconst y = 2;\n```".to_string())]);
        let kind = |d: &str| classify_symbols(d, Some(&map), &["f".to_string()])["f"];
        assert_eq!(kind(diff), Change::Signature);
        assert_eq!(kind(&diff.replace("rename from old.ts\nrename to new.ts\n", "").replace("old.ts", "new.ts")), Change::Unchanged);
    }

    #[test]
    fn ordinary_components_are_parsed() {
        let page = "// a <b> {c}\nexport function f({ x }: P) {\n  // it's\n  const s = \"(\";\n  return (\n    <p title=\"a\">\n      {/* <b>it's</b> */}\n      <b>{x}</b> a (b)\n      <br />\n    </p>\n  );\n}\n";
        assert_eq!(change_in("a.tsx", page, &format!("{page}export const y = 1;\n"), "f"), Change::Unchanged);
        assert_eq!(change_in("a.tsx", page, &page.replace("it's", "its"), "f"), Change::Unchanged);
        assert_eq!(change_in("a.tsx", page, &page.replace("(b)", "(c)"), "f"), Change::Body);
    }

    #[test]
    fn long_line_with_slashes_is_not_scanned_quadratically() {
        for (path, part) in [("a.ts", " / a"), ("a.js", " / a"), ("a.js", "<b></b>"), ("a.tsx", "<b></b>")] {
            let line = |v: &str| format!("export function f(a) {{ return a{}; }}\nexport const y = {v};\n", part.repeat(200_000));
            assert_eq!(change_in(path, &line("1"), &line("2"), "f"), Change::Unknown, "{path} {part}");
        }
    }
}
