//! Порт `filterFalsePositiveFindings` (lib/findings.mjs): находка снимается, если её текст узнал
//! FP-паттерн или она заявляет об отсутствии файла, который есть в дереве репозитория (семейство 7).

use serde_json::Value;

use crate::absent_path::{find_absent_but_existing_path, RepoPathIndex};
use crate::findings::{js_to_string, js_truthy, BLAST_FINDING_SOURCE};
use crate::fp_patterns::{match_fp_patterns, FpPattern};

/// Почему находка снята.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Reason {
    Pattern(String),
    /// Путь из дерева, об отсутствии которого заявляет находка.
    PathExists(String),
}

/// Снятые находки: индекс во входе и причина.
pub fn filter_false_positives(
    findings: &[Value],
    changed_paths: &[String],
    patterns: &[FpPattern],
    index: Option<&RepoPathIndex>,
) -> Vec<(usize, Reason)> {
    // `${f.title} ${f.body}`: отсутствующее поле — текст «undefined».
    let text = |f: &Value, key: &str| f.get(key).map_or_else(|| "undefined".to_string(), js_to_string);
    findings
        .iter()
        .enumerate()
        .filter_map(|(i, f)| {
            let full = format!("{} {}", text(f, "title"), text(f, "body"));
            if let Some(id) = match_fp_patterns(&full, changed_paths, patterns) {
                return Some((i, Reason::Pattern(id.to_string())));
            }
            // Только находки моделей: prescan резолвит импорты настоящим резолвером проекта, а
            // blast-radius о существовании файлов не судит.
            let from_llm = !f.get("prescan").is_some_and(js_truthy)
                && f.get("source").and_then(Value::as_str) != Some(BLAST_FINDING_SOURCE);
            let existing = if from_llm { find_absent_but_existing_path(f, index) } else { None };
            existing.map(|path| (i, Reason::PathExists(path)))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fp_patterns::parse_fp_patterns_text;
    use serde_json::json;

    #[test]
    fn pattern_first_then_tree_and_only_for_models() {
        let absent = json!({ "file": "src/a.ts", "title": "`./b` не существует", "body": "" });
        let mut prescan = absent.clone();
        prescan["prescan"] = json!(true);
        let mut blast = absent.clone();
        blast["source"] = json!(BLAST_FINDING_SOURCE);
        let findings = [absent, prescan, blast, json!({ "title": "шум" }), json!({ "title": "ошибка", "body": "x" })];
        let index = RepoPathIndex::from_files(["src/a.ts".to_string(), "src/b.ts".to_string()]);
        let patterns = parse_fp_patterns_text(r#"{"id":"noise","regex":"шум undefined"}"#);
        let paths = ["src/a.ts".to_string()];
        assert_eq!(
            filter_false_positives(&findings, &paths, &patterns, Some(&index)),
            [(0, Reason::PathExists("src/b.ts".into())), (3, Reason::Pattern("noise".into()))]
        );
        assert_eq!(filter_false_positives(&findings, &paths, &[], None), []);
    }
}
