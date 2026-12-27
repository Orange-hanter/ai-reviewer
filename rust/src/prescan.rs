//! Порт `lib/prescan.mjs`, `lib/prescan-shared.mjs` и сводной части `lib/prescan-runner.mjs`:
//! детерминированный prescan до LLM. ast-grep — в [`crate::astgrep`].
//!
//! Запуск линтеров, проверка файлов и временный каталог остались в JS; здесь — отбор файлов,
//! аргументы линтера, разбор его вывода, дедуп с находками LLM и сводка.
//!
//! Пути, тексты и числа приходят из диффа PR и вывода линтеров. Паника на них оборвала бы прогон
//! мимо гейта, поэтому индексации и `unwrap` по данным входа здесь нет, а регексы — только из
//! профиля проекта.

use std::collections::{HashMap, HashSet};

use anyhow::{Context, Result};
use serde_json::{json, Map, Value};

use crate::blast_findings::num_json;
use crate::findings::{js_number_or_zero, js_to_number, js_to_string, js_trim, js_truthy};
use crate::js_regex::JsRegex;
use crate::report::js_slice_utf16;
use crate::structure_evidence::js_number_to_string;

/// Блок-правила eslint по умолчанию.
pub const DEFAULT_BLOCK_RULES: [&str; 2] = ["no-restricted-imports", "no-restricted-globals"];

/// Правила eslint, которые всегда `nit`.
const NIT_RULES: [&str; 1] = ["max-len"];

/// `` `${v}` `` для поля: отсутствующий ключ — `undefined`.
pub(crate) fn js_template(v: Option<&Value>) -> String {
    match v {
        None => "undefined".into(),
        Some(Value::Number(n)) => js_number_to_string(n.as_f64().unwrap_or(f64::NAN)),
        Some(v) => js_to_string(v),
    }
}

/// `String(v || fallback)`.
pub(crate) fn string_or(v: Option<&Value>, fallback: &str) -> String {
    v.filter(|v| js_truthy(v)).map_or_else(|| fallback.into(), js_to_string)
}

/// Раскладка каталогов проекта: где лежит код, который линтуем.
#[derive(Debug, Clone, Default)]
pub struct Layout {
    pub app_dir: String,
    pub app_prefix: Option<JsRegex>,
    pub lintable: Option<JsRegex>,
}

/// Регекс профиля как `[source, flags]`; null — не задан. Не компилируется — ошибка, а не «нет
/// регекса»: без `lintable` prescan молча не нашёл бы ни одного файла.
pub fn profile_regex(v: Option<&Value>, name: &str) -> Result<Option<JsRegex>> {
    let Some(pair) = v.and_then(Value::as_array) else { return Ok(None) };
    let part = |i: usize| pair.get(i).and_then(Value::as_str).unwrap_or("");
    JsRegex::parse(part(0), part(1)).map(Some).with_context(|| format!("регекс профиля '{name}' не разобран: {}", part(0)))
}

impl Layout {
    pub fn from_value(v: Option<&Value>) -> Result<Self> {
        let get = |key: &str| v.and_then(|v| v.get(key));
        Ok(Layout {
            app_dir: string_or(get("appDir"), ""),
            app_prefix: profile_regex(get("appPrefix"), "layout.layerDirs")?,
            lintable: profile_regex(get("lintable"), "layout.lintable")?,
        })
    }

    fn prefix(&self) -> Option<String> {
        (!self.app_dir.is_empty()).then(|| format!("{}/", self.app_dir))
    }
}

/// Путь как в git diff → путь от корня репозитория.
pub fn normalize_app_path(path: &str, layout: &Layout) -> String {
    let Some(prefix) = layout.prefix() else { return path.into() };
    if path == layout.app_dir || path.starts_with(&prefix) {
        return path.into();
    }
    // Diff иногда приходит путями без каталога приложения (монорепо-инструменты): вернуть
    // префикс можно только известным слоям, иначе `docs/x.ts` уехал бы в `app/docs/x.ts`.
    if layout.app_prefix.as_ref().is_some_and(|re| re.is_match(path)) {
        return prefix + path;
    }
    path.into()
}

pub fn is_lintable_path(path: &str, layout: &Layout) -> bool {
    layout.lintable.as_ref().is_some_and(|re| re.is_match(&normalize_app_path(path, layout)))
}

