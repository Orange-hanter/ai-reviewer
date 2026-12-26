//! Порт чистой части `lib/astgrep.mjs`: вывод ast-grep → находки, область действия правил и
//! исключения из профиля. Запуск, выбор бинаря и копия конфига из base остались в JS.

use std::collections::{HashMap, HashSet};

use anyhow::Result;
use serde_json::Value;

use crate::findings::{js_to_number, js_to_string, js_truthy};
use crate::js_regex::JsRegex;
use crate::prescan::{
    normalize_app_path, profile_regex, string_or, tool_diff_key, tool_finding, Layout, PathMap,
};

pub const DEFAULT_BLOCK_RULES: [&str; 1] = ["raw-x-forwarded-for"];

/// Правило ast-grep → severity; блок-правила — critical.
pub fn astgrep_severity(rule_id: &str, level: &str, block_rules: &HashSet<String>) -> &'static str {
    if block_rules.contains(rule_id) {
        return "critical";
    }
    match level {
        "error" => "critical",
        "info" => "minor",
        "hint" => "nit",
        _ => "major",
    }
}

/// `astgrep.scopes` и `astgrep.allow` профиля.
///
/// Правило «client не импортирует server» имеет смысл только там, где такие каталоги есть, а
/// исключение вроде «сырой X-Forwarded-For допустим в прокси-модуле» знает только сам проект.
/// Пустой профиль — правило действует ровно там, где его нашёл ast-grep.
#[derive(Debug, Default)]
pub struct RuleScopes {
    scopes: HashMap<String, JsRegex>,
    allow: HashMap<String, HashSet<String>>,
}

impl RuleScopes {
    /// `{scopes: [[правило, [source, flags]]], allow: [[правило, [путь]]]}`.
    pub fn from_value(v: Option<&Value>) -> Result<Self> {
        let pairs = |key: &str| {
            let list = v.and_then(|v| v.get(key)).and_then(Value::as_array);
            list.into_iter().flatten().filter_map(|p| Some((js_to_string(p.get(0)?), p.get(1)?)))
        };
        let mut out = RuleScopes::default();
        for (rule, source) in pairs("scopes") {
            if let Some(re) = profile_regex(Some(source), &format!("astgrep.scopes.{rule}"))? {
                out.scopes.insert(rule, re);
            }
        }
        for (rule, paths) in pairs("allow") {
            out.allow.insert(rule, paths.as_array().into_iter().flatten().map(js_to_string).collect());
        }
        Ok(out)
    }

    /// Действует ли правило на файл находки.
    pub fn applies(&self, rule_id: &str, file: &str, layout: &Layout) -> bool {
        let path = normalize_app_path(file, layout);
        self.scopes.get(rule_id).is_none_or(|re| re.is_match(&path))
            && !self.allow.get(rule_id).is_some_and(|paths| paths.contains(&path))
    }
}

/// Откуда считаются пути: корень репозитория и cwd ast-grep (пустой — неизвестен).
pub struct Dirs<'a> {
    pub root: &'a str,
    pub cwd: &'a str,
}

