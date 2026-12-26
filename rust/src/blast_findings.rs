//! Порт `lib/blast-findings.mjs`: детерминированные
//! находки по blast-radius — caller вне диффа, живущий в другом слое/сервисе
//! или в другой community AST-графа.
//!
//! Находки soft по построению: блокировать merge они могут только после
//! verifier (`source == BLAST_FINDING_SOURCE` — см. `clusterFindings`
//! / `crate::findings`), поэтому здесь нет ни гейта, ни LLM.
//!
//! Отличия от JS, осознанные:
//!
//! * Профиля здесь нет: раскладка каталогов
//!   приходит явным `&Layout` в [`BlastFindingsOpts`] — в JS это
//!   необязательный `opts.layout`, который по умолчанию брался из
//!   process-wide профиля.
//! * `opts.dropAmbiguous !== false` (то есть «включено, пока явно не выключили»)
//!   выражено обычным `bool` со значением `true` в [`BlastFindingsOpts::new`].
//!
//! Паритет держим по:
//!
//! * форме находки — порядок ключей как в объектном литерале JS
//!   (`file, line, severity, confidence, title, body, model, prescan, source,
//!   blastCaller, blastSymbol, blastChange, blastCrossCommunity, blastEdgeConfidence`);
//! * regex-разбору блока: JS-классы `\s`/`\w`/`\d` воспроизведены явными
//!   ASCII/JS-наборами, потому что в Rust они unicode-широкие;
//! * сортировке: `confidence` по убыванию, дальше `localeCompare`
//!   (`crate::structure_scip::locale_compare`), номер строки,
//!   метка confidence ребра; срез до [`BLAST_FINDINGS_MAX`].
//!
//! Известная граница аппроксимации: `(?i)` в Rust — полный Unicode case folding,
//! а JS-флаг `i` без `u` канонизирует проще (U+212A KELVIN не сворачивается в `k`).
//! На входе парсера — пути файлов и ASCII-метки, поэтому расхождение недостижимо.

use std::collections::HashSet;
use std::sync::OnceLock;

use regex::Regex;
use serde_json::{json, Map, Value};

use crate::findings::BLAST_FINDING_SOURCE;
use crate::structure_scip::locale_compare;

pub const BLAST_PATH_EXTS: [&str; 11] =
    ["ts", "tsx", "js", "jsx", "mjs", "cjs", "vue", "svelte", "go", "py", "rs"];

/// Confidence рёбер Graphify → score для emitBlastRadiusFindings / top-N.
pub const BLAST_CONF_EXTRACTED: f64 = 0.9;
pub const BLAST_CONF_INFERRED: f64 = 0.75;
/// Unknown ≤ INFERRED (не «обгоняет» явную пониженную метку).
pub const BLAST_CONF_UNKNOWN: f64 = 0.7;
pub const BLAST_CONF_AMBIGUOUS: f64 = 0.55;
pub const BLAST_FINDINGS_MAX: usize = 8;

/// Раскладка каталогов профиля — та её часть, по которой различаются слои.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Layout {
    pub app_dir: String,
    pub layer_dirs: Vec<String>,
}

/// Содержимое JS-класса `\s` (regex без флага `u`): отличается от Unicode
/// White_Space наличием U+FEFF. Вставляется внутрь `[...]`/`[^...]`.
const JS_WS_SET: &str =
    r"\t\n\x0B\f\r \x{00A0}\x{1680}\x{2000}-\x{200A}\x{2028}\x{2029}\x{202F}\x{205F}\x{3000}\x{FEFF}";