/// Lintable-файл: путь от корня репозитория и ключ из diff (`+++ b/...`).
#[derive(Debug, Clone, PartialEq)]
pub struct LintableEntry {
    pub app_path: String,
    pub diff_key: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct LintableSelection {
    pub entries: Vec<LintableEntry>,
    /// Сколько lintable-файлов было до обрезки.
    pub total: usize,
    pub truncated: bool,
}

/// `slice(0, max)`: сколько элементов останется.
fn slice_len(len: usize, max: f64) -> usize {
    let k = if max.is_nan() { 0.0 } else { max.trunc() };
    (if k < 0.0 { (len as f64 + k).max(0.0) } else { k.min(len as f64) }) as usize
}

/// Lintable-файлы без дублей по пути приложения, не больше `max`.
pub fn select_lintable_entries(changed_paths: &[String], max: f64, layout: &Layout) -> LintableSelection {
    let mut seen = HashSet::new();
    let mut entries = Vec::new();
    for diff_key in changed_paths.iter().filter(|p| is_lintable_path(p, layout)) {
        let app_path = normalize_app_path(diff_key, layout);
        if seen.insert(app_path.clone()) {
            entries.push(LintableEntry { app_path, diff_key: diff_key.clone() });
        }
    }
    let total = entries.len();
    entries.truncate(slice_len(total, max));
    LintableSelection { truncated: entries.len() < total, entries, total }
}

/// «Путь приложения → ключ diff».
pub type PathMap = HashMap<String, String>;

/// Ключ `finding.file` — путь как в diff: по нему находка встаёт в строку и дедуплицируется с LLM.
pub fn resolve_diff_key(app_path: &str, path_map: &PathMap, layout: &Layout) -> String {
    let norm = normalize_app_path(app_path, layout);
    path_map.get(&norm).cloned().unwrap_or(norm)
}

/// `path.relative(from, to)` для абсолютных путей в posix-нотации.
fn relative(from: &str, to: &str) -> String {
    fn parts(path: &str) -> Vec<&str> {
        let mut out = Vec::new();
        for part in path.split('/') {
            match part {
                "" | "." => {}
                ".." => drop(out.pop()),
                p => out.push(p),
            }
        }
        out
    }
    let (from, to) = (parts(from), parts(to));
    let common = from.iter().zip(&to).take_while(|(a, b)| a == b).count();
    let up = std::iter::repeat_n("..", from.len() - common);
    up.chain(to.iter().skip(common).copied()).collect::<Vec<_>>().join("/")
}

fn is_windows(path: &str) -> bool {
    path.starts_with(r"\\") || matches!(path.as_bytes(), [drive, b':', ..] if drive.is_ascii_alphabetic())
}

/// Разделители — `/`. Обратный слэш заменяется только в пути Windows: в POSIX это символ имени, и
/// файл `app/server\net.ts` из PR выдал бы себя за `app/server/net.ts` из `astgrep.allow`.
fn with_slashes(path: &str) -> String {
    if is_windows(path) { path.replace('\\', "/") } else { path.into() }
}

fn is_absolute(path: &str) -> bool {
    path.starts_with('/') || is_windows(path)
}

/// Абсолютный путь внутри `root` → путь от `root`.
fn inside_root(path: &str, root: &str) -> Option<String> {
    let rel = relative(root, path);
    let outside = !path.starts_with('/') || rel.is_empty() || rel == ".." || rel.starts_with("../");
    (!outside).then_some(rel)
}

/// Путь из вывода линтера → путь от корня репозитория `root`.
///
/// Файл внутри `root` — всегда относительно него: каталог по имени `app_dir` бывает и в пути к
/// самому checkout'у (`/srv/app/app/server/a.ts`), и поиск `/app/` нашёл бы его первым. Поиск — для
/// путей вне `root`: линтер мог раскрыть симлинк или работать в другом контейнере.
pub fn tool_path_to_app_path(path: &str, root: &str, layout: &Layout) -> String {
    let prefix = layout.prefix();
    let norm = with_slashes(path);
    if prefix.as_ref().is_some_and(|p| norm.starts_with(p)) {
        return norm;
    }
    if let Some(rel) = inside_root(&norm, root) {
        return normalize_app_path(&rel, layout);
    }
    if let Some(prefix) = &prefix {
        if let Some((_, rest)) = norm.split_once(&format!("/{prefix}")) {
            return format!("{prefix}{rest}");
        }
    }
    if is_absolute(&norm) { norm } else { normalize_app_path(&norm, layout) }
}

/// Ключ diff для файла из вывода линтера.
///
/// Путь вне `root` привязан к репозиторию только каталогом `app_dir`, а он может встретиться в пути
/// несколько раз (`/srv/app/app/server/a.ts`) — тогда верен вариант, который линтеру и передавали.
/// Внутри `root` путь известен точно, и подбирать его нельзя: находка ушла бы в чужой файл.
pub fn tool_diff_key(path: &str, root: &str, path_map: &PathMap, layout: &Layout) -> String {
    let app_path = tool_path_to_app_path(path, root, layout);
    let norm = with_slashes(path);
    let guess = is_absolute(&norm) && inside_root(&norm, root).is_none() && !path_map.contains_key(&app_path);
    if let Some(prefix) = layout.prefix().filter(|_| guess) {
        let mut rest = norm.as_str();
        while let Some((_, tail)) = rest.split_once('/') {
            if let Some(key) = path_map.get(tail).filter(|_| tail.starts_with(&prefix)) {
                return key.clone();
            }
            rest = tail;
        }
    }
    resolve_diff_key(&app_path, path_map, layout)
}

/// Путь файла → позиционный аргумент линтера. Пути приходят из диффа PR: файл
/// `--config=evil.ts` без префикса eslint/ast-grep прочли бы как опцию. `./` вместо `--` —
/// потому что eslint может идти через `npx`, который `--` трактует сам; обычные пути не меняются.
pub fn tool_path_arg(path: &str) -> String {
    if path.starts_with('-') { format!("./{path}") } else { path.into() }
}

/// Что запускать: отобранные файлы, их аргументы (пути от `app_dir` — cwd линтера) и строка лога,
/// если файлов больше лимита.
pub fn plan(tool: &str, changed_paths: &[String], max: f64, app_dir: &str, layout: &Layout) -> Value {
    let sel = select_lintable_entries(changed_paths, max, layout);
    let prefix = format!("{app_dir}/");
    let args = sel.entries.iter().map(|e| {
        let path = if app_dir.is_empty() { None } else { e.app_path.strip_prefix(&prefix) };
        tool_path_arg(path.unwrap_or(&e.app_path))
    });
    let limit = js_number_to_string(max);
    let log = sel.truncated.then(|| match tool {
        "eslint" => format!("prescan: lintable файлов {} > лимита {limit} — сканируем первые {limit}", sel.total),
        _ => format!("prescan {tool}: lintable файлов {} > лимита {limit}", sel.total),
    });
    json!({
        "args": args.collect::<Vec<_>>(),
        "pathMap": sel.entries.iter().map(|e| [&e.app_path, &e.diff_key]).collect::<Vec<_>>(),
        "total": sel.total,
        "truncated": sel.truncated,
        "log": log,
    })
}

/// Секция промпта: что линтеры уже нашли и повторять не нужно.
pub fn prompt_section(findings: &[Value]) -> String {
    if findings.is_empty() {
        return String::new();
    }
    let field = |f: &Value, key: &str| js_template(f.get(key));
    let lines: Vec<String> = findings
        .iter()
        .map(|f| {
            let (severity, file, line) = (field(f, "severity"), field(f, "file"), field(f, "line"));
            format!("- [{severity}] `{file}:{line}` — {}: {}", field(f, "title"), field(f, "body"))
        })
        .collect();
    format!(
        "{}\n\nDo NOT repeat these deterministic pre-scan findings (eslint/ast-grep) — they are already reported.",
        lines.join("\n")
    )
}

/// Ненулевой код линтера: строка лога и `error` на случай пустого stdout. Код 0 — ни того ни другого.
pub fn tool_failure(label: &str, code: f64, stdout: &str, stderr: &str) -> (Option<String>, Option<String>) {
    if code == 0.0 {
        return (None, None);
    }
    let raw = if stderr.is_empty() { stdout } else { stderr };
    let raw = js_trim(raw);
    let msg = js_slice_utf16(raw, 300);
    let sep = if msg.is_empty() { "" } else { ": " };
    let log = format!("prescan {label} exit {}{sep}{msg}", js_number_to_string(code));
    // Пустой `error` читался бы как «ошибки нет».
    let error = if raw.is_empty() { "empty stdout" } else { raw };
    (Some(log), Some(js_slice_utf16(error, 200)))
}

/// Блок-правила: null — `default`.
pub fn block_rule_set(rules: Option<&Value>, default: &[&str]) -> HashSet<String> {
    match rules.and_then(Value::as_array) {
        Some(rules) => rules.iter().map(js_to_string).collect(),
        None => default.iter().map(|s| s.to_string()).collect(),
    }
}

/// Правило eslint → severity; `level: None` — поля нет, действует 2 (error).
pub fn eslint_severity(rule_id: &str, level: Option<&Value>, block_rules: &HashSet<String>) -> &'static str {
    if block_rules.contains(rule_id) {
        return "critical";
    }
    if NIT_RULES.contains(&rule_id) {
        return "nit";
    }
    if level.is_none_or(|v| v.as_f64() == Some(2.0)) { "major" } else { "minor" }
}

