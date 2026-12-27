//! Косвенные признаки (lib/cues.mjs) и наряды (lib/brief.mjs) — RFC 15: куда смотреть в диффе.
//!
//! Признак — не находка: у него нет severity, до гейта он не доезжает. Отсутствие факта — признак
//! не поднят, а не ошибка. Класс пути и чувствительность файла считает JS (роутер и профиль).

use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;

use regex::Regex;
use serde_json::{json, Map, Value};

use crate::blast_findings::num_json;
use crate::findings::{js_to_number, js_to_string, js_trim, js_truthy};
use crate::js_regex::JsRegex;
use crate::prescan::js_template;
use crate::report::{js_slice_utf16, js_to_fixed};
use crate::structure_evidence::js_number_to_string;

static HUNK: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^@@ -[0-9]+(?:,[0-9]+)? \+([0-9]+)(?:,[0-9]+)? @@").unwrap());
static TOKEN: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[A-Za-z_][A-Za-z0-9_$]{2,}").unwrap());

/// Путь теста: дефекты туда не размечают, а внимание стоит столько же.
#[rustfmt::skip]
static TEST_PATH: LazyLock<JsRegex> = LazyLock::new(|| JsRegex::new(r"(?:^|/)(?:tests?|spec|specs|__tests__|testing)/|(?:^|/)[^/]*(?:_test|\.test|\.spec|_spec)\.[A-Za-z0-9]+$|(?:^|/)test_[^/]+$|(?:^|/)conftest\.py$", ""));
/// Экспортируемый символ в добавленных строках — кандидат в blast-radius.
#[rustfmt::skip]
static EXPORTED: LazyLock<JsRegex> = LazyLock::new(|| JsRegex::new(r"\bexport\s+(?:default\s+)?(?:async\s+)?(?:function|class|const|interface|type|enum)\b|\bexport\s*\{|^\s*(?:public|def)\s+\w+|^\s*func\s+[A-Z]\w*\(", "m"));
/// Ранний выход: вместе с BRANCH означает, что у работавшего пути появилась новая ветка выхода.
#[rustfmt::skip]
static GUARD: LazyLock<JsRegex> = LazyLock::new(|| JsRegex::new(r"^\s*(?:return\b|raise\b|throw\b|abort\b|panic\b|os\.exit|sys\.exit|process\.exit)", "m"));
#[rustfmt::skip]
static BRANCH: LazyLock<JsRegex> = LazyLock::new(|| JsRegex::new(r"^\s*(?:if|unless|elsif|elif|else\s+if|when|guard|switch|match)\b|^\s*\}\s*else\b", "m"));