/// Одна зависимость из текстового blast-блока Graphify.
///
/// В JS это анонимный объект; порядок полей здесь совпадает с порядком его
/// ключей, чтобы [`BlastDependent::to_value`] давал тот же JSON.
#[derive(Debug, Clone, PartialEq)]
pub struct BlastDependent {
    /// Имя вызывающего символа (`` `caller()` `` перед `@`), либо пусто.
    pub caller: String,
    /// Путь зависимого файла.
    pub file: String,
    /// Номер строки; `Number(m[3]) || 1`, поэтому всегда ≥ 1.
    pub line: f64,
    /// Тип ребра в квадратных скобках (`calls`, `uses`, …), либо пусто.
    pub relation: String,
    /// Метка confidence ребра в верхнем регистре (`EXTRACTED`/`INFERRED`/`AMBIGUOUS`), либо пусто.
    pub confidence: String,
    /// Ребро помечено `cross-community`.
    pub cross_community: bool,
    /// Символ из заголовка блока (`- \`symbol\``), либо пусто.
    pub symbol: String,
}

impl BlastDependent {
    /// JSON в форме JS-объекта (порядок ключей сохранён, `line` — целое число).
    pub fn to_value(&self) -> Value {
        let mut m = Map::new();
        m.insert("caller".into(), json!(self.caller));
        m.insert("file".into(), json!(self.file));
        m.insert("line".into(), num_json(self.line));
        m.insert("relation".into(), json!(self.relation));
        m.insert("confidence".into(), json!(self.confidence));
        m.insert("crossCommunity".into(), json!(self.cross_community));
        m.insert("symbol".into(), json!(self.symbol));
        Value::Object(m)
    }
}

/// Опции [`emit_blast_radius_findings`] — аналог `opts` в JS.
#[derive(Debug, Clone)]
pub struct BlastFindingsOpts<'a> {
    /// Символы плана; `symbols[0]` — запасной символ в теле находки.
    pub symbols: &'a [String],
    /// Вид изменения символа (`opts.changes`): `body` | `signature`; нет записи — `unknown`.
    pub changes: Option<&'a Map<String, Value>>,
    /// Метка модели находки (`opts.model || BLAST_FINDING_SOURCE`).
    pub model: Option<&'a str>,
    /// Выбрасывать ли рёбра с меткой `AMBIGUOUS` (в JS — `opts.dropAmbiguous !== false`).
    pub drop_ambiguous: bool,
    /// Раскладка каталогов репозитория (в JS — `opts.layout || getProfile().layout`).
    pub layout: &'a Layout,
}

impl<'a> BlastFindingsOpts<'a> {
    /// Дефолты JS: символов нет, модель — `blast-radius`, AMBIGUOUS выбрасываем.
    pub fn new(layout: &'a Layout) -> Self {
        Self { symbols: &[], changes: None, model: None, drop_ambiguous: true, layout }
    }
}

/// JS Number→JSON: целые печатаются без `.0` (как `JSON.stringify` в V8).
pub fn num_json(x: f64) -> Value {
    if x == x.trunc() && x.abs() < 9.0e15 {
        json!(x as i64)
    } else {
        json!(x)
    }
}

/// `DEP_ENTRY_RE` из JS: запись зависимости в блоке.
///
/// ```text
/// `caller` @ file:42 [calls][EXTRACTED] cross-community
/// file:L42 [calls]
/// ```
fn dep_entry_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        // Расширения — алфавитные токены без regex-метасимволов, escapeRegex из JS
        // на них тождественен (см. комментарий у BLAST_PATH_EXTS).
        let ext_alt = BLAST_PATH_EXTS.join("|");
        let pattern = concat!(
            r"(?i)(?:`([^`]+)`[{ws}]*@[{ws}]*)?",
            r"([^{ws},`]+?\.(?:{ext})):(?:L)?([0-9]+)",
            r"(?:[{ws}]*\[([A-Za-z0-9_\x{02CD}]+)\])?",
            r"(?:\[(EXTRACTED|INFERRED|AMBIGUOUS)\])?",
            r"(?:[{ws}]*(cross-community))?",
        )
        .replace("{ws}", JS_WS_SET)
        .replace("{ext}", &ext_alt);
        Regex::new(&pattern).expect("regex записи blast-зависимости компилируется")
    })
}