/// Строки `ast-grep --json=stream` → находки. Строка без правила или файла пропускается.
///
/// Путь в строке — относительно cwd ast-grep, то есть `app_dir`. Без привязки к нему префикс
/// вернулся бы только каталогам из `layerDirs`, и находка в `app/a.ts` ушла бы в `a.ts`.
pub fn astgrep_findings(
    rows: &[Value],
    block_rules: &HashSet<String>,
    path_map: &PathMap,
    dirs: &Dirs,
    layout: &Layout,
    scopes: &RuleScopes,
) -> Vec<Value> {
    let mut findings = Vec::new();
    for row in rows {
        let field = |key: &str| row.get(key).filter(|v| js_truthy(v)).map(js_to_string);
        let (Some(rule), Some(file)) = (field("ruleId"), field("file")) else { continue };
        let relative = !dirs.cwd.is_empty() && !file.starts_with('/');
        let file = if relative { format!("{}/{file}", dirs.cwd) } else { file };
        let key = tool_diff_key(&file, dirs.root, path_map, layout);
        if !scopes.applies(&rule, &key, layout) {
            continue;
        }
        // Строки ast-grep — с нуля.
        let line = match row.pointer("/range/start/line") {
            None | Some(Value::Null) => 0.0,
            Some(v) => js_to_number(v).unwrap_or(f64::NAN),
        };
        let level = string_or(row.get("severity"), "warning").to_lowercase();
        findings.push(tool_finding(
            ["ast-grep", "astgrep-prescan"],
            &rule,
            &key,
            line + 1.0,
            astgrep_severity(&rule, &level, block_rules),
            &string_or(row.get("message"), ""),
            block_rules.contains(&rule),
        ));
    }
    findings
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::prescan::block_rule_set;
    use serde_json::json;

    fn layout() -> Layout {
        Layout::from_value(Some(&json!({ "appDir": "app", "appPrefix": ["^(?:client|server)/", ""] }))).unwrap()
    }

    fn xff(file: &str) -> Value {
        json!({ "ruleId": "raw-x-forwarded-for", "file": file, "severity": "warning", "message": " xff ",
            "range": { "start": { "line": 9 } } })
    }

    fn run(rows: &[Value], block: Option<Value>, scopes: Value) -> Vec<Value> {
        let map = PathMap::from([("app/server/auth.ts".to_string(), "server/auth.ts".to_string())]);
        let rules = block_rule_set(block.as_ref(), &DEFAULT_BLOCK_RULES);
        astgrep_findings(rows, &rules, &map, &Dirs { root: "/repo", cwd: "/repo/app" }, &layout(), &RuleScopes::from_value(Some(&scopes)).unwrap())
    }

    fn gate(f: &Value) -> (Option<&str>, Option<bool>) {
        (f["severity"].as_str(), f["prescanBlock"].as_bool())
    }

    #[test]
    fn block_rule_is_critical_unless_list_is_empty() {
        let got = run(&[xff("server/auth.ts")], None, json!({}));
        assert_eq!((got[0]["file"].as_str(), got[0]["line"].as_i64()), (Some("server/auth.ts"), Some(10)));
        assert_eq!((gate(&got[0]), got[0]["body"].as_str()), ((Some("critical"), Some(true)), Some("xff")));
        let got = run(&[xff("server/auth.ts")], Some(json!([])), json!({}));
        assert_eq!(gate(&got[0]), (Some("major"), Some(false)));
    }

    #[test]
    fn severity_mapping() {
        let none = HashSet::new();
        for (from, to) in [("error", "critical"), ("warning", "major"), ("info", "minor"), ("hint", "nit"), ("?", "major")] {
            assert_eq!(astgrep_severity("r", from, &none), to);
        }
    }

    #[test]
    fn rows_without_rule_or_file_are_skipped() {
        let rows = [Value::Null, json!(1), json!({ "ruleId": "r" }), json!({ "file": "a.ts" }), json!({ "ruleId": "r", "file": "a.ts" })];
        let got = run(&rows, None, json!({}));
        assert_eq!(got.len(), 1);
        assert_eq!(got[0]["file"], "app/a.ts", "каталога нет в layerDirs, префикс — от cwd ast-grep");
        assert_eq!((got[0]["line"].as_i64(), got[0]["severity"].as_str()), (Some(1), Some("major")));
    }

    #[test]
    fn profile_limits_rules() {
        let scopes = json!({ "scopes": [["raw-x-forwarded-for", ["^app/server/", "i"]]], "allow": [["raw-x-forwarded-for", ["app/server/ok.ts"]]] });
        let got = run(&[xff("server/a.ts"), xff("client/a.ts"), xff("server/ok.ts")], None, scopes);
        assert_eq!(got.len(), 1);
        assert_eq!(got[0]["file"], "app/server/a.ts");
        assert!(RuleScopes::from_value(Some(&json!({ "scopes": [["r", ["(", "i"]]] }))).is_err());
    }
}
