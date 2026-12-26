//! Порт `lib/graphify.mjs`: индекс `graph.json`, обогащение ответов `graphify affected` и сборка
//! blast-radius. Процессы (`graphify`, `git`) и чтение файлов остаются в JS, сюда приходят их ответы:
//! [`plan`] говорит, что спросить и прочитать, [`assemble`] сводит полученное в блоки и метрики.

use std::collections::{HashMap, HashSet};
use std::sync::OnceLock;

use indexmap::{IndexMap, IndexSet};
use regex::Regex;
use serde::Deserialize;
use serde_json::{json, Map, Value};

use crate::absent_path::{posix_dirname, posix_join};
use crate::blast_findings::BLAST_PATH_EXTS;
use crate::findings::{js_is_whitespace, js_number_or_zero, js_trim};
use crate::report::{js_slice_utf16, utf16_len};
use crate::structure_evidence::js_number_to_string;

/// Лимит импортёров на символ: фолбэк не должен превращать blast в обход репозитория.
pub const NS_IMPORTERS_MAX: usize = 50;
/// Сколько изменённых файлов вне графа читать на прогон.
pub const OUTSIDE_GRAPH_FILES_MAX: usize = 20;
/// Сколько неразрешённых символов писать в метрики плана (наблюдаемость, не отчёт).
const UNRESOLVED_LOG_MAX: usize = 30;
/// Длина имени в записи; длиннее — обрезается с `truncated: true` и исходной `length`.
const UNRESOLVED_NAME_MAX: usize = 120;
/// Сколько файлов вне графа называть в записи о символе.
const OUTSIDE_FILES_LOGGED: usize = 5;
const QUERY_FAILURE_REASONS: [&str; 3] = ["graphify_unavailable", "graphify_timeout", "graphify_error"];

/// JS `\s` внутри класса символов.
const WS: &str = r"\t\n\x0B\x0C\r \x{A0}\x{1680}\x{2000}-\x{200A}\x{2028}\x{2029}\x{202F}\x{205F}\x{3000}\x{FEFF}";

/// Выражение движка; `{ws}` — класс JS `\s`, `{dot}` — JS `.`.
fn engine_re(source: &str) -> Regex {
    let source = source.replace("{ws}", &format!("[{WS}]")).replace("{dot}", r"[^\n\r\x{2028}\x{2029}]");
    Regex::new(&source).unwrap_or_else(|e| panic!("регекс не компилируется: {e}"))
}

macro_rules! regexes {
    ($($name:ident = $source:expr;)*) => {$(
        fn $name() -> &'static Regex {
            static RE: OnceLock<Regex> = OnceLock::new();
            RE.get_or_init(|| engine_re($source))
        }
    )*};
}

regexes! {
    affected_line_re = r"^- ({dot}+?) \[([0-9A-Za-z_]+)\] ({dot}+?):L?([0-9]+){ws}*$";
    ambiguous_reply_re = r"(?m)^Ambiguous: {dot}+ matches [0-9]+ nodes";
    built_commit_re = r"(?i)Built from commit:{ws}*`?([0-9a-f]{7,40})`?";
    ns_import_re = r#"import{ws}+\*{ws}+as{ws}+([A-Za-z_$][0-9A-Za-z_$]*){ws}+from{ws}+['"]([^'"]+)['"]"#;
    ns_require_re = r#"(?:const|let|var){ws}+([A-Za-z_$][0-9A-Za-z_$]*){ws}*={ws}*require\({ws}*['"]([^'"]+)['"]{ws}*\)"#;
}

fn is_unresolved_reply(reply: &str) -> bool {
    reply.contains("No unique node match") || reply.contains("No node matching") || ambiguous_reply_re().is_match(reply)
}

/// `[\w$]`.
fn is_word(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_' || c == '$'
}

/// `/^[A-Za-z_$][\w$]*$/`.
fn is_identifier(name: &str) -> bool {
    !name.starts_with(|c: char| c.is_ascii_digit())
        && !name.is_empty()
        && name.chars().all(is_word)
}

/// `/\.(?:m?[jt]sx?|cjs)$/`: файлы, где ищется namespace-вызов; Python граф связывает сам.
fn strip_ns_ext(path: &str) -> Option<&str> {
    let (stem, ext) = path.rsplit_once('.')?;
    matches!(ext, "js" | "ts" | "jsx" | "tsx" | "mjs" | "mts" | "mjsx" | "mtsx" | "cjs").then_some(stem)
}

/// Расширения, из которых collectBlastSymbols берёт символы (`a/b.py` → `py`).
fn is_blast_source(path: &str) -> bool {
    path.rsplit_once('.').is_some_and(|(_, ext)| BLAST_PATH_EXTS.contains(&ext.to_ascii_lowercase().as_str()))
}

/// `path.posix.basename`.
fn posix_basename(path: &str) -> &str {
    path.trim_end_matches('/').rsplit('/').next().unwrap_or("")
}

/// Снимает все хвостовые `()` (graphify иногда отдаёт `foo()()`).
pub fn bare_label(label: &str) -> &str {
    let mut s = js_trim(label);
    while let Some(rest) = s.strip_suffix("()") {
        s = rest;
    }
    s
}

fn conf_rank(confidence: &str) -> u8 {
    match confidence.to_uppercase().as_str() {
        "EXTRACTED" => 3,
        "INFERRED" => 2,
        "AMBIGUOUS" => 1,
        _ => 0,
    }
}

// ---------------------------------------------------------------------------
// Граф
// ---------------------------------------------------------------------------