/// Обратное к обратимой части `escapeMdFragment` (`lib/blast-findings.mjs`,
/// `unescapeMdFragment`): блок пишется для Markdown, и `_` в нём — `ˍ` (U+02CD), `*` — `∗`
/// (U+2217). Без обратной замены путь `cod_doc/x.py` из блока не совпадал с путём диффа,
/// и каждый caller в файле с подчёркиванием считался «вне диффа». Скобки и backtick
/// экранируются необратимо (`[`→`(`) и тут не трогаются.
fn unescape_md_fragment(s: &str) -> String {
    s.replace('\u{02CD}', "_").replace('\u{2217}', "*")
}

/// Заголовок блока: `- \`symbol\`` в любой строке (`/^- \`([^\`]+)\`/m`).
fn symbol_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?m)^- `([^`]+)`").expect("regex символа компилируется"))
}

/// `s.replace(/^[`'"]+|[`'"]+$/g, '')` — снимаем обрамляющие кавычки/бэктики.
fn trim_quotes(s: &str) -> String {
    s.trim_matches(|c| c == '`' || c == '\'' || c == '"').to_string()
}

/// `s.replace(/`+/g, '')`: убираем backticks (не заменяем на `'`), чтобы не
/// искажать идентификаторы в отчёте.
fn escape_md_ticks(s: &str) -> String {
    s.replace('`', "")
}

/// Снимает `layout.appDir` с пути: `app/server/x.ts` → `server/x.ts`.
fn strip_app_dir(file_path: &str, app_dir: &str) -> String {
    // JS: p.replace(/^\.\/+/, '') — только ведущее «./» с любым числом слэшей.
    let p = match file_path.strip_prefix('.') {
        Some(rest) if rest.starts_with('/') => rest.trim_start_matches('/').to_string(),
        _ => file_path.to_string(),
    };
    // JS: dir.replace(/^\.\/+|\/+$/g, '') — ведущее «./» и хвостовые слэши.
    let dir = match app_dir.strip_prefix('.') {
        Some(rest) if rest.starts_with('/') => rest.trim_start_matches('/'),
        _ => app_dir,
    };
    let dir = dir.trim_end_matches('/');
    if dir.is_empty() {
        return p;
    }
    let prefix = format!("{dir}/");
    match p.strip_prefix(&prefix) {
        Some(rest) => rest.to_string(),
        None => p,
    }
}

/// Слой/сервис пути: сначала совпадение с `layout.layerDirs` (после strip appDir),
/// иначе первый сегмент пути.
fn path_layer_prefix(file_path: &str, layout: &Layout) -> String {
    let p = strip_app_dir(file_path, &layout.app_dir);
    // JS: [...layers].sort((a, b) => b.length - a.length) — длина в UTF-16,
    // сортировка стабильная (TimSort в V8, sort_by в Rust).
    let mut layers: Vec<&str> = layout.layer_dirs.iter().map(String::as_str).collect();
    layers.sort_by_key(|d| std::cmp::Reverse(d.encode_utf16().count()));
    for d in layers {
        if p == d || p.starts_with(&format!("{d}/")) {
            return d.to_string();
        }
    }
    match p.find('/') {
        Some(i) => p[..i].to_string(),
        None => p,
    }
}

/// Лежит ли путь внутри одного из `layerDirs` (после strip appDir).
fn in_layer(raw: &str, layout: &Layout) -> bool {
    let p = strip_app_dir(raw, &layout.app_dir);
    layout.layer_dirs.iter().any(|d| p == *d || p.starts_with(&format!("{d}/")))
}

/// Разные ли слои у изменённого файла и зависимого пути.
fn is_different_layer(changed_file: &str, dependent_path: &str, layout: &Layout) -> bool {
    if dependent_path.is_empty() {
        return false;
    }
    let changed_layer = path_layer_prefix(changed_file, layout);
    let dep_layer = path_layer_prefix(dependent_path, layout);
    if !changed_layer.is_empty() && !dep_layer.is_empty() && changed_layer != dep_layer {
        return true;
    }
    if !layout.layer_dirs.is_empty() {
        // JS: changedFile проверяется на truthiness — пустой путь не «в слое».
        if in_layer(dependent_path, layout) && !changed_file.is_empty() && !in_layer(changed_file, layout) {
            return true;
        }
        if in_layer(changed_file, layout) && !in_layer(dependent_path, layout) {
            return true;
        }
    }
    false
}

/// Confidence неизвестного ребра ≤ INFERRED (не «обгоняет» явную пониженную метку).
fn finding_confidence(confidence: &str) -> f64 {
    match confidence.to_uppercase().as_str() {
        "EXTRACTED" => BLAST_CONF_EXTRACTED,
        "INFERRED" => BLAST_CONF_INFERRED,
        "AMBIGUOUS" => BLAST_CONF_AMBIGUOUS,
        _ => BLAST_CONF_UNKNOWN,
    }
}

/// Глагол ребра Graphify для текста находки; неизвестное ребро — нейтральное «uses».
fn relation_verb(relation: &str) -> &'static str {
    match relation.to_lowercase().as_str() {
        "calls" => "calls",
        "imports" | "imports_from" => "imports",
        "references" => "references",
        "inherits" => "inherits from",
        "extends" => "extends",
        "implements" => "implements",
        _ => "uses",
    }
}

/// Надёжность ребра словами: метка `[EXTRACTED]` читателю PR ничего не говорит.
fn edge_confidence_text(confidence: &str) -> Option<&'static str> {
    match confidence {
        "EXTRACTED" => Some("direct edge from the AST"),
        "INFERRED" => Some("edge inferred heuristically"),
        "AMBIGUOUS" => Some("ambiguous edge"),
        _ => None,
    }
}

