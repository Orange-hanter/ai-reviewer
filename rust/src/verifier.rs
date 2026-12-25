//! Порт lib/verifier.mjs (Фаза 3, шаг 3): чистые части Pass B —
//! selectVerifierCandidates (выбор кандидатов critical/major + advisory) и
//! applyVerifierVerdicts (prove/downgrade: вердикты verifier'а к находкам).
//!
//! LLM-runner (createVerifierRunner) намеренно остаётся в JS: он ходит через
//! инжектимый ollama (llm-бинарь Фазы 3, шаг 1) и инжектимый prompt — DI-моки
//! тестов/пайплайна должны остаться внутри процесса Node.
//!
//! Паритет с JS, включая:
//! - SEV_ORDER: critical 0, major 1, minor 2, nit 3, прочее 9; сортировка
//!   стабильная (Rust sort_by stable, как Array.prototype.sort в V8);
//! - dedup advisory-кандидатов — по идентичности объекта; в JSON-контракте
//!   это индексы в массиве findings (обёртка сопоставляет по ссылке, а при
//!   объекте вне массива деградирует на чистый JS);
//! - вердикт, назвавший место другого кандидата (`at`, BLV-015), уходит к нему — только в Rust;
//! - вердикты: keyed map по candidateIndex (последний побеждает), только
//!   целочисленные индексы; отсутствующий/ложный decision → missing
//!   (fail-open: находка остаётся; strictUnverified → minor + unverified);
//! - downgrade: severity minor/nit как есть, иначе minor;
//! - мутации НЕ применяются к входным находкам: операция возвращает
//!   kept-индексы, мутации по индексу и строки лога — JS-обёртка накладывает
//!   на исходные объекты, сохраняя семантику разделяемых ссылок пайплайна.

use serde_json::{json, Map, Value};

use crate::findings::{is_downgraded, js_to_string, js_truthy, BLAST_FINDING_SOURCE};

/// lib/verifier.mjs SEV_ORDER (прочее/отсутствующее → 9).
fn sev_order(sev: Option<&Value>) -> i32 {
    match sev.and_then(Value::as_str) {
        Some("critical") => 0,
        Some("major") => 1,
        Some("minor") => 2,
        Some("nit") => 3,
        _ => 9,
    }
}

/// Порт selectVerifierCandidates. Возвращает ИНДЕКСЫ findings: blockers
/// (severity из blockOn, не prescan, стабильная сортировка по SEV_ORDER,
/// не более max) + advisory (не из blockers, не prescan, не более advisoryMax).
/// advisoryCandidates — индексы candidates-объектов в findings (обёртка
/// сопоставляет по ссылке).
pub fn select_verifier_candidates(
    findings: &[Value],
    block_on: &[Value],
    max: usize,
    advisory_candidates: &[usize],
    advisory_max: usize,
) -> Vec<usize> {
    let tiers: Vec<Value> = block_on.to_vec();
    let in_tiers = |f: &Value| {
        let sev = f.get("severity").unwrap_or(&Value::Null);
        tiers.iter().any(|t| t == sev)
    };
    // RFC 23: находку, пониженную refutation'ом, гейт не блокирует при любом вердикте —
    // кандидатом уровня блока она не становится, вызов модели был бы оплачен впустую.
    // Rust-owned: JS-копия отбирает по одной severity.
    let mut blockers: Vec<usize> = (0..findings.len())
        .filter(|i| {
            in_tiers(&findings[*i])
                && !is_downgraded(&findings[*i])
                && !js_truthy(findings[*i].get("prescan").unwrap_or(&Value::Null))
        })
        .collect();
    // RFC 21: внутри одного уровня severity blast-находки после LLM-находок — при капе
    // предположение графа не вытесняет то, что уже согласовало жюри. Сортировка
    // устойчивая: порядок внутри группы прежний. Rust-owned: JS-копия сортирует по severity.
    let is_blast = |i: &usize| {
        findings[*i].get("source").and_then(Value::as_str) == Some(BLAST_FINDING_SOURCE)
    };
    // RFC 26: поднятые — после тех, кого major назвала сама модель: подъём не вытесняет их при капе.
    let is_raised = |i: &usize| js_truthy(findings[*i].get("severityRaisedFrom").unwrap_or(&Value::Null));
    blockers.sort_by_key(|i| (sev_order(findings[*i].get("severity")), is_blast(i), is_raised(i)));
    blockers.truncate(max);

    if advisory_max == 0 || advisory_candidates.is_empty() {
        return blockers;
    }
    let seen: Vec<usize> = blockers.clone();
    let mut extra: Vec<usize> = advisory_candidates
        .iter()
        .copied()
        .filter(|i| !seen.contains(i) && !js_truthy(findings[*i].get("prescan").unwrap_or(&Value::Null)))
        .collect();
    extra.truncate(advisory_max);
    blockers.extend(extra);
    blockers
}