/// Узел графа. Строки уже приведены обёрткой (`graphPayload`): нет поля — пустая строка.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct GraphNode {
    pub id: String,
    pub label: String,
    pub source_file: String,
    pub source_location: String,
    pub community: Value,
    pub community_name: Value,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct GraphEdge {
    pub source: String,
    pub target: String,
    pub relation: String,
    pub source_file: String,
    pub confidence: String,
    pub confidence_score: Option<f64>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub struct GraphData {
    pub nodes: Vec<GraphNode>,
    pub links: Vec<GraphEdge>,
    /// Метки god-узлов из `.graphify_analysis.json`.
    pub gods: Vec<String>,
}

/// Индекс `graph.json` (`buildGraphIndex`). Карты держат номера узлов: у повторённого id позиция —
/// по первому появлению, значение — последнее, как у `Map` в JS.
#[derive(Debug, Default)]
pub struct GraphIndex {
    nodes: Vec<GraphNode>,
    edges: Vec<GraphEdge>,
    by_id: IndexMap<String, usize>,
    /// Точная метка (casefold, вместе с `()`) → узлы.
    by_exact_label: HashMap<String, Vec<usize>>,
    /// Метка без `()` (casefold) — как graphify `resolve_seed`.
    by_bare_label: HashMap<String, Vec<usize>>,
    by_source_file: HashMap<String, Vec<usize>>,
    /// Путь файла → узел самого файла (label = basename): от него идут рёбра imports.
    file_nodes: HashMap<String, usize>,
    inbound: HashMap<String, Vec<usize>>,
    gods: HashSet<String>,
}

impl GraphIndex {
    pub fn new(data: GraphData) -> Self {
        let mut index = GraphIndex { nodes: data.nodes, edges: data.links, ..Default::default() };
        for (at, n) in index.nodes.iter().enumerate() {
            index.by_id.insert(n.id.clone(), at);
            if !n.source_file.is_empty() && n.label == posix_basename(&n.source_file) {
                index.file_nodes.insert(n.source_file.clone(), at);
            }
            for (map, key) in [
                (&mut index.by_exact_label, n.label.to_lowercase()),
                (&mut index.by_bare_label, bare_label(&n.label).to_lowercase()),
            ] {
                if !key.is_empty() {
                    map.entry(key).or_default().push(at);
                }
            }
        }
        for &at in index.by_id.values() {
            index.by_source_file.entry(index.nodes[at].source_file.clone()).or_default().push(at);
        }
        for (at, e) in index.edges.iter().enumerate() {
            if !e.target.is_empty() {
                index.inbound.entry(e.target.clone()).or_default().push(at);
            }
        }
        index.gods = data.gods.iter().map(|g| g.to_lowercase()).collect();
        index
    }

    /// Узлы в порядке первого появления id.
    pub fn nodes(&self) -> impl Iterator<Item = &GraphNode> + '_ {
        self.by_id.values().map(|&at| &self.nodes[at])
    }

    /// Узлы с точной меткой `key` (casefold, вместе с `()`).
    pub fn with_exact_label(&self, key: &str) -> Vec<&GraphNode> {
        self.pick(self.by_exact_label.get(key))
    }

    /// Узлы с меткой `key` без `()` (casefold).
    pub fn with_bare_label(&self, key: &str) -> Vec<&GraphNode> {
        self.pick(self.by_bare_label.get(key))
    }

    fn pick(&self, found: Option<&Vec<usize>>) -> Vec<&GraphNode> {
        found.into_iter().flatten().map(|&at| &self.nodes[at]).collect()
    }

    /// Номер узла во входном списке.
    pub fn position(&self, node: &GraphNode) -> Option<usize> {
        self.nodes.iter().position(|n| std::ptr::eq(n, node))
    }

    fn node(&self, id: &str) -> Option<&GraphNode> {
        self.by_id.get(id).map(|&at| &self.nodes[at])
    }

    fn inbound(&self, id: &str) -> impl Iterator<Item = &GraphEdge> + '_ {
        self.inbound.get(id).into_iter().flatten().map(|&at| &self.edges[at])
    }

    /// Файл, где стоит вызов: из самого ребра, иначе — из узла-источника.
    fn edge_file<'a>(&'a self, e: &'a GraphEdge) -> &'a str {
        if !e.source_file.is_empty() {
            return &e.source_file;
        }
        self.node(&e.source).map_or("", |n| &n.source_file)
    }

    /// Узлы с именем символа.
    fn named(&self, symbol: &str) -> Vec<&GraphNode> {
        self.with_bare_label(&bare_label(symbol).to_lowercase())
    }

    /// Узлы с именем символа в файлах PR — изменённые этим PR определения.
    fn own_nodes(&self, symbol: &str, changed: &HashSet<String>) -> Vec<&GraphNode> {
        self.named(symbol).into_iter().filter(|n| changed.contains(&n.source_file)).collect()
    }
}

fn only<T>(mut found: Vec<T>) -> Option<T> {
    if found.len() == 1 { found.pop() } else { None }
}

/// Уникальный узел по query — зеркало graphify `resolve_seed` (без path/contains).
/// Омонимы → None: лучше без enrichment, чем чужой seed.
pub fn resolve_unique_node<'a>(index: &'a GraphIndex, query: &str) -> Option<&'a GraphNode> {
    if query.is_empty() {
        return None;
    }
    if let Some(n) = index.node(query) {
        return Some(n);
    }
    let exact = index.with_exact_label(&query.to_lowercase());
    if !exact.is_empty() {
        return only(exact);
    }
    only(index.named(query))
}

// ---------------------------------------------------------------------------
// Зависимые
// ---------------------------------------------------------------------------

/// Зависимая вне диффа: строка `affected` плюс обогащение из графа.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Dep {
    pub label: String,
    pub relation: String,
    pub file: String,
    pub line: f64,
    pub confidence: String,
    pub cross_community: bool,
    #[serde(skip)]
    pub enrichment: Enrichment,
}