type LexiconRow = (&'static str, f64, &'static [&'static str], &'static str, &'static str);

/// Рискованные конструкции в добавленных строках: ключ, вес, гипотезы, регекс, флаги. Класс
/// считается один раз на спан, иначе полсотни `await` перевесят одну строку с `eval`. Одиночных
/// `owner`, `role`, `admin`, `scope` в `authz` нет: в прикладном коде это имена полей.
#[rustfmt::skip]
const LEXICON: &[LexiconRow] = &[
    ("unchecked-error", 2.0, &["unchecked-error"], r"\b(?:try|except|catch|rescue|finally|panic|recover|unwrap\(\)|\.expect\(|raise|throw|err\s*!=\s*nil|errors\.(?:Is|As|New)|traceback|swallow)\b|catch\s*\([^)]*\)\s*\{\s*\}", ""),
    ("null-deref", 2.0, &["null-deref"], r"\b(?:None|nil|null|undefined|NoneType|Optional|nullable)\b|\?\.|!\.|\.get\(|getattr\(|hasattr\(", ""),
    ("off-by-one", 2.0, &["off-by-one", "boundary"], r"[<>]=|\b(?:len|count|size|length)\b|\.length\b|\brange\(|\[\s*-?\d+\s*[:\]]|\[\s*[a-z_]\w*\s*[-+]\s*1\s*\]|\b(?:first|last|head|tail|slice|substring|splice)\b", "i"),
    ("async-race", 2.0, &["async-race", "ordering"], r"\b(?:await|async|Promise\.(?:all|race|allSettled)|go\s+func|goroutine|threading|Thread\(|mutex|Mutex|RLock|atomic|select\s*\{|transaction|atomic_?block|setTimeout|defer\s|yield)\b", ""),
    ("resource-leak", 2.0, &["resource-leak"], r"\b(?:open\(|connect\(|connection|session|cursor|socket|stream|\.close\(\)|dispose|with\s+\w+\s*\(|defer\s+\w+\.Close|acquire|release|pool)\b", ""),
    ("injection", 3.0, &["injection"], r"\b(?:execute\(|executemany\(|raw\(|SELECT\s|INSERT\s|UPDATE\s|DELETE\s|innerHTML|dangerouslySetInnerHTML|eval\(|exec\(|os\.system|subprocess|shell\s*=\s*True|child_process|Marshal|pickle\.loads|yaml\.load\()", "i"),
    ("authz", 3.0, &["authz"], r"\b(?:permission|permissions|is_superuser|is_staff|has_perm|has_scope|authorize|authorized|authentication|unauthorized|forbidden|can_[a-z_]+|allowed_|denied|acl|401|403)\b", "i"),
    ("secret", 3.0, &["secret"], r"\b(?:secret|password|passwd|api_?key|private_?key|credential|token)\b", "i"),
    ("api-contract", 2.0, &["api-contract"], r"\b(?:def\s+\w+\(|function\s+\w+\(|func\s+\w+\(|class\s+\w+|interface\s+\w+|serializer|schema|migration|endpoint|route|@api|public\s+\w+\s+\w+\()", ""),
];
static LEXICON_RE: LazyLock<Vec<JsRegex>> =
    LazyLock::new(|| LEXICON.iter().map(|(_, _, _, re, flags)| JsRegex::new(re, flags)).collect());

/// Веса содержательных признаков — слагаемые.
const WEIGHTS: &[(&str, f64)] = &[
    ("shape:modified", 2.0),
    ("shape:dense-add", 1.0),
    ("shape:guard-insert", 3.0),
    ("api:exported-changed", 2.0),
    ("prescan:hit", 3.0),
    ("graph:caller-outside", 2.0),
    ("graph:cross-community", 1.0),
    ("prior:seen", 2.0),
];

/// Признаки поверхности — множители: сумма лексикона сверху не ограничена, и фиксированный штраф
/// за тестовый файл она перебивает.
const FACTORS: &[(&str, f64)] = &[
    ("path:test", 0.25),
    ("path:docs", 0.1),
    ("path:config", 0.6),
    ("path:sensitive", 1.5),
    ("shape:move-symmetry", 0.2),
];

/// Гипотеза → роль исполнителя.
fn role_of(hypothesis: &str) -> Option<&'static str> {
    Some(match hypothesis {
        "injection" | "authz" | "secret" => "security",
        "unchecked-error" | "null-deref" | "off-by-one" | "boundary" | "async-race" | "ordering" | "resource-leak" => {
            "correctness"
        }
        "api-contract" | "cross-boundary" => "architecture",
        _ => return None,
    })
}

#[derive(Default)]
struct Hunk<'a> {
    start: u64,
    end: u64,
    added: Vec<&'a str>,
    removed: Vec<&'a str>,
}

/// Хунк без добавленных строк спана не даёт: в новой версии смотреть не на что.
fn push_span(spans: &mut Vec<Value>, file: &str, hunk: Option<Hunk>) {
    let Some(h) = hunk.filter(|h| !h.added.is_empty()) else { return };
    spans.push(json!({
        "file": file,
        "startLine": h.start,
        "endLine": h.end,
        "added": h.added.len(),
        "removed": h.removed.len(),
        // Сколько строк новой версии придётся прочитать, чтобы осмотреть спан.
        "effort": h.end - h.start + 1,
        "addedText": h.added.join("\n"),
        "removedText": h.removed.join("\n"),
        "index": spans.len(),
    }));
}