/// Мутация одной находки (накладывается обёрткой на исходный объект).
#[derive(Debug, Clone, PartialEq)]
pub struct VerdictMutation {
    /// Индекс в allFindings.
    pub index: usize,
    /// Поля для установки (severity/verifierStatus/verifierReason).
    pub set: Map<String, Value>,
}

/// Результат applyVerifierVerdicts (структура как у JS-возврата + kept-индексы).
#[derive(Debug, Clone)]
pub struct AppliedVerdicts {
    /// Индексы allFindings, оставшиеся после отсева rejected.
    pub kept: Vec<usize>,
    pub mutations: Vec<VerdictMutation>,
    pub stats: Map<String, Value>,
    /// Строки лога в порядке генерации (обёртка печатает их через log()).
    pub logs: Vec<String>,
}

/// `x || ''` — falsy → пустая строка.
fn or_empty(v: Option<&Value>) -> String {
    match v {
        Some(x) if js_truthy(x) => js_to_string(x),
        _ => String::new(),
    }
}

/// JS template literal `${obj.field}`: отсутствующий ключ → "undefined",
/// null → "null", дальше — String(v).
fn tmpl(v: Option<&Value>) -> String {
    match v {
        None => "undefined".to_string(),
        Some(x) => js_to_string(x),
    }
}

/// `at` вердикта: путь и строка. `файл:12`, `файл:12-14`, `[major] файл:12`, обратные кавычки.
fn parse_at(at: &str) -> (String, Option<i64>) {
    let mut s = at.trim().trim_matches('`').trim();
    if s.starts_with('[') {
        s = s.rsplit("] ").next().unwrap_or(s).trim();
    }
    if let Some((path, tail)) = s.rsplit_once(':') {
        if let Ok(line) = tail.split('-').next().unwrap_or("").trim().parse::<i64>() {
            return (path.to_string(), Some(line));
        }
    }
    (s.to_string(), None)
}

/// Кому на самом деле вынесен вердикт (BLV-015).
#[derive(Debug, PartialEq)]
enum Anchor {
    /// Номер верен, либо места нет, либо оно ничего не говорит.
    Keep,
    /// Место другого кандидата, и он один.
    Move(usize),
    /// Место других кандидатов, и их несколько: чей вердикт — неизвестно.
    Lost,
}

/// Модель сбивается со счёта: причина под номером N описывает кандидата N+1. Номер сверяется с
/// местом, которое назвал сам вердикт. Место, не похожее ни на одного кандидата, — огрех формата,
/// а не сдвиг: вердикт остаётся при своём номере.
fn resolve_anchor(idx: usize, at: Option<&str>, all: &[Value], candidates: &[usize]) -> Anchor {
    let Some(at) = at.filter(|s| !s.trim().is_empty()) else { return Anchor::Keep };
    let (path, line) = parse_at(at);
    let hit = |i: usize| {
        let f = &all[candidates[i]];
        f.get("file").and_then(Value::as_str) == Some(path.as_str())
            && match (line, f.get("line").and_then(Value::as_i64).filter(|l| *l > 0)) {
                (Some(a), Some(b)) => a == b,
                _ => true,
            }
    };
    if hit(idx) {
        return Anchor::Keep;
    }
    let others: Vec<usize> = (0..candidates.len()).filter(|i| hit(*i)).collect();
    match others.as_slice() {
        [] => Anchor::Keep,
        [one] => Anchor::Move(*one),
        _ => Anchor::Lost,
    }
}