/// Что добавило обогащение. None — поля нет, в отличие от `null` графа.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Enrichment {
    seed_community: Option<(Value, Value)>,
    community: Option<(Value, Value)>,
    confidence: Option<String>,
    confidence_score: Option<f64>,
    seed_is_god_node: bool,
}

impl Dep {
    fn new(label: &str, relation: &str, file: &str, line: f64) -> Self {
        Dep { label: label.into(), relation: relation.into(), file: file.into(), line, ..Default::default() }
    }

    /// Поля, которые `enrichAffectedDep` ставит поверх исходного dep.
    pub fn enriched_fields(&self) -> Value {
        let mut out = Map::new();
        let e = &self.enrichment;
        if let Some((id, name)) = &e.seed_community {
            out.insert("seedCommunity".into(), id.clone());
            out.insert("seedCommunityName".into(), name.clone());
        }
        if let Some((id, name)) = &e.community {
            out.insert("community".into(), id.clone());
            out.insert("communityName".into(), name.clone());
        }
        if self.cross_community {
            out.insert("crossCommunity".into(), json!(true));
        }
        if let Some(c) = &e.confidence {
            out.insert("confidence".into(), json!(c));
        }
        if let Some(score) = e.confidence_score {
            out.insert("confidenceScore".into(), json!(score));
        }
        if e.seed_is_god_node {
            out.insert("seedIsGodNode".into(), json!(true));
        }
        Value::Object(out)
    }
}

/// Caller: unique label, иначе label+file, иначе единственный узел файла.
fn resolve_caller<'a>(index: &'a GraphIndex, dep: &Dep) -> Option<&'a GraphNode> {
    for found in [
        index.with_exact_label(&dep.label.to_lowercase()),
        index.with_bare_label(&bare_label(&dep.label).to_lowercase()),
    ] {
        if found.len() > 1 && !dep.file.is_empty() {
            let in_file = only(found.into_iter().filter(|n| n.source_file == dep.file).collect());
            if in_file.is_some() {
                return in_file;
            }
        } else if let Some(n) = only(found) {
            return Some(n);
        }
    }
    if dep.file.is_empty() {
        return None;
    }
    only(index.pick(index.by_source_file.get(&dep.file)))
}

/// JS `a !== b` для значений `community`: массивы и объекты сравниваются по ссылке.
fn strictly_differ(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => x.as_f64() != y.as_f64(),
        (Value::Array(_) | Value::Object(_), _) => true,
        _ => a != b,
    }
}

/// Обогащает dep из affected полями confidence/community из graph.json. Входящее ребро к seed
/// сопоставляется по relation + (source_file | label). Без уникального seed ничего не ставим: омоним.
pub fn enrich_affected_dep(mut dep: Dep, seed_query: &str, index: Option<&GraphIndex>) -> Dep {
    let Some(index) = index else { return dep };
    let Some(seed) = resolve_unique_node(index, seed_query) else { return dep };
    dep.enrichment.seed_community = Some((seed.community.clone(), seed.community_name.clone()));

    if let Some(caller) = resolve_caller(index, &dep) {
        dep.enrichment.community = Some((caller.community.clone(), caller.community_name.clone()));
        if !seed.community.is_null() && !caller.community.is_null() && strictly_differ(&seed.community, &caller.community) {
            dep.cross_community = true;
        }
    }

    let label = bare_label(&dep.label).to_lowercase();
    let mut best: Option<&GraphEdge> = None;
    for e in index.inbound(&seed.id) {
        if !dep.relation.is_empty() && e.relation != dep.relation {
            continue;
        }
        let source_label = index.node(&e.source).map_or(String::new(), |n| bare_label(&n.label).to_lowercase());
        let label_match = !source_label.is_empty() && source_label == label;
        if (label_match || index.edge_file(e) == dep.file)
            && best.is_none_or(|b| conf_rank(&e.confidence) > conf_rank(&b.confidence))
        {
            best = Some(e);
        }
    }
    if let Some(e) = best {
        dep.confidence = if e.confidence.is_empty() { "EXTRACTED".into() } else { e.confidence.to_uppercase() };
        dep.enrichment.confidence = Some(dep.confidence.clone());
        dep.enrichment.confidence_score = e.confidence_score;
    }

    // god-nodes: только точная метка однозначного seed (не bare — иначе create() помечался бы от
    // омонима create в gods).
    dep.enrichment.seed_is_god_node = index.gods.contains(&seed.label.to_lowercase());
    dep
}

fn escape_md_fragment(s: &str) -> String {
    s.chars()
        .map(|c| match c {
            '`' => '\'',
            '[' => '(',
            ']' => ')',
            '*' => '∗',
            '_' => 'ˍ',
            other => other,
        })
        .collect()
}

/// Одна зависимость в тексте blast-блока (совместимо с `parse_blast_dependents`).
pub fn format_dep_entry(d: &Dep) -> String {
    let caller = if d.label.is_empty() { String::new() } else { format!("`{}` @ ", escape_md_fragment(&d.label)) };
    let conf = if d.confidence.is_empty() { String::new() } else { format!("[{}]", escape_md_fragment(&d.confidence)) };
    let cross = if d.cross_community { " cross-community" } else { "" };
    let (file, relation) = (escape_md_fragment(&d.file), escape_md_fragment(&d.relation));
    format!("{caller}{file}:{} [{relation}]{conf}{cross}", js_number_to_string(d.line))
}

/// Пределы блока; числа — как в JS, могут быть бесконечными.
#[derive(Debug, Clone, Copy)]
pub struct Limits {
    pub god_node_threshold: f64,
    pub max_deps_per_symbol: f64,
}