/// Что PR сделал с символом — словами. Вид изменения не определён — формулировка с условием.
fn change_text(symbol: &str, change: &str) -> String {
    match change {
        "signature" => format!(
            "This PR changes the declaration of `{symbol}` (signature or shape, or the export is moved or removed). \
             If this use relies on the previous one, update it."
        ),
        "body" => format!(
            "This PR changes the implementation of `{symbol}`, its signature is the same. \
             If this use relies on the previous behaviour, update it."
        ),
        _ => format!(
            "If the signature, return value or behaviour of `{symbol}` changed, update this call; \
             otherwise the finding can be closed."
        ),
    }
}

/// Caller-узел Graphify уровня файла называется именем файла (`AccessPanel.tsx`,
/// `StockTab/index.tsx`) — рядом с путём находки он ничего не добавляет.
fn is_file_label(caller: &str, file: &str) -> bool {
    file == caller || file.ends_with(&format!("/{caller}"))
}

/// Парсит зависимости из текстовых блоков Graphify blast-radius.
pub fn parse_blast_dependents(blocks: &[String]) -> Vec<BlastDependent> {
    let mut items = Vec::new();
    for block in blocks {
        let symbol = symbol_re()
            .captures(block)
            .and_then(|c| c.get(1))
            .map(|m| unescape_md_fragment(m.as_str()))
            .unwrap_or_default();
        for m in dep_entry_re().captures_iter(block) {
            let group = |i: usize| m.get(i).map(|g| g.as_str()).unwrap_or("");
            // Number(m[3]) || 1: цифры всегда парсятся, но «0» falsy → 1.
            let line = group(3).parse::<f64>().unwrap_or(f64::NAN);
            let line = if line.is_finite() && line != 0.0 { line } else { 1.0 };
            items.push(BlastDependent {
                caller: unescape_md_fragment(group(1)),
                file: unescape_md_fragment(&trim_quotes(group(2))),
                line,
                relation: unescape_md_fragment(group(4)),
                confidence: group(5).to_uppercase(),
                cross_community: m.get(6).is_some(),
                symbol: symbol.clone(),
            });
        }
    }
    items
}