/// Находка линтера в общей форме; `source` — [инструмент, поле `model`].
pub(crate) fn tool_finding(source: [&str; 2], rule_id: &str, file: &str, line: f64, severity: &str, body: &str, block: bool) -> Value {
    json!({
        "file": file,
        "line": num_json(line),
        "severity": severity,
        "confidence": 1,
        "title": format!("{}: {rule_id}", source[0]),
        "body": js_trim(body),
        "model": source[1],
        "prescan": true,
        "ruleId": rule_id,
        "prescanBlock": block,
    })
}

/// Вывод `eslint --format json` → находки.
pub fn eslint_findings(files: &[Value], block_rules: &HashSet<String>, path_map: &PathMap, root: &str, layout: &Layout) -> Vec<Value> {
    let mut findings = Vec::new();
    for file in files {
        let key = tool_diff_key(&string_or(file.get("filePath"), ""), root, path_map, layout);
        for msg in file.get("messages").and_then(Value::as_array).into_iter().flatten() {
            let level = msg.get("severity");
            if !js_truthy(msg) || level.and_then(Value::as_f64) == Some(0.0) {
                continue;
            }
            let rule = string_or(msg.get("ruleId"), "eslint");
            findings.push(tool_finding(
                ["eslint", "eslint-prescan"],
                &rule,
                &key,
                js_number_or_zero(msg.get("line")),
                eslint_severity(&rule, level, block_rules),
                &string_or(msg.get("message"), ""),
                block_rules.contains(&rule),
            ));
        }
    }
    findings
}