/// Блок blast-radius одного символа.
pub fn format_blast_block(symbol: &str, deps: &[Dep], limits: Limits, seed_is_god_node: bool) -> String {
    let total = deps.len();
    let god = if total as f64 >= limits.god_node_threshold || seed_is_god_node {
        " ⚠️ god-node (high regression risk)"
    } else {
        ""
    };
    let shown: Vec<_> = deps.iter().take(limits.max_deps_per_symbol as usize).map(format_dep_entry).collect();
    let more = if total as f64 > limits.max_deps_per_symbol {
        format!(" … (+{})", js_number_to_string(total as f64 - limits.max_deps_per_symbol))
    } else {
        String::new()
    };
    format!("- `{}` → {total} dependents outside the diff{god}: {}{more}", escape_md_fragment(symbol), shown.join(", "))
}

/// Dedup по file: предпочитаем EXTRACTED, затем более конкретный label. Возвращает номера в `deps`.
pub fn dedupe_deps_by_file(deps: &[Dep], drop_ambiguous: bool) -> Vec<usize> {
    let mut best: IndexMap<&str, usize> = IndexMap::new();
    for (at, d) in deps.iter().enumerate() {
        if drop_ambiguous && d.confidence.to_uppercase() == "AMBIGUOUS" {
            continue;
        }
        let better = best.get(d.file.as_str()).is_none_or(|&prev| {
            let prev = &deps[prev];
            let (new_rank, old_rank) = (conf_rank(&d.confidence), conf_rank(&prev.confidence));
            new_rank > old_rank || (new_rank == old_rank && utf16_len(&d.label) > utf16_len(&prev.label))
        });
        if better {
            best.insert(&d.file, at);
        }
    }
    best.into_values().collect()
}

// ---------------------------------------------------------------------------
// Разбор исходников: namespace-вызовы и объявления
// ---------------------------------------------------------------------------

/// Совпадает ли относительный спецификатор импорта из `importer` с файлом `target`.
fn specifier_hits(importer: &str, spec: &str, target: &str) -> bool {
    if !spec.starts_with('.') {
        return false;
    }
    let base = posix_join(&posix_dirname(importer), spec);
    let stem = strip_ns_ext(&base).unwrap_or(&base);
    let target = strip_ns_ext(target).unwrap_or(target);
    stem == target || base == target || format!("{stem}/index") == target
}

/// Алиасы файла `target` в тексте `importer`: `import * as m from './target'`, `const m = require(…)`.
fn namespace_aliases(text: &str, importer: &str, target: &str) -> IndexSet<String> {
    [ns_import_re(), ns_require_re()]
        .into_iter()
        .flat_map(|re| re.captures_iter(text))
        .filter(|m| specifier_hits(importer, &m[2], target))
        .map(|m| m[1].to_string())
        .collect()
}

/// Номера строк (с 1) с вызовом `alias.symbol(`. Без регекса: имена пишет автор PR, а выражение с
/// именем в мегабайт не компилируется — и прогон падал бы целиком.
fn alias_call_lines(text: &str, aliases: &IndexSet<String>, symbol: &str) -> Vec<usize> {
    if aliases.is_empty() || !is_identifier(symbol) {
        return Vec::new();
    }
    let member = format!(".{symbol}");
    let calls = |line: &str| {
        line.match_indices(&member).any(|(at, _)| {
            let object = &line[..at];
            let start = object.trim_end_matches(is_word).len();
            line[at + member.len()..].trim_start_matches(js_is_whitespace).starts_with('(')
                && !object[..start].ends_with('.')
                && aliases.contains(&object[start..])
        })
    };
    text.split('\n').enumerate().filter(|(_, line)| calls(line)).map(|(i, _)| i + 1).collect()
}

/// Вызовы `m.symbol(` в тексте файла `importer`, где `m` — namespace-алиас файла `target`. BLV-009:
/// Graphify такие вызовы с функцией не связывает, хотя и импорт, и вызов прочитаны из кода буквально.
pub fn find_namespace_calls(text: &str, importer: &str, target: &str, symbol: &str) -> Vec<usize> {
    if strip_ns_ext(importer).is_none() {
        return Vec::new();
    }
    alias_call_lines(text, &namespace_aliases(text, importer, target), symbol)
}

/// После них через пробел стоит имя объявления (Python, JS/TS, Go, Rust).
const DECL_KEYWORDS: [&str; 14] = [
    "def", "function", "class", "const", "let", "var", "type", "interface", "enum", "fn", "func", "struct", "trait", "function*",
];

/// Объявлен ли `symbol` в тексте файла. Нужно, чтобы отличить символ файла, которого нет в графе, от
/// реэкспорта (`export { foo } from './bar'`), где узел `foo` в чужом файле — законный seed.
pub fn defines_symbol(text: &str, symbol: &str) -> bool {
    is_identifier(symbol)
        && text.match_indices(symbol).any(|(at, _)| {
            let before = text[..at].trim_end_matches(js_is_whitespace);
            before.len() < at
                && !text[at + symbol.len()..].starts_with(is_word)
                && DECL_KEYWORDS.iter().any(|keyword| {
                    before.strip_suffix(keyword).is_some_and(|head| !head.ends_with(|c| is_word(c) || c == '.'))
                })
        })
}

/// Для каждого символа — файлы из `files` (путь, текст), где он объявлен.
pub fn outside_definitions(files: &[(String, String)], symbols: &[String]) -> Vec<Vec<String>> {
    symbols
        .iter()
        .map(|s| {
            let name = bare_label(s);
            files.iter().filter(|(_, text)| defines_symbol(text, name)).map(|(path, _)| path.clone()).collect()
        })
        .collect()
}

// ---------------------------------------------------------------------------
// План опроса и сборка
// ---------------------------------------------------------------------------