/// Пути зависимостей из текстовых блоков blast-radius (`Set` в JS).
pub fn parse_blast_dependent_paths(blocks: &[String]) -> HashSet<String> {
    parse_blast_dependents(blocks).into_iter().map(|d| d.file).collect()
}

/// Промежуточная находка: держим поля сортировки рядом, чтобы не читать их из `Value`.
struct Emitted {
    file: String,
    line: f64,
    confidence: f64,
    edge_confidence: String,
    value: Value,
}

/// Эмитит major-находки для callers вне changed-files из другого слоя/community.
///
/// Блокировка merge — только после verifier (см. `clusterFindings`); сами по себе soft.
pub fn emit_blast_radius_findings(
    blast_blocks: &[String],
    changed_paths: &[String],
    opts: &BlastFindingsOpts<'_>,
) -> Vec<Value> {
    // JS: new Set(changedPaths) — дедуп с сохранением порядка первого появления.
    let mut changed_list: Vec<&str> = Vec::new();
    let mut changed: HashSet<&str> = HashSet::new();
    for p in changed_paths {
        if changed.insert(p.as_str()) {
            changed_list.push(p.as_str());
        }
    }
    if blast_blocks.is_empty() || changed.is_empty() {
        return Vec::new();
    }

    let dependents = parse_blast_dependents(blast_blocks);
    let outside: Vec<&BlastDependent> =
        dependents.iter().filter(|d| !changed.contains(d.file.as_str())).collect();
    if outside.is_empty() {
        return Vec::new();
    }

    // JS: opts.symbols?.[0] || 'changed-symbol' — пустая строка тоже falsy.
    let fallback_symbol = match opts.symbols.first() {
        Some(s) if !s.is_empty() => s.as_str(),
        _ => "changed-symbol",
    };
    let model = match opts.model {
        Some(m) if !m.is_empty() => m,
        _ => BLAST_FINDING_SOURCE,
    };

    let mut findings: Vec<Emitted> = Vec::new();
    // Ключ — файл + символ (RFC 21): файл, зависящий от двух изменённых символов, давал одну
    // находку — по первому символу, и verifier судил не тот контракт.
    let mut seen: HashSet<(&str, &str)> = HashSet::new();
    let unknown = json!("unknown");

    for dep in outside {
        let name = if dep.symbol.is_empty() { fallback_symbol } else { dep.symbol.as_str() };
        let key = (dep.file.as_str(), name);
        if seen.contains(&key) {
            continue;
        }
        if opts.drop_ambiguous && dep.confidence == "AMBIGUOUS" {
            continue;
        }

        let cross_layer =
            changed_list.iter().any(|cf| is_different_layer(cf, &dep.file, opts.layout));
        let cross_community = dep.cross_community;
        if !cross_layer && !cross_community {
            continue;
        }

        seen.insert(key);
        let file = escape_md_ticks(&dep.file);
        let symbol = escape_md_ticks(name);
        let caller = escape_md_ticks(&dep.caller);
        let place = if caller.is_empty() || is_file_label(&caller, &file) {
            String::new()
        } else {
            format!(" in `{caller}`")
        };
        let why = [
            cross_layer.then_some("different application layer"),
            cross_community.then_some("different dependency-graph cluster"),
            edge_confidence_text(&dep.confidence),
        ]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join("; ");
        let change = opts.changes.and_then(|c| c.get(name)).unwrap_or(&unknown);
        let body = format!(
            "This file is not changed in the PR, but it {} `{symbol}`{place}, and `{symbol}` is touched \
             by the changes (Graphify blast-radius: {why}). {}",
            relation_verb(&dep.relation),
            change_text(&symbol, change.as_str().unwrap_or("")),
        );
        let confidence = finding_confidence(&dep.confidence);
        let line = if dep.line == 0.0 { 1.0 } else { dep.line };

        // Порядок ключей — как в объектном литерале JS.
        let mut m = Map::new();
        m.insert("file".into(), json!(dep.file));
        m.insert("line".into(), num_json(line));
        m.insert("severity".into(), json!("major"));
        m.insert("confidence".into(), json!(confidence));
        m.insert("title".into(), json!(format!("Code outside the PR depends on `{symbol}` — check compatibility")));
        m.insert("body".into(), json!(body));
        m.insert("model".into(), json!(model));
        m.insert("prescan".into(), json!(false));
        m.insert("source".into(), json!(BLAST_FINDING_SOURCE));
        m.insert("blastCaller".into(), json!(true));
        m.insert("blastSymbol".into(), json!(name));
        m.insert("blastChange".into(), change.clone());
        m.insert("blastCrossCommunity".into(), json!(cross_community));
        m.insert("blastEdgeConfidence".into(), json!(dep.confidence));

        findings.push(Emitted {
            file: dep.file.clone(),
            line,
            confidence,
            edge_confidence: dep.confidence.clone(),
            value: Value::Object(m),
        });
    }

    // b.confidence - a.confidence || localeCompare(file) || line || localeCompare(edge).
    findings.sort_by(|a, b| {
        b.confidence
            .partial_cmp(&a.confidence)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| locale_compare(&a.file, &b.file))
            .then_with(|| a.line.partial_cmp(&b.line).unwrap_or(std::cmp::Ordering::Equal))
            .then_with(|| locale_compare(&a.edge_confidence, &b.edge_confidence))
    });
    findings.into_iter().take(BLAST_FINDINGS_MAX).map(|f| f.value).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn strs(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| s.to_string()).collect()
    }

    fn layout(app_dir: &str, layers: &[&str]) -> Layout {
        Layout { app_dir: app_dir.into(), layer_dirs: strs(layers) }
    }

    #[test]
    fn parser_reads_caller_line_labels_and_escaped_underscore() {
        let deps = parse_blast_dependents(&strs(&[
            "- `getˍx` → зависят: `load()` @ codˍdoc/a.py:42 [calls][EXTRACTED] cross-community, web/b.ts:L7 [uses]",
        ]));
        assert_eq!(deps.len(), 2);
        assert_eq!(
            deps[0].to_value(),
            json!({ "caller": "load()", "file": "cod_doc/a.py", "line": 42, "relation": "calls",
                    "confidence": "EXTRACTED", "crossCommunity": true, "symbol": "get_x" })
        );
        assert_eq!((deps[1].file.as_str(), deps[1].line, deps[1].cross_community), ("web/b.ts", 7.0, false));
    }

    #[test]
    fn one_finding_per_file_and_symbol_outside_the_pr() {
        let layout = layout("app", &["server", "web"]);
        let blocks = strs(&[
            "- `a`: `x` @ web/u.ts:3 [calls][EXTRACTED], `y` @ web/u.ts:9 [calls][EXTRACTED], server/s.ts:1 [calls]",
            "- `b`: web/u.ts:5 [imports][AMBIGUOUS], web/u.ts:6 [imports][INFERRED]",
        ]);
        let changes = json!({ "a": "signature" });
        let mut opts = BlastFindingsOpts::new(&layout);
        opts.changes = changes.as_object();
        let out = emit_blast_radius_findings(&blocks, &strs(&["app/server/a.ts"]), &opts);
        let brief: Vec<_> = out.iter().map(|f| (f["blastSymbol"].as_str(), f["line"].as_u64(), f["blastChange"].as_str())).collect();
        assert_eq!(brief, [(Some("a"), Some(3), Some("signature")), (Some("b"), Some(6), Some("unknown"))]);
        assert_eq!(out[0]["title"], json!("Code outside the PR depends on `a` — check compatibility"));
    }

    #[test]
    fn empty_input_gives_nothing() {
        let layout = Layout::default();
        let opts = BlastFindingsOpts::new(&layout);
        assert!(emit_blast_radius_findings(&[], &strs(&["a.ts"]), &opts).is_empty());
        assert!(emit_blast_radius_findings(&strs(&["- `a`: web/u.ts:1 [calls]"]), &[], &opts).is_empty());
    }
}