fn location_key(file: &str, line: Option<&Value>) -> String {
    match line.and_then(js_to_number) {
        Some(l) if l > 0.0 => format!("{file}|{}", js_number_to_string(((l - 1.0) / 3.0).floor())),
        _ => format!("{file}|out"),
    }
}

/// Место находки: файл и корзина по три строки.
pub fn finding_location_key(f: &Value) -> String {
    location_key(&js_template(f.get("file")), f.get("line"))
}

/// Одна и та же точка кода приходит и с префиксом `app_dir` (от линтера), и без него (из diff):
/// сравниваем оба варианта, иначе дедуп с LLM промахивается ровно на этом префиксе.
fn location_keys(f: &Value, app_dir: &str) -> Vec<String> {
    let mut keys = vec![finding_location_key(f)];
    let file = string_or(f.get("file"), "");
    if !app_dir.is_empty() && !file.is_empty() {
        let prefix = format!("{app_dir}/");
        let other = file.strip_prefix(&prefix).map_or_else(|| format!("{prefix}{file}"), String::from);
        keys.push(location_key(&other, f.get("line")));
    }
    keys
}

fn severity_rank(f: &Value) -> u8 {
    match f.get("severity").and_then(Value::as_str) {
        Some("critical") => 0,
        Some("major") => 1,
        Some("minor") => 2,
        Some("nit") => 3,
        _ => 9,
    }
}