/// Импортёры файла символа по рёбрам графа, кроме файлов PR: в них ищутся вызовы `m.S(`.
fn namespace_importers(index: &GraphIndex, seed: &GraphNode, changed: &HashSet<String>) -> IndexSet<String> {
    let target = &seed.source_file;
    let Some(&file_node) = index.file_nodes.get(target).filter(|_| strip_ns_ext(target).is_some()) else {
        return IndexSet::new();
    };
    let all: IndexSet<&str> = index
        .inbound(&index.nodes[file_node].id)
        .filter(|e| matches!(e.relation.as_str(), "imports" | "imports_from"))
        .map(|e| index.edge_file(e))
        .filter(|f| !f.is_empty() && f != target && !changed.contains(*f))
        .collect();
    all.into_iter().take(NS_IMPORTERS_MAX).map(String::from).collect()
}

/// Узел изменённого символа: по query (id после разрешения омонима) или однозначному имени.
fn seed_node<'a>(index: &'a GraphIndex, query: &str, symbol: &str, changed: &HashSet<String>) -> Option<&'a GraphNode> {
    resolve_unique_node(index, query).or_else(|| only(index.own_nodes(symbol, changed)))
}

/// Что JS должен спросить и прочитать до [`assemble`].
///
/// `outsidePaths` — изменённые исходники, которых нет в графе (graphify их не индексировал: каталог
/// вне корня графа, язык без экстрактора). По символам: `own` — id его узлов в файлах PR, ими
/// повторяется запрос омонима; `importers` — для каждого возможного запроса файлы, где искать
/// namespace-вызовы.
pub fn plan(index: &GraphIndex, symbols: &[String], changed: &IndexSet<String>) -> Value {
    let indexed: HashSet<&str> = index.nodes.iter().map(|n| n.source_file.as_str()).collect();
    let outside: Vec<_> = changed
        .iter()
        .filter(|p| is_blast_source(p) && !indexed.contains(p.as_str()))
        .take(OUTSIDE_GRAPH_FILES_MAX)
        .collect();
    let changed: HashSet<String> = changed.iter().cloned().collect();
    let symbols: Vec<_> = symbols
        .iter()
        .map(|symbol| {
            let own: Vec<_> = index.own_nodes(symbol, &changed).into_iter().map(|n| n.id.as_str()).collect();
            let importers: Map<String, Value> = std::iter::once(symbol.as_str())
                .chain(own.iter().copied())
                .filter_map(|query| {
                    let files = namespace_importers(index, seed_node(index, query, symbol, &changed)?, &changed);
                    (!files.is_empty()).then(|| (query.to_string(), json!(files)))
                })
                .collect();
            json!({ "own": own, "importers": importers })
        })
        .collect();
    json!({ "outsidePaths": outside, "symbols": symbols })
}

/// Итог опроса graphify по символу.
#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub struct SymbolAnswer {
    pub symbol: String,
    /// Причина сбоя: все запросы упали.
    pub error: Option<String>,
    /// Файлы PR вне графа, где символ объявлен: graphify не спрашивали — нашёл бы чужой узел.
    pub outside: Option<Vec<String>>,
    /// Запросы (символ или id его узлов) и ответы CLI.
    pub replies: Vec<(String, String)>,
}

#[derive(Debug)]
pub struct AssembleInput {
    pub answers: Vec<SymbolAnswer>,
    pub changed_paths: IndexSet<String>,
    /// Тексты импортёров из плана; файла нет — не прочитан или заведомо без вызовов.
    pub texts: HashMap<String, String>,
    pub drop_ambiguous: bool,
    /// Отчёт графа и HEAD репозитория; None — не прочитаны.
    pub freshness: Option<Freshness>,
}

#[derive(Debug, Deserialize)]
pub struct Freshness {
    pub report: String,
    pub head: String,
}

struct Outcome {
    status: &'static str,
    reason: Option<String>,
    deps: Vec<Dep>,
    seed_is_god_node: bool,
    unresolved: Option<Value>,
}

impl Outcome {
    fn empty(status: &'static str, reason: &str) -> Self {
        Outcome { status, reason: Some(reason.into()), deps: Vec::new(), seed_is_god_node: false, unresolved: None }
    }
}

struct Assembler<'a> {
    index: Option<&'a GraphIndex>,
    input: &'a AssembleInput,
    changed: HashSet<String>,
    /// Алиасы по паре «импортёр, файл символа»: символы одного файла делят импортёров.
    aliases: HashMap<(String, String), IndexSet<String>>,
}