/// Один хунк — один спан; вход — пары «файл, его секция диффа».
///
/// Строки `+++…` и `---…` внутри хунка — содержимое (`++i;`, SQL-комментарий): заголовки файла
/// стоят до первого `@@`. JS-копия их пропускает и сбивает нумерацию.
pub fn collect_spans(sections: &[(String, String)]) -> Vec<Value> {
    let mut spans = Vec::new();
    for (file, section) in sections {
        let mut next = 0u64;
        let mut hunk: Option<Hunk> = None;
        for raw in section.split('\n') {
            if let Some(h) = HUNK.captures(raw) {
                push_span(&mut spans, file, hunk.take());
                next = h[1].parse::<u32>().ok().filter(|n| *n > 0).unwrap_or(1).into();
                hunk = Some(Hunk { start: next, end: next, ..Hunk::default() });
                continue;
            }
            let Some(h) = hunk.as_mut() else { continue };
            if let Some(line) = raw.strip_prefix('-') {
                h.removed.push(line);
            } else if !raw.starts_with('\\') {
                // `\ No newline at end of file` — не строка файла; прочее без `+` — контекст.
                h.added.extend(raw.strip_prefix('+'));
                h.end = next;
                next += 1;
            }
        }
        push_span(&mut spans, file, hunk);
    }
    spans
}

fn token_bag(text: &str) -> HashMap<&str, usize> {
    let mut bag = HashMap::new();
    for t in TOKEN.find_iter(text) {
        *bag.entry(t.as_str()).or_insert(0) += 1;
    }
    bag
}

/// Доля токенов добавленного, которые есть и в удалённом: у перемещённого кода — 1.
fn move_symmetry(added: &str, removed: &str) -> f64 {
    let (a, b) = (token_bag(added), token_bag(removed));
    let total: usize = a.values().sum();
    if total == 0 || b.is_empty() {
        return 0.0;
    }
    let shared: usize = a.iter().map(|(t, n)| *n.min(b.get(t).unwrap_or(&0))).sum();
    shared as f64 / total as f64
}

fn num(v: &Value, key: &str) -> f64 {
    v.get(key).and_then(js_to_number).unwrap_or(f64::NAN)
}

fn str_of<'a>(v: &'a Value, key: &str) -> &'a str {
    v.get(key).and_then(Value::as_str).unwrap_or("")
}

fn list_of<'a>(v: &'a Value, key: &str) -> &'a [Value] {
    v.get(key).and_then(Value::as_array).map_or(&[], Vec::as_slice)
}

fn truthy<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    v.get(key).filter(|x| js_truthy(x))
}

fn no_dot_slash(path: &str) -> &str {
    path.strip_prefix("./").unwrap_or(path)
}

/// Факт относится к спану: тот же файл и строка внутри; без строки достаточно файла.
fn in_span(span: &Value, fact: &Value) -> bool {
    let file = truthy(fact, "file").map(js_to_string).unwrap_or_default();
    if no_dot_slash(&file) != no_dot_slash(str_of(span, "file")) {
        return false;
    }
    let line = num(fact, "line");
    !line.is_finite() || (line >= num(span, "startLine") && line <= num(span, "endLine"))
}

/// Что известно о файлах помимо диффа.
pub struct Facts<'a> {
    /// Класс роутера по пути; пути нет — класс неизвестен.
    pub classes: &'a Map<String, Value>,
    pub sensitive: HashSet<String>,
    pub added_paths: HashSet<String>,
    pub prior_paths: HashSet<String>,
    pub prescan: &'a [Value],
    pub blast: &'a [Value],
    pub weights: &'a Map<String, Value>,
    pub factors: &'a Map<String, Value>,
}

/// Перебивка из профиля; не-число выключает встроенное значение.
fn setting(over: &Map<String, Value>, table: &[(&str, f64)], key: &str) -> Option<f64> {
    match over.get(key) {
        Some(v) => v.as_f64(),
        None => table.iter().find(|(k, _)| *k == key).map(|(_, w)| *w),
    }
}

struct Cues<'a> {
    facts: &'a Facts<'a>,
    list: Vec<Value>,
    hypotheses: Vec<&'static str>,
    content: f64,
    factor: f64,
}