/// Номера LLM-находок, которых prescan ещё не покрыл.
///
/// Покрытие — только prescan-находкой НЕ НИЖЕ по severity. Корзина — это три строки, а не тема:
/// `max-len` на соседней строке не говорит ничего о critical «SQL-инъекция» (RFC 17).
pub fn uncovered_by_prescan(llm: &[Value], prescan: &[Value], app_dir: &str) -> Vec<usize> {
    let mut covered: HashMap<String, u8> = HashMap::new();
    for f in prescan {
        let rank = severity_rank(f);
        for key in location_keys(f, app_dir) {
            covered.entry(key).and_modify(|r| *r = rank.min(*r)).or_insert(rank);
        }
    }
    let is_covered = |f: &Value| {
        let rank = severity_rank(f);
        location_keys(f, app_dir).iter().any(|k| covered.get(k).is_some_and(|c| *c <= rank))
    };
    llm.iter().enumerate().filter(|(_, f)| !is_covered(f)).map(|(i, _)| i).collect()
}

/// Сводка двух линтеров: всё, кроме самих находок. Полей без значения в ответе нет.
pub fn combine(eslint: &Value, astgrep: &Value) -> Value {
    let both = [eslint, astgrep];
    let join = |key: &str, sep: &str| -> Option<String> {
        let parts: Vec<String> = both.iter().map(|r| string_or(r.get(key), "")).filter(|s| !s.is_empty()).collect();
        (!parts.is_empty()).then(|| parts.join(sep))
    };
    let count = |r: &Value, key: &str| r.get(key).and_then(Value::as_f64).unwrap_or(0.0);
    let scanned = both.iter().map(|r| count(r, "scanned")).find(|n| *n != 0.0).unwrap_or(0.0);
    let total = both.iter().map(|r| count(r, "lintableTotal")).fold(0.0, f64::max);
    let mut out = Map::new();
    out.insert("promptSection".into(), json!(join("promptSection", "\n\n").unwrap_or_default()));
    out.insert("scanned".into(), num_json(scanned));
    if total > 0.0 {
        out.insert("lintableTotal".into(), num_json(total));
    }
    out.insert("truncated".into(), json!(both.iter().any(|r| r.get("truncated").is_some_and(js_truthy))));
    for (key, sep) in [("skipped", "+"), ("error", "; ")] {
        if let Some(text) = join(key, sep) {
            out.insert(key.into(), json!(text));
        }
    }
    Value::Object(out)
}