impl Assembler<'_> {
    /// Зависимые через namespace-импорт (BLV-009). Confidence EXTRACTED: и импорт, и вызов прочитаны
    /// буквально.
    fn namespace_deps(&mut self, query: &str, symbol: &str) -> Vec<Dep> {
        let Some(index) = self.index else { return Vec::new() };
        let Some(seed) = seed_node(index, query, symbol, &self.changed) else { return Vec::new() };
        let mut out = Vec::new();
        for file in namespace_importers(index, seed, &self.changed) {
            let Some(text) = self.input.texts.get(&file).filter(|_| strip_ns_ext(&file).is_some()) else { continue };
            let aliases = self
                .aliases
                .entry((file.clone(), seed.source_file.clone()))
                .or_insert_with(|| namespace_aliases(text, &file, &seed.source_file));
            for line in alias_call_lines(text, aliases, bare_label(symbol)) {
                let raw = Dep::new(posix_basename(&file), "calls", &file, line as f64);
                out.push(Dep { confidence: "EXTRACTED".into(), ..enrich_affected_dep(raw, &seed.id, Some(index)) });
            }
        }
        out
    }

    /// Почему символ не разрешён — для разбора остатка `symbol_unresolved` (PLAT-084).
    /// `kind` — по индексу графа, если он загружен: `ambiguous` — имя у ≥ 2 узлов, в файлах PR их
    /// `in_pr`; при `in_pr` ≥ 1 был повтор по id каждого (`retried_id`, через запятую), и graphify
    /// отверг все; `not_found` — узла с таким именем нет (тип, поле, метод объекта);
    /// `unique_in_index` — узел один, но graphify его не принял. Без индекса — по ответу CLI.
    /// `reply` — что ответил graphify, отдельно от вывода по индексу.
    fn unresolved_detail(&self, reply: &str, symbol: &str, queries: &str) -> Value {
        let reply = if ambiguous_reply_re().is_match(reply) {
            "ambiguous"
        } else if reply.contains("No unique node match") {
            "no_unique_match"
        } else {
            "no_node"
        };
        let mut out = match self.index {
            // На 0.9.99 ответ `No unique node match` покрывал и омоним — без индекса их не различить.
            None => json!({
                "kind": if reply == "ambiguous" { "ambiguous" } else { "not_found" },
                "reply": reply, "candidates": null, "in_pr": null,
            }),
            Some(index) => {
                let candidates = index.named(symbol).len();
                let kind = match candidates {
                    0 => "not_found",
                    1 => "unique_in_index",
                    _ => "ambiguous",
                };
                let in_pr = (!self.changed.is_empty()).then(|| index.own_nodes(symbol, &self.changed).len());
                json!({ "kind": kind, "reply": reply, "candidates": candidates, "in_pr": in_pr })
            }
        };
        if queries != symbol {
            out["retried_id"] = json!(queries);
        }
        out
    }

    fn outcome(&mut self, answer: &SymbolAnswer) -> Outcome {
        let symbol = &answer.symbol;
        if let Some(reason) = &answer.error {
            return Outcome::empty("error", reason);
        }
        if let Some(files) = &answer.outside {
            let candidates = self.index.map_or(0, |i| i.named(symbol).len());
            let files = &files[..files.len().min(OUTSIDE_FILES_LOGGED)];
            return Outcome {
                unresolved: Some(json!({
                    "kind": "outside_graph", "reply": null, "candidates": candidates, "in_pr": 0, "files": files,
                })),
                ..Outcome::empty("skipped", "symbol_outside_graph")
            };
        }

        let mut deps = Vec::new();
        for (query, reply) in answer.replies.iter().filter(|(_, reply)| !is_unresolved_reply(reply)) {
            for m in reply.split('\n').filter_map(|line| affected_line_re().captures(line)) {
                let raw = Dep::new(&m[1], &m[2], &m[3], m[4].parse().unwrap_or(f64::NAN));
                deps.push(enrich_affected_dep(raw, query, self.index));
            }
        }
        // Фолбэк BLV-009 — и когда graphify зависимых не нашёл: вызов через namespace-импорт в графе
        // отсутствует, поэтому «нет зависимых» здесь не значит, что их нет.
        for (query, _) in &answer.replies {
            let mut found = self.namespace_deps(query, symbol);
            found.retain(|d| !deps.iter().any(|known: &Dep| known.file == d.file));
            deps.append(&mut found);
        }
        if deps.is_empty() {
            // Хоть один запрос не разрешён — символ не разрешён: «зависимых нет» по одной копии
            // омонима не доказывает того же для другой, которую graphify не нашёл.
            if let Some((_, miss)) = answer.replies.iter().rfind(|(_, reply)| is_unresolved_reply(reply)) {
                let queries: Vec<_> = answer.replies.iter().map(|(q, _)| q.as_str()).collect();
                return Outcome {
                    unresolved: Some(self.unresolved_detail(miss, symbol, &queries.join(","))),
                    ..Outcome::empty("unresolved", "symbol_unresolved")
                };
            }
            if answer.replies.iter().any(|(_, reply)| reply.contains("No affected nodes found")) {
                return Outcome::empty("resolved", "no_dependents");
            }
            return Outcome::empty("unknown", "graphify_unparsed_output");
        }
        let unique: Vec<Dep> =
            dedupe_deps_by_file(&deps, self.input.drop_ambiguous).into_iter().map(|at| deps[at].clone()).collect();
        if unique.is_empty() {
            return Outcome::empty("resolved", "ambiguous_only");
        }
        let seed_is_god_node = unique.iter().any(|d| d.enrichment.seed_is_god_node);
        Outcome { status: "resolved", reason: None, deps: unique, seed_is_god_node, unresolved: None }
    }
}

/// Свежесть графа: `(graph_fresh, graph_status, причина)`.
fn graph_freshness(input: Option<&Freshness>) -> (Option<bool>, &'static str, Option<&'static str>) {
    let Some(f) = input else { return (None, "unknown", Some("graph_freshness_unknown")) };
    match built_commit_re().captures(&f.report) {
        None => (None, "unknown", Some("graph_build_commit_unknown")),
        Some(m) if js_trim(&f.head).starts_with(&m[1]) => (Some(true), "fresh", None),
        Some(_) => (Some(false), "stale", Some("graph_stale")),
    }
}

fn bump(reasons: &mut Map<String, Value>, key: &str) {
    let n = reasons.get(key).and_then(Value::as_u64).unwrap_or(0);
    reasons.insert(key.to_string(), json!(n + 1));
}