impl Cues<'_> {
    fn push(&mut self, key: &str, weight: f64, evidence: String, hypotheses: &[&'static str]) {
        if weight == 0.0 {
            return;
        }
        self.content += weight;
        for h in hypotheses {
            if !self.hypotheses.contains(h) {
                self.hypotheses.push(h);
            }
        }
        self.list.push(json!({
            "key": key, "weight": num_json(weight), "kind": "content", "evidence": evidence, "hypotheses": hypotheses,
        }));
    }

    fn add(&mut self, key: &str, evidence: &str, hypotheses: &[&'static str]) {
        let weight = setting(self.facts.weights, WEIGHTS, key).unwrap_or(0.0);
        self.push(key, weight, js_slice_utf16(evidence, 200), hypotheses);
    }

    fn scale(&mut self, key: &str, evidence: &str) {
        let Some(factor) = setting(self.facts.factors, FACTORS, key).filter(|f| *f != 1.0) else { return };
        self.factor *= factor;
        self.list.push(json!({
            "key": key, "factor": num_json(factor), "kind": "surface",
            "evidence": js_slice_utf16(evidence, 200), "hypotheses": [],
        }));
    }
}

/// Признаки одного спана: `cues`, `content`, `factor`, `score`, `hypotheses`, `addedFile`.
pub fn collect_cues(span: &Value, facts: &Facts) -> Value {
    let mut cues = Cues { facts, list: Vec::new(), hypotheses: Vec::new(), content: 0.0, factor: 1.0 };
    let file = str_of(span, "file");
    let (added_text, removed_text) = (str_of(span, "addedText"), str_of(span, "removedText"));
    let (added, removed, effort) = (num(span, "added"), num(span, "removed"), num(span, "effort"));
    let count = |n: f64| js_number_to_string(n);

    if added > 0.0 && removed > 0.0 {
        cues.add("shape:modified", &format!("+{} / -{}", count(added), count(removed)), &[]);
    }
    if added / effort > 0.8 {
        cues.add("shape:dense-add", &format!("{} из {} строк добавлены", count(added), count(effort)), &[]);
    }
    // effort > added — в хунке есть контекст, значит, код существовал до правки.
    if effort > added && GUARD.is_match(added_text) && BRANCH.is_match(added_text) {
        let first = added_text.split('\n').find(|l| BRANCH.is_match(l)).unwrap_or("");
        cues.add("shape:guard-insert", js_trim(first), &["api-contract", "unchecked-error"]);
    }
    let symmetry = if removed > 0.0 { move_symmetry(added_text, removed_text) } else { 0.0 };
    if symmetry > 0.9 {
        let evidence = format!("{}% токенов совпадают с удалёнными", (symmetry * 100.0 + 0.5).floor());
        cues.scale("shape:move-symmetry", &evidence);
    }

    if TEST_PATH.is_match(file) {
        cues.scale("path:test", file);
    }
    match facts.classes.get(file).and_then(Value::as_str) {
        Some(class @ ("docs" | "skip")) => cues.scale("path:docs", &format!("класс {class}")),
        Some("config") => cues.scale("path:config", "класс config"),
        _ => {}
    }
    if facts.sensitive.contains(file) {
        cues.scale("path:sensitive", file);
    }

    for ((key, weight, hypotheses, ..), re) in LEXICON.iter().zip(LEXICON_RE.iter()) {
        let (hits, Some(first)) = re.count(added_text) else { continue };
        let key = format!("lex:{key}");
        let weight = setting(facts.weights, &[], &key).unwrap_or(*weight);
        cues.push(&key, weight, format!("{hits}× {}", js_slice_utf16(js_trim(first), 60)), hypotheses);
    }

    if EXPORTED.is_match(added_text) {
        cues.add("api:exported-changed", "изменён экспортируемый символ", &["api-contract"]);
    }
    if let Some(dep) = facts.blast.iter().find(|d| in_span(span, d)) {
        let caller = js_template(truthy(dep, "caller").or(dep.get("symbol")));
        let at = format!("{caller} → {}:{}", js_template(dep.get("file")), js_template(dep.get("line")));
        cues.add("graph:caller-outside", &at, &["cross-boundary"]);
        if truthy(dep, "crossCommunity").is_some() {
            cues.add("graph:cross-community", &js_template(dep.get("file")), &["cross-boundary"]);
        }
    }
    if let Some(p) = facts.prescan.iter().find(|p| in_span(span, p)) {
        let title = truthy(p, "title").or(truthy(p, "ruleId")).map_or_else(|| "prescan".into(), js_to_string);
        cues.add("prescan:hit", &title, &[]);
    }
    if facts.prior_paths.contains(file) {
        cues.add("prior:seen", "путь встречался в прошлых находках", &[]);
    }

    // Содержание складывается, поверхность умножает: «что найдено» и «сколько это здесь стоит».
    let score: f64 = js_to_fixed(cues.content.max(0.0) * cues.factor, 3).parse().unwrap_or(0.0);
    json!({
        "cues": cues.list,
        "content": num_json(cues.content),
        "factor": num_json(cues.factor),
        "score": num_json(score),
        "hypotheses": cues.hypotheses,
        "addedFile": facts.added_paths.contains(file),
    })
}

/// Порядок по плотности (очки на строку эффорта в степени `exponent`): номер спана и плотность.
/// При равенстве — порядок диффа, чтобы прогоны совпадали.
pub fn rank_spans(spans: &[Value], exponent: f64) -> Vec<(usize, f64)> {
    let mut ranked: Vec<(usize, f64)> = spans
        .iter()
        .enumerate()
        .map(|(i, s)| (i, num(s, "score").max(0.0) / num(s, "effort").max(1.0).powf(exponent)))
        .collect();
    let index = |i: usize| num(&spans[i], "index");
    ranked.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| index(a.0).total_cmp(&index(b.0))));
    ranked
}