/// Порт applyVerifierVerdicts. candidates — ИНДЕКСЫ в allFindings (обёртка
/// сопоставляет объекты по ссылке; объект вне массива → деградация на JS).
pub fn apply_verifier_verdicts(
    all_findings: &[Value],
    candidate_indices: &[usize],
    verdicts: &[Value],
    strict_unverified: bool,
) -> AppliedVerdicts {
    // verdictMap: candidateIndex → verdict; последний побеждает, только
    // целочисленные индексы (Number.isInteger в JS).
    let mut verdict_map: std::collections::HashMap<usize, &Value> = std::collections::HashMap::new();
    let mut moved: std::collections::HashMap<usize, &Value> = std::collections::HashMap::new();
    let (mut realigned, mut misplaced) = (0, 0);
    for v in verdicts {
        let Some(idx) = v.get("candidateIndex").and_then(Value::as_i64) else { continue };
        if idx < 0 || idx as usize >= candidate_indices.len() {
            continue;
        }
        let at = v.get("at").and_then(Value::as_str);
        match resolve_anchor(idx as usize, at, all_findings, candidate_indices) {
            Anchor::Keep => {
                verdict_map.insert(idx as usize, v);
            }
            // Среди перенесённых к одному кандидату тоже побеждает последний (BLV-016).
            Anchor::Move(to) => {
                if moved.insert(to, v).is_some() {
                    misplaced += 1;
                }
            }
            Anchor::Lost => misplaced += 1,
        }
    }
    // Вердикт под верным номером важнее перенесённого.
    for (to, v) in moved {
        if let std::collections::hash_map::Entry::Vacant(slot) = verdict_map.entry(to) {
            slot.insert(v);
            realigned += 1;
        } else {
            misplaced += 1;
        }
    }

    let mut removed: Vec<usize> = Vec::new();
    let mut mutations: Vec<VerdictMutation> = Vec::new();
    let mut logs: Vec<String> = Vec::new();
    let mut stats = Map::new();
    for k in ["verified", "rejected", "downgraded", "missing", "unverified"] {
        stats.insert(k.to_string(), json!(0));
    }
    // Только при сдвиге: без него статистика та же, что у JS-копии.
    if realigned + misplaced > 0 {
        stats.insert("realigned".into(), json!(realigned));
        stats.insert("misplaced".into(), json!(misplaced));
        logs.push(format!(
            "verifier: номера вердиктов не сошлись с местами кандидатов — перенесено {realigned}, отброшено {misplaced}"
        ));
    }
    let bump = |stats: &mut Map<String, Value>, key: &str| {
        let n = stats.get(key).and_then(Value::as_i64).unwrap_or(0) + 1;
        stats.insert(key.to_string(), json!(n));
    };

    for (i, &fi) in candidate_indices.iter().enumerate() {
        let f = &all_findings[fi];
        let v = verdict_map.get(&i).copied();
        let decision_raw = v.and_then(|x| x.get("decision"));
        // JS: `const decision = v?.decision; if (!decision) → missing`. Truthy не-строка
        // (true, 1) — это НЕ missing: она не равна 'rejected'/'downgrade' и уходит
        // в ветку verified.
        if !decision_raw.map(js_truthy).unwrap_or(false) {
            bump(&mut stats, "missing");
            if strict_unverified {
                let mut set = Map::new();
                set.insert("severity".into(), json!("minor"));
                set.insert("verifierStatus".into(), json!("unverified"));
                set.insert(
                    "verifierReason".into(),
                    json!("verifier не подтвердил — понижено до minor (REVIEW_VERIFIER_STRICT)"),
                );
                mutations.push(VerdictMutation { index: fi, set });
                bump(&mut stats, "unverified");
                logs.push(format!(
                    "verifier unverified → minor: [{}:{}] «{}»",
                    tmpl(f.get("file")),
                    tmpl(f.get("line")),
                    tmpl(f.get("title")),
                ));
            }
            continue;
        }
        let reason = v.map(|x| or_empty(x.get("reason"))).unwrap_or_default();
        if decision_raw.and_then(Value::as_str) == Some("rejected") {
            removed.push(fi);
            let mut set = Map::new();
            set.insert("verifierStatus".into(), json!("rejected"));
            set.insert("verifierReason".into(), json!(reason));
            mutations.push(VerdictMutation { index: fi, set });
            bump(&mut stats, "rejected");
            let why = if reason.is_empty() { "без причины".to_string() } else { reason };
            logs.push(format!(
                "verifier rejected: [{}] {}:{} «{}» — {}",
                tmpl(f.get("severity")),
                tmpl(f.get("file")),
                tmpl(f.get("line")),
                tmpl(f.get("title")),
                why,
            ));
        } else if decision_raw.and_then(Value::as_str) == Some("downgrade") {
            let sev = v
                .and_then(|x| x.get("severity"))
                .and_then(Value::as_str)
                .filter(|s| *s == "minor" || *s == "nit")
                .unwrap_or("minor");
            let mut set = Map::new();
            set.insert("severity".into(), json!(sev));
            set.insert("verifierStatus".into(), json!("downgraded"));
            set.insert("verifierReason".into(), json!(reason));
            mutations.push(VerdictMutation { index: fi, set });
            bump(&mut stats, "downgraded");
            logs.push(format!(
                "verifier downgraded: «{}» → {}",
                tmpl(f.get("title")),
                sev,
            ));
        } else {
            let mut set = Map::new();
            set.insert("verifierStatus".into(), json!("verified"));
            set.insert("verifierReason".into(), json!(reason));
            mutations.push(VerdictMutation { index: fi, set });
            bump(&mut stats, "verified");
        }
    }

    let kept: Vec<usize> = (0..all_findings.len()).filter(|i| !removed.contains(i)).collect();
    AppliedVerdicts { kept, mutations, stats, logs }
}