/// `{blocks, metrics}` по ответам graphify. `index: None` — graph.json не прочитан.
pub fn assemble(index: Option<&GraphIndex>, input: &AssembleInput, limits: Limits) -> Value {
    let (fresh, status, stale_reason) = graph_freshness(input.freshness.as_ref());
    let mut reasons = Map::new();
    if let Some(reason) = stale_reason {
        bump(&mut reasons, reason);
    }
    if input.answers.is_empty() {
        bump(&mut reasons, "no_symbols_in_diff");
    }
    if index.is_none() {
        bump(&mut reasons, "graph_enrichment_unavailable");
    }

    let changed = input.changed_paths.iter().cloned().collect();
    let mut assembler = Assembler { index, input, changed, aliases: HashMap::new() };
    let mut blocks = Vec::new();
    let mut resolved = 0;
    let mut cross_community = 0;
    let mut confidence: IndexMap<&str, usize> =
        ["EXTRACTED", "INFERRED", "AMBIGUOUS", "unknown"].into_iter().map(|c| (c, 0)).collect();
    let mut files: IndexSet<String> = IndexSet::new();
    let mut unresolved_symbols = Vec::new();
    for answer in &input.answers {
        let outcome = assembler.outcome(answer);
        resolved += usize::from(outcome.status == "resolved");
        if let Some(Value::Object(detail)) = outcome.unresolved.filter(|_| unresolved_symbols.len() < UNRESOLVED_LOG_MAX) {
            let mut row = Map::new();
            row.insert("symbol".into(), json!(js_slice_utf16(&answer.symbol, UNRESOLVED_NAME_MAX)));
            let length = utf16_len(&answer.symbol);
            if length > UNRESOLVED_NAME_MAX {
                row.insert("truncated".into(), json!(true));
                row.insert("length".into(), json!(length));
            }
            row.extend(detail);
            unresolved_symbols.push(Value::Object(row));
        }
        if let Some(reason) = &outcome.reason {
            bump(&mut reasons, reason);
        }
        if outcome.deps.is_empty() {
            continue;
        }
        for d in &outcome.deps {
            files.insert(d.file.clone());
            let level = d.confidence.to_uppercase();
            let level = if confidence.contains_key(level.as_str()) { level.as_str() } else { "unknown" };
            confidence[level] += 1;
            cross_community += usize::from(d.cross_community);
        }
        blocks.push(format_blast_block(&answer.symbol, &outcome.deps, limits, outcome.seed_is_god_node));
    }
    files.sort_by(|a, b| a.encode_utf16().cmp(b.encode_utf16()));
    let skip_reason = match reasons.len() {
        0 => "none",
        1 => reasons.keys().next().map_or("none", String::as_str),
        _ => "mixed",
    };
    json!({
        "blocks": blocks,
        "metrics": {
            "symbols_total": input.answers.len(),
            "symbols_resolved": resolved,
            "affected_nonempty": blocks.len(),
            "graph_fresh": fresh,
            "graph_status": status,
            "skip_reason": skip_reason,
            "skip_reasons": reasons,
            "affected_files": files,
            "confidence": confidence,
            "cross_community": cross_community,
            // Имена неразрешённых символов: без них остаток symbol_unresolved не разобрать.
            "unresolved_symbols": unresolved_symbols,
        },
    })
}

