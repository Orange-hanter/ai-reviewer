//! Код, на который ссылается находка (RFC 25): тела вызываемых функций и строки подключения
//! маршрута для входа verifier'а.
//!
//! Ложное «проверки нет» чаще всего значит «проверка в другом файле». Здесь по находке
//! выбираются символы, от которых она зависит, и показывается их код. Символ ищется только по
//! импорту файла: одноимённая чужая функция в роли доказательства хуже, чем её отсутствие.
//!
//! Диск модуль не читает. Не хватает файла — его пути возвращаются в `needs`, вызывающий читает
//! их (`deps.readOutsideFile`) и зовёт ещё раз. Глубина — один шаг.
//!
//! Текст пишет автор PR, поэтому объявления, импорты и `.use(…)` ищутся по маске, где комментарии и
//! литералы стёрты (`contract::lex::mask`): закомментированная проверка — не доказательство. Файл
//! без однозначной маски и имя с двумя объявлениями пропускаются (`unresolved`). Конец объявления
//! определяется по отступу: ошибка стоит лишних или недостающих строк в показанном коде.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::rc::Rc;
use std::sync::OnceLock;

use indexmap::{IndexMap, IndexSet};
use regex::Regex;
use serde::{Deserialize, Serialize};

use crate::contract::lex::{mask, Lang};

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Candidate {
    /// Номер в списке кандидатов промпта.
    pub index: usize,
    pub file: String,
    pub line: usize,
    pub title: String,
    pub body: String,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Input {
    pub candidates: Vec<Candidate>,
    /// Путь → полный текст; `null` — файла нет.
    pub files: HashMap<String, Option<String>>,
    /// Пути, которые знает граф: по ним разрешаются алиасы (`@/…`).
    pub known: Vec<String>,
    /// Файл находки → файлы, которые его импортируют.
    pub importers: HashMap<String, Vec<String>>,
    /// ±строк, которые verifier и так видит вокруг находки.
    pub margin: usize,
    pub max_chars: usize,
}

#[derive(Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Metrics {
    pub candidates: usize,
    pub bodies: usize,
    pub mounts: usize,
    /// Не влезло в лимит.
    pub dropped: usize,
    /// Файл не прочитан или не разобран, объявление не найдено или неоднозначно.
    pub unresolved: usize,
    pub chars: usize,
}

#[derive(Debug, Default, Serialize)]
pub struct Output {
    pub text: String,
    pub metrics: Metrics,
    /// Файлы, которых не хватило.
    pub needs: Vec<String>,
}

/// ±строк вокруг находки, где собираются вызовы.
const NEAR: usize = 30;
/// Как далеко вверх искать начало обработчика маршрута.
const HANDLER_LOOKBACK: usize = 400;
/// Строк регистрации маршрута, где стоят его middleware.
const HANDLER_HEAD: usize = 6;
const BODY_LINES: usize = 60;
const LINE_CHARS: usize = 300;
const CANDIDATE_CHARS: usize = 4_000;
const MAX_IMPORT_LINES: usize = 60;
const MAX_MOUNTS: usize = 12;
const MAX_IMPORTERS: usize = 10;
const EXTS: [&str; 9] = ["ts", "tsx", "mts", "cts", "js", "jsx", "mjs", "cjs", "py"];

fn re(cell: &'static OnceLock<Regex>, pattern: &str) -> &'static Regex {
    cell.get_or_init(|| Regex::new(pattern).expect("регулярка callees"))
}

fn is_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_' || c == '$'
}

fn is_python(path: &str) -> bool {
    path.ends_with(".py")
}

fn is_code(path: &str) -> bool {
    path.rsplit_once('.').is_some_and(|(_, ext)| EXTS.contains(&ext))
}

fn indent(line: &str) -> usize {
    line.len() - line.trim_start().len()
}

#[derive(Debug, Clone, PartialEq)]
struct Import {
    spec: String,
    /// Имя в модуле; `*` — пространство имён, `default` — экспорт по умолчанию.
    name: String,
}

/// Файл построчно: как есть и с маской; строки и символы в них совпадают.
struct Source<'a> {
    lines: Vec<&'a str>,
    code: Vec<String>,
}

impl<'a> Source<'a> {
    fn new(path: &str, text: &'a str) -> Option<Self> {
        let code: Vec<String> = mask(text, Lang::of(path))?.split('\n').map(str::to_string).collect();
        Some(Source { lines: text.split('\n').collect(), code })
    }

    /// Код ли непробельный символ с байтовой позицией `at` в строке `line`.
    fn is_live(&self, line: usize, at: usize) -> bool {
        let raw = self.lines[line];
        let ch = raw[at..].chars().next().filter(|ch| !ch.is_whitespace());
        ch.is_some() && self.code[line].chars().nth(raw[..at].chars().count()) == ch
    }

    /// Строка без комментариев; литералы на месте.
    fn uncommented(&self, line: usize) -> String {
        let pairs = self.lines[line].chars().zip(self.code[line].chars());
        pairs.map(|(raw, code)| if code == ' ' { ' ' } else { raw }).collect()
    }
}