/// Роли по гипотезам в постоянном порядке. Пусто — спец-гипотезы нет, спан берёт общий проход.
pub fn roles_for_hypotheses(hypotheses: &[String]) -> Vec<&'static str> {
    ["security", "correctness", "architecture"]
        .into_iter()
        .filter(|role| hypotheses.iter().any(|h| role_of(h) == Some(role)))
        .collect()
}

pub struct BriefOptions<'a> {
    pub base_margin: f64,
    pub min_margin: f64,
    pub max_margin: f64,
    /// Сумма строк контекста на все спаны; None — `base_margin` на каждый, кому нужен контекст.
    pub budget: Option<f64>,
    pub max_cues: usize,
    pub classes: &'a Map<String, Value>,
    pub sensitive: HashSet<String>,
}

/// Окна контекста: каждому нижняя граница, остаток — пропорционально плотности, с потолком.
/// Добавленному файлу окна нет: его содержимое целиком в диффе (RFC 04).
fn allocate_margins(ranked: &[Value], o: &BriefOptions) -> Vec<f64> {
    let whole_in_diff = |s: &Value| truthy(s, "addedFile").is_some();
    let mut out: Vec<f64> = ranked.iter().map(|s| if whole_in_diff(s) { 0.0 } else { o.min_margin }).collect();
    let need: Vec<(usize, f64)> = ranked
        .iter()
        .enumerate()
        .filter(|(_, s)| !whole_in_diff(s))
        .map(|(i, s)| (i, num(s, "density").max(0.0)))
        .collect();
    let budget = o.budget.unwrap_or(o.base_margin * need.len() as f64);
    let left = budget - need.len() as f64 * o.min_margin;
    if left <= 0.0 || need.is_empty() {
        return out;
    }
    let total: f64 = need.iter().map(|(_, d)| d).sum();
    let room = o.max_margin - o.min_margin;
    if total <= 0.0 {
        // Признаков нет ни у кого — поровну.
        let even = room.min((left / need.len() as f64).floor());
        for (i, _) in need {
            out[i] = o.min_margin + even;
        }
        return out;
    }
    for (i, density) in &need {
        out[*i] = o.min_margin + room.min((left * (density / total)).floor());
    }
    // Недораздача из-за потолка и округления возвращается верху ранжирования.
    let mut rest = budget - out.iter().sum::<f64>();
    for (i, _) in need {
        if rest <= 0.0 {
            break;
        }
        let give = (o.max_margin - out[i]).min(rest);
        if give > 0.0 {
            out[i] += give;
            rest -= give;
        }
    }
    out
}

/// Может ли находка из файла блокировать merge: правило `chunkNeedsSpecialists`, названное вслух.
fn stakes_for(file: &str, o: &BriefOptions) -> &'static str {
    let logic = o.classes.get(file).and_then(Value::as_str) == Some("logic");
    if logic || o.sensitive.contains(file) {
        "blocking"
    } else {
        "advisory"
    }
}

fn is_surface(cue: &Value) -> bool {
    str_of(cue, "kind") == "surface"
}