/// Причина, по которой blast-radius НЕ посчитан (инфра-сбой), или None. Для `REVIEW_BLAST_REQUIRED=1`:
/// отличает «граф есть, зависимых нет» от «графа нет». Устаревший граф и неразрешённые символы — не
/// сбой: blast посчитан, хоть и неполно. Клиент старого API (`client_did_not_report`) метрик не даёт.
pub fn blast_unavailable_reason(metrics: &Value) -> Option<&'static str> {
    let is = |key: &str, value: &str| metrics.get(key).and_then(Value::as_str) == Some(value);
    if metrics.is_null() || is("skip_reason", "client_did_not_report") {
        return None;
    }
    if is("graph_status", "missing") {
        return Some("graph_missing");
    }
    let count = |reason: &str| js_number_or_zero(metrics.get("skip_reasons").and_then(|r| r.get(reason)));
    if count("graph_enrichment_unavailable") != 0.0 {
        return Some("graph_unreadable");
    }
    let total = js_number_or_zero(metrics.get("symbols_total"));
    let failed: f64 = QUERY_FAILURE_REASONS.iter().map(|r| count(r)).sum();
    if total > 0.0 && failed >= total {
        return QUERY_FAILURE_REASONS.into_iter().find(|r| count(r) != 0.0);
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn index(nodes: Value, links: Value, gods: &[&str]) -> GraphIndex {
        GraphIndex::new(serde_json::from_value(json!({ "nodes": nodes, "links": links, "gods": gods })).unwrap())
    }

    fn set(items: &[&str]) -> IndexSet<String> {
        items.iter().map(|s| s.to_string()).collect()
    }

    fn run(index: Option<&GraphIndex>, symbol: &str, replies: &[(&str, &str)], changed: &[&str], texts: &[(&str, &str)]) -> Value {
        let input = AssembleInput {
            answers: vec![SymbolAnswer {
                symbol: symbol.into(),
                replies: replies.iter().map(|(q, r)| (q.to_string(), r.to_string())).collect(),
                ..Default::default()
            }],
            changed_paths: set(changed),
            texts: texts.iter().map(|(p, t)| (p.to_string(), t.to_string())).collect(),
            drop_ambiguous: true,
            freshness: Some(Freshness { report: "Built from commit: `abcdef12`".into(), head: "abcdef1234\n".into() }),
        };
        assemble(index, &input, Limits { god_node_threshold: 20.0, max_deps_per_symbol: 20.0 })
    }

    #[test]
    fn homonym_is_not_resolved_to_a_foreign_node() {
        let g = index(
            json!([
                { "id": "a", "label": "make()", "sourceFile": "a.ts" }, { "id": "b", "label": "make()", "sourceFile": "b.ts" },
                { "id": "v", "label": "make", "sourceFile": "c.ts" },
            ]),
            json!([]),
            &[],
        );
        assert_eq!(resolve_unique_node(&g, "make").map(|n| n.id.as_str()), Some("v"));
        assert_eq!(resolve_unique_node(&g, "make()"), None);
        assert_eq!(resolve_unique_node(&g, "b").map(|n| n.id.as_str()), Some("b"));
    }

    #[test]
    fn enrichment_takes_the_strongest_edge() {
        let g = index(
            json!([
                { "id": "s", "label": "load()", "sourceFile": "a.ts", "community": 1 },
                { "id": "c", "label": "use()", "sourceFile": "b.ts", "community": 2 },
            ]),
            json!([
                { "source": "c", "target": "s", "relation": "calls", "confidence": "INFERRED", "sourceFile": "b.ts" },
                { "source": "c", "target": "s", "relation": "calls", "confidence": "extracted", "confidenceScore": 1.0 },
            ]),
            &["LOAD()"],
        );
        let out = run(Some(&g), "load()", &[("load()", "- use() [calls] b.ts:L07\r\n")], &["a.ts"], &[]);
        assert_eq!(
            out["blocks"],
            json!(["- `load()` → 1 dependents outside the diff ⚠️ god-node (high regression risk): `use()` @ b.ts:7 [calls][EXTRACTED] cross-community"])
        );
        assert_eq!(out["metrics"]["graph_status"], "fresh");
        assert_eq!(out["metrics"]["confidence"]["EXTRACTED"], 1);
    }

    #[test]
    fn namespace_calls_fill_an_empty_answer() {
        let g = index(
            json!([
                { "id": "f", "label": "m.ts", "sourceFile": "src/m.ts" }, { "id": "s", "label": "run()", "sourceFile": "src/m.ts" },
                { "id": "i", "label": "app.ts", "sourceFile": "src/app.ts" },
            ]),
            json!([{ "source": "i", "target": "f", "relation": "imports_from" }]),
            &[],
        );
        let planned = plan(&g, &["run".into()], &set(&["src/m.ts", "new/x.py"]));
        assert_eq!(planned["outsidePaths"], json!(["new/x.py"]));
        assert_eq!(planned["symbols"][0], json!({ "own": ["s"], "importers": { "run": ["src/app.ts"], "s": ["src/app.ts"] } }));
        let text = "import * as m from './m.js';\nx.m.run(1);\nm.run (2);\n";
        let out = run(Some(&g), "run", &[("run", "No affected nodes found")], &["src/m.ts"], &[("src/app.ts", text)]);
        assert_eq!(out["blocks"], json!(["- `run` → 1 dependents outside the diff: `app.ts` @ src/app.ts:3 [calls][EXTRACTED]"]));
    }

    #[test]
    fn unresolved_symbol_is_explained() {
        let g = index(
            json!([{ "id": "a", "label": "x()", "sourceFile": "a.ts" }, { "id": "b", "label": "x()", "sourceFile": "b.ts" }]),
            json!([]),
            &[],
        );
        let out = run(Some(&g), "x", &[("a", "No unique node match"), ("b", "No affected nodes found")], &["a.ts"], &[]);
        assert_eq!(
            out["metrics"]["unresolved_symbols"],
            json!([{ "symbol": "x", "kind": "ambiguous", "reply": "no_unique_match", "candidates": 2, "in_pr": 1, "retried_id": "a,b" }])
        );
        let out = run(None, "x", &[("x", "Ambiguous: 'x' matches 2 nodes")], &[], &[]);
        assert_eq!(
            out["metrics"]["unresolved_symbols"],
            json!([{ "symbol": "x", "kind": "ambiguous", "reply": "ambiguous", "candidates": null, "in_pr": null }])
        );
        assert_eq!(out["metrics"]["skip_reasons"], json!({ "graph_enrichment_unavailable": 1, "symbol_unresolved": 1 }));
    }

    #[test]
    fn definitions_and_specifiers() {
        assert!(defines_symbol("  def load(x):", "load"));
        assert!(defines_symbol("export const load", "load"));
        assert!(!defines_symbol("export { load } from './b'", "load"));
        assert!(!defines_symbol("function loader() {}", "load"));
        assert!(!defines_symbol("const a.b", "a.b"));
        assert!(defines_symbol("function*\u{a0}load", "load"));
        assert!(!defines_symbol("x.type load; mydef load; functionload", "load"));
        assert_eq!(find_namespace_calls("const m = require('../lib');\nm.go()", "src/a.cjs", "lib/index.ts", "go"), [2]);
        assert_eq!(find_namespace_calls("import * as m from 'lib'\nm.go()", "src/a.ts", "lib/index.ts", "go"), [0usize; 0]);
    }

    /// Имя в мегабайт не роняет разбор: автор PR не должен уметь оборвать прогон.
    #[test]
    fn huge_symbol_is_handled() {
        let name = "a".repeat(2_000_000);
        assert!(defines_symbol(&format!("function {name}() {{}}"), &name));
        let text = format!("import * as m from './t';\nm.{name} (1)");
        assert_eq!(find_namespace_calls(&text, "a.ts", "t.ts", &name), [2]);
    }

    #[test]
    fn unavailable_reason() {
        let m = |v: Value| blast_unavailable_reason(&v);
        assert_eq!(m(Value::Null), None);
        assert_eq!(m(json!({ "graph_status": "missing" })), Some("graph_missing"));
        assert_eq!(m(json!({ "symbols_total": 2, "skip_reasons": { "graphify_timeout": 2 } })), Some("graphify_timeout"));
        assert_eq!(m(json!({ "symbols_total": 3, "skip_reasons": { "graphify_timeout": 2 } })), None);
        assert_eq!(m(json!({ "symbols_total": 1, "skip_reasons": { "graph_stale": 1 } })), None);
    }
}