/// Локальное имя → откуда оно импортировано. Имя, связанное с двумя модулями, получает пустой
/// `spec`: пути для него нет.
fn imports(src: &Source, python: bool) -> HashMap<String, Import> {
    static JS: OnceLock<Regex> = OnceLock::new();
    static REQUIRE: OnceLock<Regex> = OnceLock::new();
    static PY: OnceLock<Regex> = OnceLock::new();
    let lines = &src.lines;
    let mut out = HashMap::new();
    let mut add = |local: &str, name: &str, spec: &str| {
        if !local.is_empty() && local.chars().all(is_word) {
            let import = Import { spec: spec.to_string(), name: name.to_string() };
            let known = out.entry(local.to_string()).or_insert_with(|| import.clone());
            if *known != import {
                known.spec.clear();
            }
        }
    };
    let mut i = 0;
    while i < lines.len() {
        let line = lines[i];
        let start = i;
        i += 1;
        // место, которое обязано быть кодом, а не комментарием или литералом
        let opens = match (python, line.starts_with("import"), line.find("require(")) {
            (true, ..) => line.starts_with("from ").then_some(0),
            (false, true, _) => Some(0),
            (false, false, at) => at,
        };
        if line.len() > 2_000 || !opens.is_some_and(|at| src.is_live(start, at) && src.is_live(start, indent(line))) {
            continue;
        }
        let mut stmt = src.uncommented(start).trim().to_string();
        let done = |s: &str| if python { !s.contains('(') || s.contains(')') } else { s.contains('\'') || s.contains('"') };
        while !done(&stmt) && i < lines.len() && i - start < MAX_IMPORT_LINES {
            stmt.push(' ');
            stmt.push_str(src.uncommented(i).trim());
            i += 1;
        }
        let mut required = false;
        let (clause, spec) = if python {
            let Some(m) = re(&PY, r"^from\s+([.\w]+)\s+import\s+\(?([^)#]*)").captures(&stmt) else { continue };
            (m[2].to_string(), m[1].to_string())
        } else if let Some(m) = re(&JS, r#"^import\s+(?:type\s+)?(.*?)\s*from\s*['"]([^'"]+)['"]"#).captures(&stmt) {
            (m[1].to_string(), m[2].to_string())
        } else if let Some(m) = re(&REQUIRE, r#"^(?:const|let|var)\s+(.+?)\s*=\s*require\(\s*['"]([^'"]+)['"]\s*\)"#).captures(&stmt) {
            required = true;
            (m[1].replace(':', " as "), m[2].to_string())
        } else {
            continue;
        };
        let (head, list) = match (python, clause.split_once('{')) {
            (true, _) => ("", clause.as_str()),
            (false, Some((h, l))) => (h, l.split('}').next().unwrap_or("")),
            (false, None) => (clause.as_str(), ""),
        };
        for part in head.split(',').map(str::trim) {
            match part.strip_prefix('*') {
                Some(ns) => add(ns.trim().trim_start_matches("as").trim(), "*", &spec),
                None => add(part, if required { "*" } else { "default" }, &spec),
            }
        }
        for part in list.split(',') {
            let w: Vec<&str> = part.split_whitespace().filter(|w| *w != "as" && *w != "type").collect();
            if let (Some(name), Some(local)) = (w.first(), w.last()) {
                add(local, name, &spec);
            }
        }
    }
    out
}

/// Где может лежать модуль. Каждая группа — одно место: два существующих файла в ней значат, что
/// ответ зависит от сборки, а не от текста импорта. Следующая группа — запасная (`x/index.ts`).
/// Пакет и неизвестный алиас — пусто.
fn module_paths(importer: &str, spec: &str, known: &HashSet<&str>) -> Vec<Vec<String>> {
    let with_exts = |base: &str| -> Vec<Vec<String>> {
        let ext = base.rsplit_once('.').map(|(_, e)| e).filter(|e| EXTS.contains(e));
        let stem = ext.map_or(base, |e| &base[..base.len() - e.len() - 1]);
        let all = |exts: &[&str]| exts.iter().map(|e| format!("{stem}.{e}")).collect::<Vec<_>>();
        match ext {
            // `./x.js` в TypeScript — это `x.ts`
            Some("js") => vec![all(&["js", "ts", "tsx"])],
            Some("mjs") => vec![all(&["mjs", "mts"])],
            Some("cjs") => vec![all(&["cjs", "cts"])],
            Some("jsx") => vec![all(&["jsx", "tsx"])],
            Some(e) => vec![all(&[e])],
            None => vec![
                all(&["ts", "tsx", "js", "mjs", "jsx"]),
                ["ts", "tsx", "js"].iter().map(|e| format!("{base}/index.{e}")).collect(),
            ],
        }
    };
    let mut dir: Vec<&str> = importer.split('/').collect();
    dir.pop();
    if is_python(importer) {
        let dots = spec.chars().take_while(|&c| c == '.').count();
        let rest = spec[dots..].replace('.', "/");
        if rest.is_empty() {
            return Vec::new();
        }
        for _ in 1..dots {
            if dir.pop().is_none() {
                return Vec::new();
            }
        }
        // без точек модуль лежит рядом с файлом либо от корня репозитория
        let near = dir.iter().copied().chain([rest.as_str()]).collect::<Vec<_>>().join("/");
        let bases: IndexSet<String> = if dots == 0 { [near, rest].into() } else { [near].into() };
        vec![bases.iter().flat_map(|b| [format!("{b}.py"), format!("{b}/__init__.py")]).collect()]
    } else if spec.starts_with('.') {
        for seg in spec.split('/') {
            match seg {
                "" | "." => {}
                ".." => {
                    if dir.pop().is_none() {
                        return Vec::new();
                    }
                }
                s => dir.push(s),
            }
        }
        with_exts(&dir.join("/"))
    } else if let Some(rest) = ["@/", "~/", "#/"].iter().find_map(|p| spec.strip_prefix(p)) {
        // Корень алиаса задан в tsconfig; берём файл графа с таким хвостом, если он один.
        let tails: Vec<String> = with_exts(rest).concat().iter().map(|t| format!("/{t}")).collect();
        let hits: BTreeSet<&str> = known.iter().copied().filter(|k| tails.iter().any(|t| k.ends_with(t.as_str()))).collect();
        if hits.len() == 1 { vec![hits.iter().map(|s| s.to_string()).collect()] } else { Vec::new() }
    } else {
        Vec::new()
    }
}