// ---------------------------------------------------------------------------
// Тесты — ключевые случаи из test/pr-review.pipeline.test.mjs
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    fn findings() -> Vec<Value> {
        vec![
            json!({"file": "a.ts", "line": 1, "severity": "major", "title": "m1"}),
            json!({"file": "b.ts", "line": 2, "severity": "critical", "title": "c1", "prescan": true}),
            json!({"file": "c.ts", "line": 3, "severity": "critical", "title": "c2"}),
            json!({"file": "d.ts", "line": 4, "severity": "minor", "title": "n1"}),
        ]
    }

    #[test]
    fn select_tiers_sorts_critical_first_skips_prescan() {
        let f = findings();
        let idx = select_verifier_candidates(&f, &[json!("critical"), json!("major")], 12, &[], 0);
        assert_eq!(idx, vec![2, 0], "critical первым, prescan отсечён");
        // кап
        let idx = select_verifier_candidates(&f, &[json!("critical"), json!("major")], 1, &[], 0);
        assert_eq!(idx, vec![2]);
    }

    #[test]
    fn select_skips_refutation_downgraded() {
        // RFC 23: гейт пониженную не блокирует — кандидатом уровня блока она не становится
        let f = vec![
            json!({"severity": "minor", "title": "понижена жюри", "refutationStatus": "downgraded"}),
            json!({"severity": "minor", "title": "strict без claims", "refutationStatus": "downgraded_no_claims"}),
            json!({"severity": "minor", "title": "своя", "refutationStatus": "verified"}),
        ];
        let tiers = [json!("critical"), json!("major"), json!("minor")];
        assert_eq!(select_verifier_candidates(&f, &tiers, 12, &[], 0), vec![2]);
    }

    #[test]
    fn select_blast_after_llm_of_same_severity() {
        let f = vec![
            json!({"file": "b.ts", "line": 1, "severity": "major", "title": "blast", "source": "blast-radius"}),
            json!({"file": "a.ts", "line": 2, "severity": "major", "title": "llm-major"}),
            json!({"file": "a.ts", "line": 3, "severity": "critical", "title": "llm-critical"}),
        ];
        let tiers = [json!("critical"), json!("major")];
        assert_eq!(select_verifier_candidates(&f, &tiers, 12, &[], 0), vec![2, 1, 0]);
        assert_eq!(select_verifier_candidates(&f, &tiers, 2, &[], 0), vec![2, 1], "blast вытеснен капом первым");
    }

    #[test]
    fn select_advisory_appends_without_dupes() {
        let f = findings();
        // advisory: minor (3) и critical (2, уже blocker) и prescan (1)
        let idx = select_verifier_candidates(
            &f,
            &[json!("critical"), json!("major")],
            12,
            &[3, 2, 1],
            5,
        );
        assert_eq!(idx, vec![2, 0, 3], "advisory без повторов blockers и без prescan");
        // advisoryMax = 0 → только blockers
        let idx = select_verifier_candidates(&f, &[json!("critical"), json!("major")], 12, &[3], 0);
        assert_eq!(idx, vec![2, 0]);
    }

    #[test]
    fn apply_verified_rejected_downgraded_missing() {
        let all = vec![
            json!({"file": "a.ts", "line": 1, "severity": "critical", "title": "keep"}),
            json!({"file": "b.ts", "line": 2, "severity": "major", "title": "drop"}),
            json!({"file": "c.ts", "line": 3, "severity": "critical", "title": "down"}),
            json!({"file": "d.ts", "line": 4, "severity": "major", "title": "miss"}),
        ];
        let verdicts = vec![
            json!({"candidateIndex": 0, "decision": "verified", "reason": "ок"}),
            json!({"candidateIndex": 1, "decision": "rejected", "reason": "ложняк"}),
            json!({"candidateIndex": 2, "decision": "downgrade", "reason": "мелочь", "severity": "nit"}),
            // кандидат 3 без вердикта → missing, fail-open
        ];
        let out = apply_verifier_verdicts(&all, &[0, 1, 2, 3], &verdicts, false);
        assert_eq!(out.kept, vec![0, 2, 3], "rejected вычеркнут");
        assert_eq!(out.stats["verified"], 1);
        assert_eq!(out.stats["rejected"], 1);
        assert_eq!(out.stats["downgraded"], 1);
        assert_eq!(out.stats["missing"], 1);
        assert_eq!(out.stats["unverified"], 0);
        // мутации по индексам
        let m = &out.mutations[0];
        assert_eq!(m.index, 0);
        assert_eq!(m.set["verifierStatus"], "verified");
        let m = &out.mutations[2];
        assert_eq!(m.index, 2);
        assert_eq!(m.set["severity"], "nit");
        assert_eq!(m.set["verifierStatus"], "downgraded");
        assert_eq!(
            out.logs,
            vec![
                "verifier rejected: [major] b.ts:2 «drop» — ложняк",
                "verifier downgraded: «down» → nit",
            ]
        );
    }

    fn at_candidates() -> Vec<Value> {
        // Orakul #1186: пять вызовов вне PR, места — из прогона.
        [
            ("featureCatalog.ts", 25), ("moduleMatrix.ts", 230), ("discount.ts", 164),
            ("policyRoutes.ts", 37), ("moduleCatalog.test.ts", 76),
        ]
        .iter()
        .map(|(f, l)| json!({"file": f, "line": l, "severity": "major", "title": "Код вне PR"}))
        .collect()
    }

    #[test]
    fn shifted_verdicts_go_to_the_candidates_they_name() {
        let all = at_candidates();
        // Модель пропустила кандидата 1 и дальше считала на единицу меньше.
        let verdicts = vec![
            json!({"candidateIndex": 0, "at": "featureCatalog.ts:25", "decision": "rejected", "reason": "r0"}),
            json!({"candidateIndex": 1, "at": "discount.ts:164", "decision": "rejected", "reason": "r2"}),
            json!({"candidateIndex": 2, "at": "policyRoutes.ts:37", "decision": "verified", "reason": "r3"}),
            json!({"candidateIndex": 3, "at": "`moduleCatalog.test.ts:76`", "decision": "rejected", "reason": "r4"}),
        ];
        let out = apply_verifier_verdicts(&all, &[0, 1, 2, 3, 4], &verdicts, true);
        assert_eq!(out.kept, vec![1, 3]);
        let reason = |i: usize| out.mutations.iter().find(|m| m.index == i).unwrap().set["verifierReason"].clone();
        assert_eq!((reason(0), reason(2), reason(3), reason(4)), (json!("r0"), json!("r2"), json!("r3"), json!("r4")));
        assert_eq!(out.stats["missing"], 1);
        assert_eq!(out.stats["realigned"], 3);
        assert_eq!(out.stats["misplaced"], 0);
        assert!(out.logs[0].contains("перенесено 3, отброшено 0"));
    }

    #[test]
    fn verdict_in_its_own_place_beats_a_moved_one() {
        let all = at_candidates();
        let verdicts = vec![
            json!({"candidateIndex": 0, "at": "discount.ts:164", "decision": "rejected", "reason": "чужой"}),
            json!({"candidateIndex": 2, "at": "discount.ts:164", "decision": "verified", "reason": "свой"}),
        ];
        let out = apply_verifier_verdicts(&all, &[0, 1, 2], &verdicts, false);
        assert_eq!(out.kept.len(), 5);
        assert_eq!(out.stats["misplaced"], 1);
        assert_eq!(out.mutations.len(), 1);
        assert_eq!(out.mutations[0].set["verifierReason"], "свой");
    }

    #[test]
    fn last_of_the_verdicts_moved_to_one_candidate_wins() {
        // BLV-016: то же правило, что у вердиктов под своим номером.
        let all = at_candidates();
        let verdicts = vec![
            json!({"candidateIndex": 0, "at": "discount.ts:164", "decision": "rejected", "reason": "первый"}),
            json!({"candidateIndex": 1, "at": "discount.ts:164", "decision": "verified", "reason": "последний"}),
        ];
        let out = apply_verifier_verdicts(&all, &[0, 1, 2], &verdicts, false);
        assert_eq!(out.kept.len(), 5);
        assert_eq!(out.mutations.len(), 1);
        assert_eq!(out.mutations[0].index, 2);
        assert_eq!(out.mutations[0].set["verifierReason"], "последний");
        assert_eq!((&out.stats["realigned"], &out.stats["misplaced"]), (&json!(1), &json!(1)));
    }

    #[test]
    fn ambiguous_place_drops_the_verdict() {
        let mut all = at_candidates();
        all.push(json!({"file": "policyRoutes.ts", "line": 37, "severity": "major", "title": "другой символ"}));
        let v = [json!({"candidateIndex": 0, "at": "policyRoutes.ts:37", "decision": "rejected"})];
        let out = apply_verifier_verdicts(&all, &[0, 3, 5], &v, false);
        assert_eq!(out.kept.len(), 6, "чей вердикт — неизвестно, никого не снимаем");
        assert_eq!(out.stats["misplaced"], 1);
        // Номер одного из двух — место подходит, вердикт его.
        let v = [json!({"candidateIndex": 2, "at": "policyRoutes.ts:37", "decision": "rejected"})];
        assert_eq!(apply_verifier_verdicts(&all, &[0, 3, 5], &v, false).kept, vec![0, 1, 2, 3, 4]);
    }

    #[test]
    fn unusable_place_keeps_the_number() {
        let all = at_candidates();
        for at in ["", "candidate 1", "featureMap.ts:232", "moduleMatrix.ts", "moduleMatrix.ts:230-233", "[major] moduleMatrix.ts:230", "moduleMatrix.ts:9"] {
            let v = [json!({"candidateIndex": 1, "at": at, "decision": "rejected"})];
            let out = apply_verifier_verdicts(&all, &[0, 1, 2], &v, false);
            assert_eq!(out.kept, vec![0, 2, 3, 4], "{at}");
            assert!(!out.stats.contains_key("realigned"), "{at}");
        }
    }

    #[test]
    fn apply_strict_missing_demotes_to_minor() {
        let all = vec![
            json!({"file": "a.ts", "line": 1, "severity": "critical", "title": "x"}),
            json!({"file": "b.ts", "line": 2, "severity": "major", "title": "y"}),
        ];
        let verdicts = vec![json!({"candidateIndex": 1, "decision": "verified"})];
        let out = apply_verifier_verdicts(&all, &[0, 1], &verdicts, true);
        assert_eq!(out.kept, vec![0, 1]);
        assert_eq!(out.stats["missing"], 1);
        assert_eq!(out.stats["unverified"], 1);
        let m = &out.mutations[0];
        assert_eq!(m.index, 0);
        assert_eq!(m.set["severity"], "minor");
        assert_eq!(m.set["verifierStatus"], "unverified");
        assert_eq!(
            out.logs[0],
            "verifier unverified → minor: [a.ts:1] «x»"
        );
        // без strict — missing не трогает находку
        let out = apply_verifier_verdicts(&all, &[0, 1], &verdicts, false);
        assert_eq!(out.mutations.len(), 1, "только verified-кандидат");
        assert_eq!(out.stats["unverified"], 0);
    }

    #[test]
    fn apply_downgrade_severity_defaults_to_minor() {
        let all = vec![json!({"file": "a.ts", "line": 1, "severity": "critical", "title": "x"})];
        // severity не minor/nit → minor
        let out = apply_verifier_verdicts(&all, &[0], &[json!({"candidateIndex": 0, "decision": "downgrade", "severity": "major"})], false);
        assert_eq!(out.mutations[0].set["severity"], "minor");
        // severity отсутствует → minor
        let out = apply_verifier_verdicts(&all, &[0], &[json!({"candidateIndex": 0, "decision": "downgrade"})], false);
        assert_eq!(out.mutations[0].set["severity"], "minor");
    }

    #[test]
    fn apply_last_verdict_wins_and_ignores_non_integer() {
        let all = vec![json!({"file": "a.ts", "line": 1, "severity": "critical", "title": "x"})];
        let verdicts = vec![
            json!({"candidateIndex": 0, "decision": "rejected"}),
            json!({"candidateIndex": 0, "decision": "verified", "reason": "последний"}),
            json!({"candidateIndex": 0.5, "decision": "rejected"}),
        ];
        let out = apply_verifier_verdicts(&all, &[0], &verdicts, false);
        assert_eq!(out.kept, vec![0]);
        assert_eq!(out.mutations[0].set["verifierStatus"], "verified");
        assert_eq!(out.mutations[0].set["verifierReason"], "последний");
    }

    #[test]
    fn raised_findings_come_after_model_majors_at_the_cap() {
        let findings = [
            json!({"severity": "major", "severityRaisedFrom": "minor"}),
            json!({"severity": "major"}),
            json!({"severity": "critical"}),
        ];
        let tiers = [json!("critical"), json!("major")];
        assert_eq!(select_verifier_candidates(&findings, &tiers, 2, &[], 0), [2, 1]);
        assert_eq!(select_verifier_candidates(&findings, &tiers, 3, &[], 0), [2, 1, 0]);
    }
}
