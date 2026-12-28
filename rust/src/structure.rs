//! Сборка фактов structure-контура (lib/structure.mjs): свежесть графа, границы сущностей и рёбер,
//! какие тест-файлы читать. Чтение файлов, git и порядок стадий — в JS.

use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;

use regex::Regex;
use serde_json::{json, Value};

use crate::findings::js_truthy;
use crate::structure_evidence::{utf16_cmp, value_key};

/// Больше тест-файлов не сканируется.
const MAX_TEST_SOURCES: usize = 1000;

static BUILT_FROM: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i-u:Built from commit:)[[\s--\x{85}]\x{FEFF}]*`?((?i-u:[0-9a-f]{7,64}))`?").expect("регекс — константа")
});
static TEST_PATH: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)(?:^|/)(?-u:test|tests|__tests__|e2e)(?:/|$)|\.(?-u:test|spec)\.[^.]+$").expect("регекс — константа")
});

fn field<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    v.get(key).filter(|x| js_truthy(x))
}

/// Свежесть графа: строка `Built from commit:` отчёта против коммита прогона.
pub fn graph_status(report: &str, head_sha: &str) -> &'static str {
    match BUILT_FROM.captures(report).and_then(|c| c.get(1)).map(|m| m.as_str()) {
        None => "unknown",
        Some(built) if head_sha.starts_with(built) || built.starts_with(head_sha) => "fresh",
        Some(_) => "stale",
    }
}

fn by_id(entities: &[Value]) -> HashMap<String, &Value> {
    entities.iter().filter_map(|e| Some((value_key(e.get("observedId")?), e))).collect()
}

/// Сущность без границы относится к репозиторию; ребро помечается, если его концы лежат в разных
/// границах или сообществах графа.
pub fn apply_boundaries(boundaries: &[Value], mut entities: Vec<Value>, mut dependencies: Vec<Value>) -> Value {
    let repository = boundaries.iter().find(|b| b.get("kind").and_then(Value::as_str) == Some("repository"));
    let fallback = repository.and_then(|b| field(b, "id")).cloned().unwrap_or(json!("boundary:repository"));
    for entity in entities.iter_mut().filter(|e| e.is_object()) {
        if field(entity, "boundaryId").is_none() {
            entity["boundaryId"] = fallback.clone();
        }
    }
    let index = by_id(&entities);
    for edge in dependencies.iter_mut().filter(|e| e.is_object()) {
        let end = |key: &str| edge.get(key).and_then(|id| index.get(&value_key(id)));
        let ends = end("from").zip(end("to"));
        let differs = |key: &str| {
            let value = |e: &Value| e.get(key).filter(|v| !v.is_null()).map(value_key);
            ends.and_then(|(from, to)| value(from).zip(value(to))).is_some_and(|(from, to)| from != to)
        };
        let boundary = json!(differs("boundaryId"));
        let community = field(edge, "crossCommunity").cloned().unwrap_or_else(|| json!(differs("community")));
        edge["crossBoundary"] = boundary;
        edge["crossCommunity"] = community;
    }
    json!({ "entities": entities, "dependencies": dependencies })
}

/// Что нужно для чтения тестов: `{paths, contracts}` — файлы по порядку и контракты с именами сущностей.
pub fn test_sources(test_cases: &[Value], entities: &[Value], contracts: &[Value]) -> Value {
    let path = |v: &Value| v.get("path").and_then(Value::as_str).map(String::from);
    let from_entities = entities.iter().filter_map(path).filter(|p| TEST_PATH.is_match(p));
    let paths: HashSet<String> = test_cases.iter().filter_map(path).chain(from_entities).collect();
    let mut paths: Vec<String> = paths.into_iter().collect();
    paths.sort_by(|a, b| utf16_cmp(a, b));
    paths.truncate(MAX_TEST_SOURCES);

    let index = by_id(entities);
    let labelled = |contract: &Value| {
        let entity = contract.get("entityRef").and_then(|id| index.get(&value_key(id)));
        let mut contract = contract.clone();
        if contract.is_object() {
            contract["label"] = entity.and_then(|e| field(e, "label")).cloned().unwrap_or(json!(""));
        }
        contract
    };
    json!({ "paths": paths, "contracts": contracts.iter().map(labelled).collect::<Vec<_>>() })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn graph_is_fresh_when_one_sha_is_a_prefix_of_the_other() {
        assert_eq!(graph_status("built from commit: `abcdef1`", "abcdef1234"), "fresh");
        assert_eq!(graph_status("Built from commit: abcdef1234", "abcdef1"), "fresh");
        assert_eq!(graph_status("Built from commit: `abcdef1`", "1234567"), "stale");
        assert_eq!(graph_status("Built from commit: `abc`", "abc"), "unknown");
    }

    #[test]
    fn edge_with_unknown_end_does_not_cross() {
        let entities = vec![json!({ "observedId": "a", "community": 0 }), json!({ "observedId": "b", "community": 1, "boundaryId": "x" })];
        let edges = vec![json!({ "from": "a", "to": "b" }), json!({ "from": "a", "to": "нет" })];
        let facts = apply_boundaries(&[], entities, edges);
        assert_eq!(facts["entities"][0]["boundaryId"], "boundary:repository");
        let crosses = |i: usize| (facts["dependencies"][i]["crossBoundary"].clone(), facts["dependencies"][i]["crossCommunity"].clone());
        assert_eq!(crosses(0), (json!(true), json!(true)));
        assert_eq!(crosses(1), (json!(false), json!(false)));
    }
}