/// Строка лога о prescan; `result.findings` — число находок.
pub fn format_log(result: &Value) -> String {
    let field = |key: &str| js_template(result.get(key));
    let truncated = if result.get("truncated").is_some_and(js_truthy) {
        format!(" (truncated from {})", field("lintableTotal"))
    } else {
        String::new()
    };
    let by_tool = result.get("byTool").filter(|v| js_truthy(v)).map_or_else(String::new, |t| {
        format!(" [eslint:{}, ast-grep:{}]", js_template(t.get("eslint")), js_template(t.get("astgrep")))
    });
    let error = string_or(result.get("error"), "");
    let error = if error.is_empty() { error } else { format!(" (warn: {})", js_slice_utf16(&error, 80)) };
    format!("{} issue(s) on {} file(s){truncated}{by_tool}{error}", field("findings"), field("scanned"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn layout(app_dir: &str) -> Layout {
        Layout::from_value(Some(&json!({
            "appDir": app_dir,
            "appPrefix": if app_dir.is_empty() { Value::Null } else { json!(["^(?:client|server|shared)/", ""]) },
            "lintable": [r"\.(?:ts|tsx)$", "i"],
        })))
        .unwrap()
    }

    fn paths(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn app_prefix_returns_only_to_known_layers() {
        let l = layout("app");
        assert_eq!(normalize_app_path("server/a.ts", &l), "app/server/a.ts");
        assert_eq!(normalize_app_path("app/server/a.ts", &l), "app/server/a.ts");
        assert_eq!(normalize_app_path("docs/a.ts", &l), "docs/a.ts");
        assert_eq!(normalize_app_path("server/a.ts", &layout("")), "server/a.ts");
    }

    #[test]
    fn broken_profile_regex_is_an_error() {
        let e = Layout::from_value(Some(&json!({ "lintable": ["(", "i"] }))).unwrap_err();
        assert!(e.to_string().contains("layout.lintable"));
    }

    #[test]
    fn plan_dedupes_caps_and_guards_argv() {
        let changed = paths(&["server/a.ts", "app/server/a.ts", "README.md", "app/--config=evil.ts", "app/b.ts"]);
        let p = plan("eslint", &changed, 2.0, "app", &layout("app"));
        assert_eq!(p["args"], json!(["server/a.ts", "./--config=evil.ts"]));
        assert_eq!(p["pathMap"][0], json!(["app/server/a.ts", "server/a.ts"]));
        assert_eq!((&p["total"], &p["truncated"]), (&json!(3), &json!(true)));
        assert_eq!(p["log"], "prescan: lintable файлов 3 > лимита 2 — сканируем первые 2");
        assert_eq!(plan("eslint", &changed, 3.0, "app", &layout("app"))["log"], Value::Null);
    }

    #[test]
    fn tool_paths_come_back_to_repo_root() {
        let l = layout("app");
        for (path, root, want) in [
            ("/repo/app/server/a.ts", "/repo", "app/server/a.ts"),
            ("server/a.ts", "/repo/app", "app/server/a.ts"),
            (r"C:\repo\app\server\a.ts", "/repo", "app/server/a.ts"),
            ("/repo/tools/a.ts", "/repo", "tools/a.ts"),
            ("/other/a.ts", "/repo", "/other/a.ts"),
            ("/repo", "/repo", "/repo"),
            // Checkout лежит в каталоге с именем app_dir.
            ("/srv/app/app/server/a.ts", "/srv/app", "app/server/a.ts"),
            ("/srv/app/tools/a.ts", "/srv/app", "tools/a.ts"),
            ("/app/server/a.ts", "/", "app/server/a.ts"),
            // Другой корень: симлинк или контейнер.
            ("/mnt/repo/app/docs/a.ts", "/repo", "app/docs/a.ts"),
        ] {
            assert_eq!(tool_path_to_app_path(path, root, &l), want, "{path} от {root}");
        }
    }

    #[test]
    fn path_outside_root_is_matched_to_linted_file() {
        let l = layout("app");
        let map = PathMap::from([("app/server/a.ts".to_string(), "server/a.ts".to_string())]);
        assert_eq!(tool_diff_key("/srv/app/app/server/a.ts", "/other", &map, &l), "server/a.ts");
        assert_eq!(tool_diff_key("/srv/app/server/a.ts", "/other", &map, &l), "server/a.ts");
        assert_eq!(tool_diff_key("/srv/app/app/b.ts", "/other", &map, &l), "app/app/b.ts");
    }

    #[test]
    fn file_in_repo_cannot_pose_as_another() {
        let l = layout("app");
        let map = PathMap::from([("app/server/net.ts".to_string(), "app/server/net.ts".to_string())]);
        for file in [r"app/server\net.ts", r"app/x\app/server/net.ts", "x/app/server/net.ts", "..x/app/server/net.ts"] {
            assert_eq!(tool_diff_key(&format!("/repo/{file}"), "/repo", &map, &l), file);
        }
        assert_eq!(tool_diff_key(r"x\app/server/net.ts", "/repo", &map, &l), r"x\app/server/net.ts");
    }

    #[test]
    fn dropped_files_are_always_reported() {
        assert!(select_lintable_entries(&paths(&["a.ts"]), f64::NAN, &layout("")).truncated);
        assert!(!select_lintable_entries(&paths(&["a.ts"]), 1.0, &layout("")).truncated);
    }

    #[test]
    fn eslint_severity_mapping() {
        let rules = block_rule_set(None, &DEFAULT_BLOCK_RULES);
        assert_eq!(eslint_severity("no-restricted-imports", None, &rules), "critical");
        assert_eq!(eslint_severity("max-len", Some(&json!(2)), &rules), "nit");
        assert_eq!(eslint_severity("eqeqeq", None, &rules), "major");
        assert_eq!(eslint_severity("eqeqeq", Some(&json!(1)), &rules), "minor");
        // Дефолт 2 — только для отсутствующего поля.
        assert_eq!(eslint_severity("eqeqeq", Some(&Value::Null), &rules), "minor");
    }

    #[test]
    fn eslint_output_becomes_findings_on_diff_keys() {
        let map = PathMap::from([("app/server/a.ts".to_string(), "server/a.ts".to_string())]);
        let messages = json!([
            { "ruleId": "no-restricted-imports", "severity": 2, "line": 7, "message": " нельзя " },
            { "ruleId": null, "severity": 1, "message": "parse" },
            { "ruleId": "off", "severity": 0, "line": 1 },
            null,
        ]);
        let files = [json!({ "filePath": "/repo/app/server/a.ts", "messages": messages }), Value::Null];
        let got = eslint_findings(&files, &block_rule_set(None, &DEFAULT_BLOCK_RULES), &map, "/repo", &layout("app"));
        assert_eq!(got.len(), 2);
        assert_eq!((got[0]["file"].as_str(), got[0]["line"].as_i64(), got[0]["body"].as_str()), (Some("server/a.ts"), Some(7), Some("нельзя")));
        assert_eq!((got[0]["severity"].as_str(), got[0]["prescanBlock"].as_bool()), (Some("critical"), Some(true)));
        assert_eq!((got[1]["title"].as_str(), got[1]["line"].as_i64(), got[1]["severity"].as_str()), (Some("eslint: eslint"), Some(0), Some("minor")));
    }

    #[test]
    fn prescan_covers_only_same_bucket_and_not_higher_severity() {
        let f = |file: &str, line: Value, severity: &str| json!({ "file": file, "line": line, "severity": severity });
        let prescan = [f("app/server/a.ts", json!(10), "major"), f("b.ts", json!(1), "nit")];
        let llm = [
            f("server/a.ts", json!(12), "major"),
            f("server/a.ts", json!(12), "critical"),
            f("server/a.ts", json!(13), "major"),
            f("b.ts", json!(2), "critical"),
            f("server/a.ts", Value::Null, "minor"),
        ];
        assert_eq!(uncovered_by_prescan(&llm, &prescan, "app"), [1, 2, 3, 4]);
        assert_eq!(uncovered_by_prescan(&llm, &prescan, ""), [0, 1, 2, 3, 4]);
    }

    #[test]
    fn failure_text_prefers_stderr() {
        assert_eq!(tool_failure("eslint", 0.0, "x", "y"), (None, None));
        let (log, error) = tool_failure("eslint", 2.0, "out", " boom\n");
        assert_eq!((log.as_deref(), error.as_deref()), (Some("prescan eslint exit 2: boom"), Some("boom")));
        let (log, error) = tool_failure("ast-grep", 1.0, " ", "\n");
        assert_eq!((log.as_deref(), error.as_deref()), (Some("prescan ast-grep exit 1"), Some("empty stdout")));
    }

    #[test]
    fn summary_and_log() {
        let r = combine(
            &json!({ "promptSection": "a", "scanned": 0, "skipped": "no-eslint", "error": "e1" }),
            &json!({ "promptSection": "b", "scanned": 3, "lintableTotal": 40, "truncated": true, "error": "e2" }),
        );
        assert_eq!(r["promptSection"], "a\n\nb");
        assert_eq!((r["scanned"].as_i64(), r["lintableTotal"].as_i64(), r["truncated"].as_bool()), (Some(3), Some(40), Some(true)));
        assert_eq!((r["skipped"].as_str(), r["error"].as_str()), (Some("no-eslint"), Some("e1; e2")));
        let empty = combine(&json!({}), &json!({}));
        assert!(["lintableTotal", "skipped", "error"].iter().all(|k| empty.get(k).is_none()));
        let log = format_log(&json!({ "findings": 2, "scanned": 3, "truncated": true, "lintableTotal": 40,
            "byTool": { "eslint": 1, "astgrep": 1 }, "error": "e1" }));
        assert_eq!(log, "2 issue(s) on 3 file(s) (truncated from 40) [eslint:1, ast-grep:1] (warn: e1)");
        assert_eq!(format_log(&json!({ "findings": 0 })), "0 issue(s) on undefined file(s)");
    }

    #[test]
    fn huge_input_is_handled() {
        let l = layout("app");
        let long = format!("server/{}.ts", "a(".repeat(1_000_000));
        assert_eq!(select_lintable_entries(std::slice::from_ref(&long), 30.0, &l).total, 1);
        assert_eq!(tool_path_to_app_path(&format!("/repo/app/{long}"), "/repo", &l).len(), long.len() + 4);
    }
}