/// Объявление на строке `decl` видно на строке `at`: между ними нет строки с меньшим отступом, то
/// есть блок объявления не закрылся. Иначе `const id` из соседнего обработчика сошёл бы за свой.
fn in_scope(lines: &[String], decl: usize, at: usize) -> bool {
    let base = indent(&lines[decl]);
    base == 0 || lines[decl.min(at)..=decl.max(at)].iter().all(|l| l.trim().is_empty() || indent(l) >= base)
}

/// Строка (с 0), где объявлено имя: видимое на строке `at` либо, без неё, экспорт модуля —
/// только верхний уровень. Из видимых берётся самое вложенное; два на одном уровне — `None`.
/// `lines` — маска: объявление в комментарии или шаблоне не находится.
fn find_decl(lines: &[String], name: &str, python: bool, at: Option<usize>) -> Option<usize> {
    static DEFAULT: OnceLock<Regex> = OnceLock::new();
    if name == "default" {
        let line = lines.iter().position(|l| l.starts_with("export default "))?;
        let m = re(&DEFAULT, r"^export default ([\w$]+)\s*;?\s*$").captures(&lines[line]);
        return m.and_then(|m| find_decl(lines, &m[1], python, at)).or(Some(line));
    }
    let n = regex::escape(name);
    let pattern = if python {
        format!(r"^\s*(?:(?:async\s+)?(?:def|class)\s+{n}\b|{n}\s*(?::[^=]*)?=[^=])")
    } else {
        format!(
            r"^\s*(?:export\s+)?(?:default\s+)?(?:declare\s+)?(?:abstract\s+)?(?:async\s+)?(?:function\s*\*?|class|const|let|var|type|interface|enum)\s+{n}(?:[^\w$]|$)"
        )
    };
    let decl = Regex::new(&pattern).ok()?;
    let visible = |i: usize| at.map_or(indent(&lines[i]) == 0, |at| in_scope(lines, i, at));
    let hits: Vec<usize> =
        (0..lines.len()).filter(|&i| lines[i].len() < 2_000 && decl.is_match(&lines[i]) && visible(i)).collect();
    // тип с именем значения и перегрузки TypeScript (сигнатуры без тела) уступают реализации
    let secondary = |i: &usize| {
        let (l, last) = (lines[*i].trim(), lines[decl_end(lines, *i)].trim());
        l.contains("function") && last.ends_with(';') && !last.starts_with('}') || l.split_whitespace().take(3).any(|w| w == "type" || w == "interface")
    };
    let main: Vec<usize> = hits.iter().copied().filter(|i| !secondary(i)).collect();
    if main.is_empty() {
        return hits.first().copied();
    }
    let depth = main.iter().map(|&i| indent(&lines[i])).max()?;
    let mut inner = main.into_iter().filter(|&i| indent(&lines[i]) == depth);
    inner.next().filter(|_| inner.next().is_none())
}

/// Последняя строка объявления (с 0): дальше идёт строка с тем же или меньшим отступом, которая
/// не закрывает скобку.
fn decl_end<S: AsRef<str>>(lines: &[S], start: usize) -> usize {
    let base = indent(lines[start].as_ref());
    let mut end = start;
    for (i, line) in lines.iter().map(AsRef::as_ref).enumerate().skip(start + 1) {
        if line.trim().is_empty() {
            continue;
        }
        if indent(line) > base {
            end = i;
            continue;
        }
        if !line.trim_start().starts_with(['}', ')', ']']) {
            break;
        }
        end = i;
        // `}: Props) {`, `) => {`, `} else {`, `): number:` — объявление продолжается
        if !line.trim_end().ends_with(['{', '(', '[', ':', '>']) {
            break;
        }
    }
    end
}

/// Идентификаторы строки: (имя, владелец перед точкой, стоит ли за именем вызов).
fn idents(line: &str) -> Vec<(&str, Option<&str>, bool)> {
    static ID: OnceLock<Regex> = OnceLock::new();
    if line.len() > 2_000 {
        return Vec::new();
    }
    let mut out: Vec<(&str, Option<&str>, bool)> = Vec::new();
    let mut prev: Option<regex::Match> = None;
    for m in re(&ID, r"[A-Za-z_$][\w$]*").find_iter(line) {
        let before = line[..m.start()].trim_end();
        let owner = if before.ends_with('.') && !before.ends_with("..") {
            Some(prev.filter(|p| p.end() + 1 == m.start()).map_or("", |p| p.as_str()))
        } else {
            None
        };
        let after = line[m.end()..].trim_start();
        out.push((m.as_str(), owner, after.starts_with('(') || (after.starts_with('<') && after.contains(">("))));
        prev = Some(m);
    }
    out
}

