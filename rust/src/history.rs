//! Возраст находки между прогонами (RFC 13): в скольких прогонах подряд она стоит на той же точке
//! кода и на каком коммите появилась. Записи прошлого прогона — из футера sticky.

use serde_json::Value;

use crate::report::{finding_keys, same_point_keys, FindingKeys};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FindingAge {
    pub seen: u64,
    /// Короткий sha первой встречи; пусто — неизвестен.
    pub first_seen_sha: String,
}

fn short(sha: &str) -> String {
    sha.chars().take(7).collect()
}

/// Возраст каждой находки. Точка кода — та же, по которой считается стабильность набора
/// (`finding_point_delta`): отпечаток, а если его нет хотя бы у одной из сторон — файл, строка и
/// заголовок. Файл обязан совпасть и при равных отпечатках: отпечаток — хэш одной строки, и
/// `return null;` в соседнем файле отдал бы новой находке чужой возраст. Футер без полей `seen`/`firstSeenSha` (старый формат) — находка видена один раз, на
/// коммите того прогона.
pub fn finding_ages(findings: &[Value], prior: &[Value], sha: &str, prior_sha: &str) -> Vec<FindingAge> {
    let prior: Vec<(Option<&Value>, FindingKeys, FindingAge)> = prior
        .iter()
        .map(|p| {
            let first = p.get("firstSeenSha").and_then(Value::as_str).filter(|s| !s.is_empty());
            let age = FindingAge {
                seen: p.get("seen").and_then(Value::as_u64).unwrap_or(1).max(1),
                first_seen_sha: short(first.unwrap_or(prior_sha)),
            };
            (p.get("file"), finding_keys(p), age)
        })
        .collect();
    findings
        .iter()
        .map(|f| {
            let keys = finding_keys(f);
            // На одной точке бывает несколько записей (разные заголовки) — возраст точки задаёт старшая.
            prior
                .iter()
                .filter(|(file, k, _)| *file == f.get("file") && same_point_keys(&keys, k))
                .map(|(_, _, age)| age)
                .reduce(|a, b| if b.seen > a.seen { b } else { a })
                .map(|a| FindingAge { seen: a.seen.saturating_add(1), first_seen_sha: a.first_seen_sha.clone() })
                .unwrap_or_else(|| FindingAge { seen: 1, first_seen_sha: short(sha) })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn ages(findings: Value, prior: Value) -> Vec<(u64, String)> {
        finding_ages(findings.as_array().unwrap(), prior.as_array().unwrap(), "bbbbbbbbbb", "aaaaaaaaaa")
            .into_iter()
            .map(|a| (a.seen, a.first_seen_sha))
            .collect()
    }

    #[test]
    fn повтор_на_том_же_отпечатке_растёт_и_держит_первый_sha() {
        assert_eq!(
            ages(
                json!([
                    {"file": "a.ts", "line": 9, "title": "иначе", "fp": "x"},
                    {"file": "a.ts", "line": 3, "title": "т", "fp": "z"},
                ]),
                json!([{"file": "a.ts", "line": 3, "title": "т", "fp": "x", "seen": 4, "firstSeenSha": "1111111"}]),
            ),
            [(5, "1111111".into()), (1, "bbbbbbb".into())],
        );
    }

    #[test]
    fn старый_футер_и_битые_поля_считаются_одной_встречей() {
        let f = json!([{"file": "a.ts", "line": 3, "title": "Т", "fp": "x"}]);
        for prior in [
            json!([{"file": "a.ts", "line": 3, "title": "т"}]),
            json!([{"file": "a.ts", "line": 3, "title": "т", "fp": "x", "seen": -2, "firstSeenSha": ""}]),
            json!([{"file": "a.ts", "line": 3, "title": "т", "fp": "x", "seen": "9", "firstSeenSha": 7}]),
        ] {
            assert_eq!(ages(f.clone(), prior), [(2, "aaaaaaa".into())]);
        }
    }

    #[test]
    fn одинаковая_строка_в_другом_файле_возраста_не_даёт() {
        assert_eq!(
            ages(
                json!([{"file": "b.ts", "line": 3, "title": "т", "fp": "x"}]),
                json!([{"file": "a.ts", "line": 3, "title": "т", "fp": "x", "seen": 4}]),
            ),
            [(1, "bbbbbbb".into())],
        );
    }

    #[test]
    fn возраст_точки_задаёт_старшая_запись() {
        assert_eq!(
            ages(
                json!([
                    {"file": "a.ts", "line": 3, "title": "a", "fp": "x"},
                    {"file": "a.ts", "line": 3, "title": "b", "fp": "x"},
                ]),
                json!([
                    {"file": "a.ts", "line": 3, "title": "a", "fp": "x"},
                    {"file": "a.ts", "line": 3, "title": "b", "fp": "x", "seen": 3, "firstSeenSha": "1111111"},
                ]),
            ),
            [(4, "1111111".into()), (4, "1111111".into())],
        );
    }
}