/// Наряды в порядке ранжирования.
pub fn build_briefs(ranked: &[Value], o: &BriefOptions) -> Vec<Value> {
    let margins = allocate_margins(ranked, o);
    let field = |s: &Value, key: &str| s.get(key).cloned().unwrap_or(Value::Null);
    let weight = |c: &Value| c.get("weight").and_then(Value::as_f64).unwrap_or(0.0);
    let brief = |(i, (s, margin)): (usize, (&Value, f64))| {
        let file = str_of(s, "file");
        // Сначала содержательные по убыванию веса: читают «что найдено», а не «на что поделено».
        let mut cues = list_of(s, "cues").to_vec();
        cues.sort_by(|a, b| is_surface(a).cmp(&is_surface(b)).then(weight(b).total_cmp(&weight(a))));
        cues.truncate(o.max_cues);
        let hypotheses: Vec<String> = list_of(s, "hypotheses").iter().map(js_to_string).collect();
        json!({
            "id": format!("{file}#{}-{}", js_template(s.get("startLine")), js_template(s.get("endLine"))),
            "rank": i + 1,
            "file": file,
            "startLine": field(s, "startLine"),
            "endLine": field(s, "endLine"),
            "score": field(s, "score"),
            "density": num_json(js_to_fixed(num(s, "density").max(0.0), 4).parse().unwrap_or(0.0)),
            "effort": field(s, "effort"),
            "cues": cues,
            "hypotheses": hypotheses,
            "roles": roles_for_hypotheses(&hypotheses),
            "contextMargin": num_json(margin),
            "stakes": stakes_for(file, o),
        })
    };
    ranked.iter().zip(margins).enumerate().map(brief).collect()
}

/// Наряд для человека и лога.
pub fn format_brief(b: &Value) -> String {
    let text = |key: &str| js_template(b.get(key));
    let join = |key: &str, sep: &str| list_of(b, key).iter().map(js_to_string).collect::<Vec<_>>().join(sep);
    let cue = |c: &Value| {
        let key = js_template(c.get("key"));
        if is_surface(c) {
            return format!("{key}×{}", js_template(c.get("factor")));
        }
        let plus = if num(c, "weight") > 0.0 { "+" } else { "" };
        format!("{key}{plus}{}", js_template(c.get("weight")))
    };
    let cues: Vec<String> = list_of(b, "cues").iter().map(cue).collect();
    let roles = if list_of(b, "roles").is_empty() { "—".to_string() } else { join("roles", ",") };
    let mut out = format!(
        "#{:>3} {}:{}-{} · score {} · ±{} · {roles} · {}",
        text("rank"),
        text("file"),
        text("startLine"),
        text("endLine"),
        text("score"),
        text("contextMargin"),
        text("stakes")
    );
    if !cues.is_empty() {
        out += &format!("\n      {}", cues.join(" "));
    }
    if !list_of(b, "hypotheses").is_empty() {
        out += &format!("\n      гипотезы: {}", join("hypotheses", ", "));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spans(body: &str) -> Vec<Value> {
        collect_spans(&[("src/a.c".into(), format!("--- a/src/a.c\n+++ b/src/a.c\n{body}"))])
    }

    #[test]
    fn plus_plus_and_dash_dash_lines_are_content() {
        let s = spans("@@ -5,3 +5,3 @@\n a\n--- old comment\n+++i;\n+j;\n b");
        assert_eq!(s.len(), 1);
        assert_eq!((&s[0]["added"], &s[0]["removed"]), (&json!(2), &json!(1)));
        assert_eq!(s[0]["addedText"], "++i;\nj;");
        assert_eq!((&s[0]["startLine"], &s[0]["endLine"]), (&json!(5), &json!(8)));
    }

    #[test]
    fn hostile_hunk_headers_do_not_panic() {
        let s = spans("@@ -1 +99999999999999999999 @@\n+a\n@@ -1 +4294967295 @@\n+a\n+b\n@@ -0,0 +0,0 @@\n+c");
        let starts: Vec<_> = s.iter().map(|x| x["startLine"].clone()).collect();
        assert_eq!(starts, [json!(1), json!(4294967295u32), json!(1)]);
    }

    #[test]
    fn margins_never_exceed_budget() {
        let none = Map::new();
        let ranked = [
            json!({"file": "a", "density": 9.0}),
            json!({"file": "b", "density": 0.1}),
            json!({"file": "c", "addedFile": true}),
        ];
        let o = BriefOptions {
            base_margin: 40.0,
            min_margin: 8.0,
            max_margin: 80.0,
            budget: None,
            max_cues: 6,
            classes: &none,
            sensitive: HashSet::new(),
        };
        assert_eq!(allocate_margins(&ranked, &o), [72.0, 8.0, 0.0]);
    }
}