struct Item {
    key: String,
    text: String,
    mount: bool,
}

struct Ctx<'a> {
    input: &'a Input,
    known: HashSet<&'a str>,
    needs: IndexSet<String>,
    sources: HashMap<String, Option<Rc<Source<'a>>>>,
    dropped: usize,
    unresolved: usize,
}

impl<'a> Ctx<'a> {
    /// Единственный существующий файл первой непустой группы. `None` — чего-то ещё не читали (пути
    /// попали в `needs`), файла нет, их несколько либо он не разобран.
    fn read(&mut self, groups: Vec<Vec<String>>) -> Option<(String, Rc<Source<'a>>)> {
        let input: &'a Input = self.input;
        let mut found = None;
        for group in &groups {
            let missing: Vec<&String> = group.iter().filter(|p| !input.files.contains_key(*p)).collect();
            if !missing.is_empty() {
                self.needs.extend(missing.into_iter().cloned());
                break;
            }
            let hits: Vec<_> = group.iter().filter_map(|p| Some((p, input.files.get(p)?.as_deref()?))).collect();
            if !hits.is_empty() {
                found = (hits.len() == 1).then(|| hits[0]);
                break;
            }
        }
        let source = found.and_then(|(path, text)| {
            let source = self.sources.entry(path.clone()).or_insert_with(|| Source::new(path, text).map(Rc::new)).clone();
            source.map(|s| (path.clone(), s))
        });
        if source.is_none() {
            self.unresolved += 1;
        }
        source
    }

    fn candidate(&mut self, c: &Candidate) -> Vec<Item> {
        if !is_code(&c.file) || c.line == 0 {
            return Vec::new();
        }
        let Some((_, source)) = self.read(vec![vec![c.file.clone()]]) else { return Vec::new() };
        let src = &source.lines;
        if c.line > src.len() {
            return Vec::new();
        }
        let at = c.line - 1;
        let python = is_python(&c.file);
        let imported = imports(&source, python);
        let handler = if python { None } else { handler_start(&source, at) };

        let mut items = self.mounts(c, src, at, handler);
        let mut spent: usize = items.iter().map(|i| i.text.len()).sum();
        let mut seen: HashSet<String> = HashSet::new();
        for (name, member) in names(c, src, at, handler, &imported, python) {
            let label = member.as_deref().map_or(name.clone(), |m| format!("{name}.{m}"));
            if !seen.insert(label.clone()) {
                continue;
            }
            let found = match imported.get(&name) {
                Some(imp) => {
                    let paths = module_paths(&c.file, &imp.spec, &self.known);
                    if paths.is_empty() {
                        continue; // пакет или неизвестный алиас
                    }
                    let target = member.as_deref().unwrap_or(&imp.name);
                    if target == "*" {
                        continue;
                    }
                    let Some((path, found)) = self.read(paths) else { continue };
                    let decl = find_decl(&found.code, target, is_python(&path), None);
                    if decl.is_none() {
                        self.unresolved += 1;
                    }
                    decl.map(|d| (path, found, d))
                }
                None if member.is_none() => find_decl(&source.code, &name, python, Some(at))
                    // уже в окне verifier'а либо сама функция находки
                    .filter(|&d| {
                        let end = decl_end(src, d);
                        let visible = d + self.input.margin >= at && end <= at + self.input.margin;
                        !visible && !(d <= at && at <= end)
                    })
                    .map(|d| (c.file.clone(), Rc::clone(&source), d)),
                None => None,
            };
            let Some((path, from, d)) = found else { continue };
            let text = render(&label, &path, &from.lines, d);
            if spent + text.len() > CANDIDATE_CHARS {
                self.dropped += 1;
                continue;
            }
            spent += text.len();
            items.push(Item { key: format!("{path}:{d}"), text, mount: false });
        }
        items
    }

    /// Строки `.use('<префикс>', …)` в файлах, импортирующих модуль находки: префикс накрывает
    /// её маршрут либо подключается сам модуль. Порядок строк — порядок middleware.
    fn mounts(&mut self, c: &Candidate, src: &[&str], at: usize, handler: Option<usize>) -> Vec<Item> {
        static ROUTE: OnceLock<Regex> = OnceLock::new();
        static USE: OnceLock<Regex> = OnceLock::new();
        let route = re(&ROUTE, r#"['"`](/[\w\-/:.]{2,})['"`]"#);
        let near = at.saturating_sub(NEAR)..(at + NEAR + 1).min(src.len());
        let head = handler.map_or(0..0, |h| h..(h + HANDLER_HEAD).min(src.len()));
        let routes: HashSet<&str> =
            head.chain(near).flat_map(|i| route.captures_iter(src[i])).filter_map(|m| m.get(1)).map(|m| m.as_str()).collect();
        if routes.is_empty() {
            return Vec::new();
        }
        let importers: Vec<String> =
            self.input.importers.get(&c.file).into_iter().flatten().filter(|p| is_code(p)).take(MAX_IMPORTERS).cloned().collect();
        let mut out = Vec::new();
        for path in importers {
            let Some((path, from)) = self.read(vec![vec![path]]) else { continue };
            let own: HashSet<String> = imports(&from, false)
                .into_iter()
                .filter(|(_, imp)| module_paths(&path, &imp.spec, &self.known).concat().contains(&c.file))
                .map(|(local, _)| local)
                .collect();
            let hits: Vec<String> = from
                .lines
                .iter()
                .enumerate()
                .filter(|(i, l)| {
                    let Some(m) = re(&USE, r#"\.use\(\s*['"`](/[^'"`]*)['"`]"#).captures(l) else { return false };
                    if !from.is_live(*i, m.get(0).map_or(0, |m| m.start())) {
                        return false;
                    }
                    let prefix = m[1].trim_end_matches('/');
                    routes.iter().any(|r| r.strip_prefix(prefix).is_some_and(|rest| rest.is_empty() || rest.starts_with('/')))
                        || idents(l).iter().any(|(n, owner, _)| owner.is_none() && own.contains(*n))
                })
                .map(|(i, l)| format!("{}: {}", i + 1, clip(l.trim())))
                .take(MAX_MOUNTS)
                .collect();
            if !hits.is_empty() {
                out.push(Item {
                    key: format!("{path}:use:{}", c.file),
                    text: format!("Middleware and routers mounted in {path} (in registration order):\n{}", hits.join("\n")),
                    mount: true,
                });
            }
        }
        out
    }
}

/// Строка, где зарегистрирован обработчик маршрута, внутри которого находка.
fn handler_start(src: &Source, at: usize) -> Option<usize> {
    static ROUTE: OnceLock<Regex> = OnceLock::new();
    let route = re(&ROUTE, r"\b(?:app|\w*[rR]outer)\.(?:get|post|put|patch|delete)\(");
    let h = (at.saturating_sub(HANDLER_LOOKBACK)..=at).rev().find(|&i| route.is_match(&src.code[i]))?;
    (decl_end(&src.lines, h) >= at).then_some(h)
}

/// Символы, от которых зависит находка, по убыванию важности: (имя, метод пространства имён).
fn names(
    c: &Candidate,
    src: &[&str],
    at: usize,
    handler: Option<usize>,
    imported: &HashMap<String, Import>,
    python: bool,
) -> IndexSet<(String, Option<String>)> {
    static FENCE: OnceLock<Regex> = OnceLock::new();
    static INPUT: OnceLock<Regex> = OnceLock::new();
    let mut out: IndexSet<(String, Option<String>)> = IndexSet::new();
    let namespace = |n: &str| imported.get(n).is_some_and(|i| i.name == "*");
    let mut take = |line: &str, calls_only: bool| {
        for (name, owner, call) in idents(line) {
            match owner {
                None if call || !calls_only => {
                    out.insert((name.to_string(), None));
                }
                Some(ns) if call && namespace(ns) => {
                    out.insert((ns.to_string(), Some(name.to_string())));
                }
                _ => {}
            }
        }
    };

    // 1. Названы в находке. Обычное слово (`request`) кодом не считаем: нужен регистр, `_` или вызов.
    let text = format!("{}\n{}", c.title, c.body);
    let prose = re(&FENCE, r"(?s)```.*?(?:```|$)").replace_all(&text, " ").replace('`', " ");
    for (name, owner, call) in prose.split('\n').flat_map(idents) {
        let code = call || name.contains('_') || name.chars().skip(1).any(char::is_uppercase);
        if owner.is_none() && code {
            take(name, false);
        }
    }
    // 2. Разбор входа и middleware маршрута.
    if let Some(h) = handler {
        for line in src[h..=at].iter().filter(|l| re(&INPUT, r"\breq\.(?:body|query|params)\b").is_match(l)) {
            take(line, true);
        }
        for line in &src[h..=at.min(h + HANDLER_HEAD - 1)] {
            if !line.trim_start().starts_with("//") {
                take(line, false);
            }
        }
    }
    // 3. Вызовы рядом, от ближних к дальним.
    for d in 0..=NEAR {
        for i in [at.checked_sub(d), (d > 0).then_some(at + d)].into_iter().flatten().filter(|&i| i < src.len()) {
            let comment = if python { "#" } else { "//" };
            if !src[i].trim_start().starts_with(comment) {
                take(src[i], true);
            }
        }
    }
    out
}

fn clip(line: &str) -> String {
    if line.chars().count() <= LINE_CHARS {
        return line.to_string();
    }
    format!("{}…", line.chars().take(LINE_CHARS).collect::<String>())
}

fn render(name: &str, path: &str, lines: &[&str], start: usize) -> String {
    let end = decl_end(lines, start);
    let shown = end.min(start + BODY_LINES - 1);
    let mut body: Vec<String> = lines[start..=shown].iter().map(|l| clip(l)).collect();
    if shown < end {
        body.push(format!("… (lines {}–{} not shown)", shown + 2, end + 1));
    }
    format!("`{name}` — {path}:{}\n{}", start + 1, body.join("\n"))
}

pub fn callee_context(input: &Input) -> Output {
    let mut ctx = Ctx {
        input,
        known: input.known.iter().map(String::as_str).collect(),
        needs: IndexSet::new(),
        sources: HashMap::new(),
        dropped: 0,
        unresolved: 0,
    };
    let per: Vec<(usize, Vec<Item>)> = input.candidates.iter().map(|c| (c.index, ctx.candidate(c))).collect();

    // Общий лимит делится по кругу: сначала самое важное у каждой находки. Один и тот же код
    // показывается один раз, с номерами всех находок, которым он нужен.
    let mut shown: IndexMap<&str, (&Item, BTreeSet<usize>)> = IndexMap::new();
    let mut metrics = Metrics { candidates: input.candidates.len(), dropped: ctx.dropped, unresolved: ctx.unresolved, ..Metrics::default() };
    for rank in 0..per.iter().map(|(_, items)| items.len()).max().unwrap_or(0) {
        for (index, items) in &per {
            let Some(item) = items.get(rank) else { continue };
            if let Some((_, used)) = shown.get_mut(item.key.as_str()) {
                used.insert(*index);
            } else if metrics.chars + item.text.len() > input.max_chars {
                metrics.dropped += 1;
            } else {
                metrics.chars += item.text.len();
                if item.mount {
                    metrics.mounts += 1;
                } else {
                    metrics.bodies += 1;
                }
                shown.insert(&item.key, (item, BTreeSet::from([*index])));
            }
        }
    }
    let text = shown
        .values()
        .map(|(item, used)| {
            let list = used.iter().map(usize::to_string).collect::<Vec<_>>().join(", ");
            format!("[candidates: {list}] {}", item.text)
        })
        .collect::<Vec<_>>()
        .join("\n\n");
    Output { text, metrics, needs: ctx.needs.into_iter().collect() }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ROUTE: &str = "import { rateLimit } from './rateLimit.js';\nimport { parseBatch } from './body.js';\nimport * as audit from './audit.js';\nimport express from 'express';\n\nexport function register(app) {\n  app.post(\n    '/api/pos/telemetry',\n    telemetryAuth,\n    async (req, res) => {\n      const parsed = parseBatch(req.body);\n      audit.record(parsed);\n      res.json({ ok: true });\n    },\n  );\n}\n";
    const SERVER: &str = "import * as telemetry from './server/telemetry.js';\napp.use('/api/pos/telemetry', rateLimit({ max: 120 }));\napp.use('/api/other', other);\napp.use('/api/pos/tele', no);\ntelemetry.register(app);\n";

    fn candidate(file: &str, line: usize, title: &str) -> Candidate {
        Candidate { index: 0, file: file.into(), line, title: title.into(), body: String::new() }
    }

    fn input(candidates: Vec<Candidate>, files: &[(&str, &str)]) -> Input {
        Input {
            candidates,
            files: files.iter().map(|(p, t)| (p.to_string(), Some(t.to_string()))).collect(),
            margin: 80,
            max_chars: 12_000,
            ..Input::default()
        }
    }

    /// Как `collectCallees`: чего нет в `inp.files`, того нет и на диске.
    fn run(inp: &mut Input) -> Output {
        loop {
            let out = callee_context(inp);
            if out.needs.is_empty() {
                return out;
            }
            inp.files.extend(out.needs.into_iter().map(|p| (p, None)));
        }
    }

    #[test]
    fn missing_files_are_requested_then_shown() {
        let mut inp = input(vec![candidate("app/server/telemetry.ts", 9, "No rate limit")], &[]);
        inp.importers = HashMap::from([("app/server/telemetry.ts".to_string(), vec!["app/server.ts".to_string()])]);
        assert_eq!(callee_context(&inp).needs, ["app/server/telemetry.ts"]);

        inp.files.insert("app/server/telemetry.ts".into(), Some(ROUTE.into()));
        let out = callee_context(&inp);
        assert!(out.needs.contains(&"app/server.ts".to_string()), "{:?}", out.needs);
        assert!(["ts", "js"].iter().all(|e| out.needs.contains(&format!("app/server/body.{e}"))));
        assert!(!out.needs.iter().any(|p| p.contains("express")), "пакет не ищем: {:?}", out.needs);

        inp.files.insert("app/server.ts".into(), Some(SERVER.into()));
        inp.files.insert("app/server/body.ts".into(), Some("const MAX = 3;\nexport function parseBatch(raw) {\n  if (!raw) return null;\n  return raw;\n}\nexport const other = 1;\n".into()));
        inp.files.insert("app/server/audit.ts".into(), Some("export const record = (x) => {\n  log(x);\n};\n".into()));
        let out = run(&mut inp);
        assert!(out.text.contains("2: app.use('/api/pos/telemetry', rateLimit({ max: 120 }));"), "{}", out.text);
        assert!(!out.text.contains("/api/other") && !out.text.contains("/api/pos/tele'"), "{}", out.text);
        assert!(out.text.contains("`parseBatch` — app/server/body.ts:2\nexport function parseBatch(raw) {\n  if (!raw) return null;\n  return raw;\n}"));
        assert!(out.text.contains("`audit.record` — app/server/audit.ts:1"), "{}", out.text);
        assert!(!out.text.contains("other = 1") && !out.text.contains("MAX = 3"));
        assert_eq!((out.metrics.bodies, out.metrics.mounts, out.metrics.unresolved), (2, 1, 0), "{}", out.text);
    }

    #[test]
    fn mounted_router_is_shown_by_its_import() {
        let router = "export const posRouter = Router();\nposRouter.get('/orders', (req, res) => {\n  res.json([]);\n});\n";
        let server = "import { posRouter } from './pos.js';\napp.use('/api/pos', requireAuth, posRouter);\napp.use('/api/x', y);\n";
        let mut inp = input(vec![candidate("src/pos.ts", 3, "No auth")], &[("src/pos.ts", router), ("src/server.ts", server)]);
        inp.importers = HashMap::from([("src/pos.ts".to_string(), vec!["src/server.ts".to_string()])]);
        let text = run(&mut inp).text;
        assert!(text.contains("2: app.use('/api/pos', requireAuth, posRouter);") && !text.contains("/api/x"), "{text}");
    }

    #[test]
    fn mention_comes_first_and_ordinary_words_are_not_symbols() {
        let src = "import { checkRange } from './range';\nimport { near } from './near';\nconst request = 1;\nnear();\n";
        let mut inp = input(
            vec![candidate("src/a.ts", 4, "The request skips `checkRange`")],
            &[("src/a.ts", src), ("src/range.ts", "export function checkRange() {\n  return 1;\n}\n"), ("src/near.ts", "export function near() {\n  return 2;\n}\n")],
        );
        inp.max_chars = 80;
        let out = run(&mut inp);
        assert!(out.text.contains("`checkRange`") && !out.text.contains("`near`") && !out.text.contains("`request`"), "{}", out.text);
        assert_eq!(out.metrics.dropped, 1);
    }

    #[test]
    fn input_parser_far_above_is_found() {
        let filler = "      step();\n".repeat(80);
        let src = format!("import {{ parsePay }} from './pay.js';\napp.post('/pay', async (req, res) => {{\n      const p = parsePay(req.body);\n{filler}      res.json(p);\n}});\n");
        let mut inp = input(vec![candidate("src/a.ts", 84, "Leaks")], &[("src/a.ts", &src), ("src/pay.ts", "export function parsePay(raw) {\n  return raw;\n}\n")]);
        assert!(run(&mut inp).text.contains("`parsePay` — src/pay.ts:1"));
        // обработчик, который кончился выше находки, — не её
        let after = format!("{src}{}export function g() {{\n  other();\n}}\n", "\n".repeat(40));
        let mut inp = input(vec![candidate("src/a.ts", 128, "x")], &[("src/a.ts", &after), ("src/pay.ts", "export function parsePay() {}\n")]);
        assert!(!run(&mut inp).text.contains("parsePay"));
    }

    #[test]
    fn visible_code_is_not_repeated_and_shared_body_is_shown_once() {
        let src = "import { shared } from './s';\nfunction local() {\n  return 1;\n}\nlocal();\nshared();\nshared();\n";
        let mut second = candidate("src/a.ts", 7, "x");
        second.index = 3;
        let mut inp = input(vec![candidate("src/a.ts", 6, "x"), second], &[("src/a.ts", src), ("src/s.ts", "export const shared = () => 1;\n")]);
        let out = run(&mut inp);
        assert_eq!(out.text, "[candidates: 0, 3] `shared` — src/s.ts:1\nexport const shared = () => 1;");
    }

    #[test]
    fn commented_out_code_is_not_evidence() {
        let route = "import { guard } from './guard';\n/*\nimport { guard } from './decoy';\n*/\napp.post('/api/pos/pay', (req, res) => {\n  guard(req.body);\n});\n";
        let show = |guard: &str, server: &str| {
            let mut inp = input(
                vec![candidate("src/a.ts", 6, "x")],
                &[("src/a.ts", route), ("src/guard.ts", guard), ("src/server.ts", server)],
            );
            inp.importers = HashMap::from([("src/a.ts".to_string(), vec!["src/server.ts".to_string()])]);
            run(&mut inp)
        };
        let live = "export function guard(raw) {\n  return raw;\n}\n";
        let decoy = "export function guard(raw) {\n  if (!raw) throw new Error();\n}\n";
        for file in [
            format!("/*\n{decoy}*/\n{live}"),
            format!("const doc = `\n{decoy}`;\n{live}"),
            format!("const doc = `${{`\n{decoy}`}}`;\n{live}"),
        ] {
            let out = show(&file, "");
            assert!(out.text.contains("return raw;") && !out.text.contains("throw"), "{file}\n→ {}", out.text);
            assert!(!out.needs.iter().any(|p| p.contains("decoy")), "{:?}", out.needs);
        }
        // два живых объявления или незакрытый шаблон — не угадываем
        for file in [format!("{decoy}{live}"), format!("const a = `;\n{live}")] {
            let out = show(&file, "");
            assert_eq!((out.text.as_str(), out.metrics.unresolved), ("", 1), "{file}");
        }
        let server = "/*\napp.use('/api/pos', a);\n*/\n// app.use('/api/pos', b);\nconst s = `\napp.use('/api/pos', c);\n`;\napp.use('/api/пос', x); app.use('/api/pos', d);\napp.use('/api/pos', e);\n";
        let text = show(live, server).text;
        assert!(text.contains("9: app.use('/api/pos', e);"), "{text}");
        assert!(!["a);", "b);", "c);"].iter().any(|s| text.contains(&format!("'/api/pos', {s}"))), "{text}");
    }

    #[test]
    fn commented_out_import_does_not_redirect() {
        let good = "export function guard() {\n  live();\n}\n";
        let bad = "export function guard() {\n  decoy();\n}\n";
        let text = |head: &str| {
            let src = format!("{head}\nguard();\n");
            let at = src.lines().count();
            let mut inp = input(vec![candidate("src/a.ts", at, "x")], &[("src/a.ts", &src), ("src/good.ts", good), ("src/bad.ts", bad)]);
            run(&mut inp).text
        };
        for head in [
            "const { guard } = require('./good');\n/*\n  const { guard } = require('./bad');\n*/",
            "import { // } from './bad'\n  guard } from './good';",
            "import { /* } from './bad' */ guard } from './good';",
            "import {\n  guard, /* x\n  } from './bad' */\n} from './good';",
            "const doc = \"const { guard } = require('./bad')\";\nimport { guard } from './good';",
        ] {
            let text = text(head);
            assert!(text.contains("live();") && !text.contains("decoy"), "{head}\n→ {text}");
        }
        // имя связано с двумя модулями — не выбираем
        assert_eq!(text("import { guard } from './good';\n  const { guard } = require('./bad');"), "");
    }

    #[test]
    fn local_names_respect_scope() {
        let gap = "\n".repeat(90);
        let src = format!("function a() {{\n  const id = one();\n}}\nfunction b() {{\n  const pct = two();\n{gap}  use(id(), pct());\n}}\n");
        let mut inp = input(vec![candidate("src/a.ts", 96, "x")], &[("src/a.ts", &src)]);
        let text = run(&mut inp).text;
        assert!(text.contains("const pct = two();") && !text.contains("const id"), "{text}");
    }

    #[test]
    fn alias_needs_single_known_file() {
        let src = "import { price } from '@/lib/price';\nprice();\n";
        let mut inp = input(vec![candidate("app/client/src/a.tsx", 2, "x")], &[("app/client/src/a.tsx", src)]);
        assert!(callee_context(&inp).needs.is_empty());
        inp.known = vec!["app/client/src/lib/price.ts".into()];
        assert_eq!(callee_context(&inp).needs, ["app/client/src/lib/price.ts"]);
        inp.known.push("app/admin/src/lib/price.ts".into());
        assert!(callee_context(&inp).needs.is_empty(), "два кандидата — не угадываем");
    }

    #[test]
    fn long_body_is_cut_with_marker() {
        let long = format!("export function big(\n  a,\n) {{\n{}}}\nexport const z = 1;\n", "  a();\n".repeat(100));
        let mut inp = input(vec![candidate("src/a.ts", 2, "x")], &[("src/a.ts", "import { big } from './b';\nbig();\n"), ("src/b.ts", &long)]);
        let text = run(&mut inp).text;
        assert!(text.ends_with("… (lines 61–104 not shown)"), "{text}");
    }

    #[test]
    fn python_and_multiline_imports() {
        let src = "from .guard import (\n    nested,\n    other as alias,\n)\n\ndef f():\n    return nested(alias())\n";
        let mut inp = input(
            vec![candidate("ops/hook.py", 7, "x")],
            &[("ops/hook.py", src), ("ops/guard.py", "def nested(x):\n    if x:\n        return 1\n\n    return 2\n\n\ndef other():\n    pass\n")],
        );
        let text = run(&mut inp).text;
        assert!(text.contains("def nested(x):\n    if x:\n        return 1\n\n    return 2\n\n["), "{text}");
        assert!(text.contains("`alias` — ops/guard.py:8\ndef other():\n    pass"), "{text}");
    }

    #[test]
    fn paths_do_not_leave_repository() {
        let src = "import { x } from '../../../etc/x';\nx();\n";
        let inp = input(vec![candidate("src/a.ts", 2, "x")], &[("src/a.ts", src)]);
        assert!(callee_context(&inp).needs.is_empty());
        let src = "from ..guard import check\ncheck()\n";
        let inp = input(vec![candidate("hook.py", 2, "x")], &[("hook.py", src)]);
        assert_eq!(callee_context(&inp).needs, Vec::<String>::new(), "выше корня модулей нет");
    }

    #[test]
    fn default_import_kind_ignores_specifier_text() {
        let src = "import guard from './require(x)/guard.js';\nguard();\n";
        let mut inp = input(
            vec![candidate("src/a.ts", 2, "x")],
            &[("src/a.ts", src), ("src/require(x)/guard.js", "export default function guard() {\n  check();\n}\n")],
        );
        assert!(run(&mut inp).text.contains("check();"));
    }

    #[test]
    fn two_files_for_one_import_are_ambiguous() {
        let src = "import { guard } from './guard.js';\nguard();\n";
        let (ts, js) = ("export function guard() {\n  check();\n}\n", "export function guard() {}\n");
        let mut inp = input(vec![candidate("src/a.ts", 2, "x")], &[("src/a.ts", src), ("src/guard.ts", ts), ("src/guard.js", js)]);
        let out = run(&mut inp);
        assert_eq!((out.text.as_str(), out.metrics.unresolved), ("", 1));
        // перегрузки, в том числе в несколько строк, — не второе объявление
        let over = format!("export function guard(a: string): void;\nexport function guard(\n  a: number,\n): void;\n{ts}");
        let mut inp = input(vec![candidate("src/a.ts", 2, "x")], &[("src/a.ts", src), ("src/guard.ts", &over)]);
        assert!(run(&mut inp).text.contains("src/guard.ts:5\n"));
        // каталог с index — запасное место, а не второй ответ
        let src = "import { guard } from './guard';\nguard();\n";
        let mut inp = input(vec![candidate("src/a.ts", 2, "x")], &[("src/a.ts", src), ("src/guard.ts", ts), ("src/guard/index.ts", js)]);
        assert!(run(&mut inp).text.contains("check();"));
    }
}
