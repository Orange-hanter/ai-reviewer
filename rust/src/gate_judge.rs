//! Судья гейта (RFC 13): досье для модели и применение её вердикта в коридоре. Сети здесь нет.
//!
//! Модель видит только поля находок, без кода: так дешевле и меньше места для инъекции из диффа.
//! Её ответ — предложение, решают рельсы:
//!   1. твёрдый блокер (правило prescan или подтверждение verifier'а) снять нельзя ни на каком круге;
//!   2. поднять до блока можно только доказуемую находку или файл, где накопились
//!      подтверждённые minor;
//!   3. ответ, который не разобрать, оставляет детерминированный исход.
//!
//! Промпт судьи живёт здесь, рядом с рельсами, которые он описывает, и больше нигде: JS-копии
//! промптов заморожены (RFC 20), а без этого бинаря судья не работает вовсе.
//!
//! Находки, блокеры и кластеры адресуются индексами в исходном наборе — это же `id` в досье.

use std::collections::{BTreeSet, HashMap};

use serde_json::{json, Map, Value};

use crate::actionability::SIGNALS;
use crate::findings::{js_collapse_whitespace, js_truthy};
use crate::prompt::{fence_escape, prompt_extra, UNTRUSTED_INPUT};
use crate::report::escape_md_inline;

const TITLE_MAX: usize = 200;
const BODY_MAX: usize = 240;
const REASON_MAX: usize = 300;
/// Короче — не строка кода, а знак или слово: замена испортила бы обычный текст.
const QUOTE_MIN: usize = 8;

/// Сигналы независимого подтверждения для кворума (решение В3). Порог скора не годится: `logicFile`
/// есть почти у любой находки в коде.
const CONFIRMING: &[&str] = &["prescan", "verified", "consensus", "jury", "repeated"];

/// Решение гейта, которое разбирает судья.
pub struct Gate<'a> {
    pub findings: &'a [Value],
    /// По одному на блокирующий кластер — выход `resolve_blockers`.
    pub blockers: &'a [usize],
    pub clusters: &'a [Vec<usize>],
    pub block_on: &'a [String],
}

#[derive(Debug, Clone, Copy)]
pub struct Limits {
    pub promote_min: i64,
    pub minor_quorum: usize,
}

struct Blocking {
    blocker: usize,
    members: Vec<usize>,
    hard: bool,
}

impl Gate<'_> {
    /// Твёрдость — свойство кластера: представителем бывает и неподтверждённая находка рядом с
    /// подтверждённой, и снятие по ней унесло бы обе.
    fn blocking(&self) -> Vec<Blocking> {
        self.blockers
            .iter()
            .map(|&blocker| {
                let members = self
                    .clusters
                    .iter()
                    .find(|c| c.contains(&blocker))
                    .cloned()
                    .unwrap_or_else(|| vec![blocker]);
                let hard = members.iter().any(|&i| self.is_hard(&self.findings[i]));
                Blocking { blocker, members, hard }
            })
            .collect()
    }

    fn is_hard(&self, f: &Value) -> bool {
        self.block_on.iter().any(|s| s == text(f, "severity"))
            && ((flag(f, "prescan") && flag(f, "prescanBlock")) || text(f, "verifierStatus") == "verified")
    }
}

fn text<'a>(f: &'a Value, key: &str) -> &'a str {
    f.get(key).and_then(Value::as_str).unwrap_or("")
}

fn flag(f: &Value, key: &str) -> bool {
    f.get(key).is_some_and(js_truthy)
}

fn score(f: &Value) -> Option<i64> {
    f.get("actionabilityScore").and_then(Value::as_i64)
}

/// Ключи сигналов скора: в находке они лежат текстами для человека.
fn signals(f: &Value) -> Vec<&str> {
    let whys = f.get("actionabilityReasons").and_then(Value::as_array).map(Vec::as_slice).unwrap_or_default();
    whys.iter()
        .filter_map(Value::as_str)
        .filter_map(|why| SIGNALS.iter().find(|(_, _, w)| *w == why).map(|(key, _, _)| *key))
        .collect()
}

fn cut(s: &str, max: usize) -> String {
    match s.char_indices().nth(max) {
        Some((at, _)) => format!("{}…", s[..at].trim_end()),
        None => s.to_string(),
    }
}

/// Первая строка текста без кода: блоки ``` пропускаются, процитированная строка файла заменяется.
fn prose(s: &str, quote: &str, max: usize) -> String {
    let mut fenced = false;
    let line = s.lines().map(str::trim).find(|l| {
        if l.starts_with("```") || l.starts_with("~~~") {
            fenced = !fenced;
            return false;
        }
        !fenced && !l.is_empty()
    });
    let line = line.unwrap_or("");
    let quote = quote.trim();
    if quote.chars().count() >= QUOTE_MIN {
        cut(&line.replace(quote, "[код]"), max)
    } else {
        cut(line, max)
    }
}

/// Файлы, где подтверждённых minor/nit не меньше `k`.
pub fn minor_quorum_files(findings: &[Value], k: usize) -> BTreeSet<&str> {
    let mut count: HashMap<&str, usize> = HashMap::new();
    for f in findings {
        let file = text(f, "file");
        if !file.is_empty()
            && matches!(text(f, "severity"), "minor" | "nit")
            && signals(f).iter().any(|s| CONFIRMING.contains(s))
        {
            *count.entry(file).or_default() += 1;
        }
    }
    count.into_iter().filter(|(_, n)| *n >= k.max(1)).map(|(file, _)| file).collect()
}

/// Рельс 2. Severity не участвует: её ярлык у одной темы меняется от прогона к прогону.
pub fn promotion_eligible(f: &Value, promote_min: i64, quorum: &BTreeSet<&str>) -> bool {
    flag(f, "prescan") || score(f).is_some_and(|s| s >= promote_min) || quorum.contains(text(f, "file"))
}

/// Досье: находки со всеми уровнями severity, история кругов, детерминированный исход и пороги.
/// Сверх `max_findings` уходят находки с меньшим скором; кластеры блокеров остаются всегда —
/// иначе судья решал бы про вердикт, не видя, на чём он стоит.
pub fn build_dossier(gate: &Gate, limits: Limits, max_findings: usize, run_index: &Value, runs: &[Value]) -> Value {
    let blocking = gate.blocking();
    let cluster_of: HashMap<usize, &Blocking> =
        blocking.iter().flat_map(|b| b.members.iter().map(move |&i| (i, b))).collect();

    let mut order: Vec<usize> = (0..gate.findings.len()).collect();
    order.sort_by_key(|i| {
        (!cluster_of.contains_key(i), std::cmp::Reverse(score(&gate.findings[*i]).unwrap_or(i64::MIN)))
    });
    order.truncate(max_findings.max(cluster_of.len()));
    let quorum = minor_quorum_files(gate.findings, limits.minor_quorum);

    let findings: Vec<Value> = order
        .iter()
        .map(|&id| {
            let f = &gate.findings[id];
            let quote = text(f, "quote");
            let mut out = Map::new();
            out.insert("id".into(), json!(id));
            for key in ["file", "line", "severity"] {
                out.insert(key.into(), f.get(key).cloned().unwrap_or(Value::Null));
            }
            out.insert("title".into(), json!(prose(text(f, "title"), quote, TITLE_MAX)));
            out.insert("body".into(), json!(prose(text(f, "body"), quote, BODY_MAX)));
            // Ложь и отсутствие не пишутся: на шестидесяти находках это половина объёма.
            for key in [
                "confidence", "source", "prescan", "prescanBlock", "verifierStatus", "refutationStatus",
                "actionabilityScore", "seenCount", "carriedOver", "fp",
            ] {
                if let Some(v) = f.get(key).filter(|v| v.is_number() || js_truthy(v)) {
                    out.insert(key.into(), v.clone());
                }
            }
            out.insert("signals".into(), json!(signals(f)));
            let cluster = cluster_of.get(&id);
            out.insert("isBlocker".into(), json!(cluster.is_some()));
            if let Some(b) = cluster {
                out.insert("blockerId".into(), json!(b.blocker));
                out.insert("isHard".into(), json!(b.hard));
            } else if promotion_eligible(f, limits.promote_min, &quorum) {
                out.insert("canPromote".into(), json!(true));
            }
            Value::Object(out)
        })
        .collect();

    let runs: Vec<Value> = runs
        .iter()
        .filter_map(Value::as_object)
        .map(|r| {
            let keep = ["sha", "counts", "blocked", "added", "gone"];
            Value::Object(r.iter().filter(|(k, _)| keep.contains(&k.as_str())).map(|(k, v)| (k.clone(), v.clone())).collect())
        })
        .collect();

    json!({
        "runIndex": run_index,
        "runs": runs,
        "verdict": { "wouldBlock": !blocking.is_empty(), "blockers": gate.blockers },
        "blockOn": gate.block_on,
        "thresholds": { "promoteMin": limits.promote_min, "minorQuorum": limits.minor_quorum },
        "truncated": gate.findings.len() - findings.len(),
        "findings": findings,
    })
}

const JUDGE_ROLE: &str = r#"You are the gate judge: the last step of an automated code review. The review is finished and a fixed
rule has already decided whether this pull request may be merged. You see every finding at once and
the history of earlier runs, which that rule does not weigh. Decide whether its outcome stands.
You do not see the code. Weigh the recorded evidence; do not guess what the code does."#;

const JUDGE_INPUT: &str = r#"<input_fields>
The user message holds one JSON object:
- runIndex — number of this run on the PR; runs — earlier full runs (counts by severity, blocked, how
  many findings were added and gone);
- verdict — the outcome of the fixed rule: wouldBlock and the ids of the blockers;
- blockOn — severities that can block; thresholds — the limits used in <limits>;
- truncated — how many findings were left out of the list; blockers are never left out;
- findings — id, file, line, title, a one-line body, and the fields below. An absent field means no or
  unknown.
  - severity — a label chosen by a model. The same defect may be labelled major in one run and minor
    in the next, so do not rely on the label alone.
  - actionabilityScore — how provable the finding is, not how important; signals lists what the score
    is made of.
  - prescan — reported by a linter rule, not by a model; prescanBlock — that rule is set to block.
  - verifierStatus — verified: an independent model confirmed the defect in the code; downgraded: real
    but not merge-blocking; unverified, overflow, unavailable: nobody checked it, which is evidence
    neither for nor against it.
  - refutationStatus — the jury's check of the first-pass claims, weaker than the verifier.
  - seenCount — how many runs in a row the finding has stood on the same code. The author has seen it
    and left it: that can mean a false alarm as well as a neglected defect.
  - isBlocker — belongs to a group of findings that blocks now; blockerId names the group; isHard —
    the group has independent confirmation.
  - canPromote — evidence is strong enough for you to make this finding block.
</input_fields>"#;

const JUDGE_DECISION: &str = r#"<decision>
Keep the outcome of the fixed rule unless the findings give a concrete reason to change it.
- release — stop a blocker from blocking. Use it when its own title and body describe a preference, a
  guess or a problem that would not harm users, data or security if merged. A missing verifier check
  alone is not a reason.
- promote — make a finding block although its label does not. Use it when the described consequence is
  one that must not reach users: lost or corrupted data, an access or money error, a crash on ordinary
  input; or when several confirmed small findings in one file together show that the change is not
  ready.
Style, naming, documentation and missing tests never justify promote.
</decision>"#;

const JUDGE_LIMITS: &str = r#"<limits>
Code checks your answer and discards whatever breaks these limits:
- a group with isHard cannot be released, however many runs it has stood;
- promote is accepted only for a finding with canPromote: it has prescan, or actionabilityScore of at
  least <<PROMOTE_MIN>>, or sits in a file with at least <<MINOR_QUORUM>> minor or nit findings that
  carry one of the signals <<CONFIRMING>>;
- you can only name ids from the list. New findings are not accepted;
- releasing one id of a blocking group releases the whole group.
</limits>"#;

const JUDGE_OUTPUT: &str = r#"<output_format>
Respond with a single JSON object inside a ```json fence:
{
  "decision": "block" | "pass",
  "reason": "1–2 sentences: what decided it",
  "release": [{ "id": 3, "why": "one sentence" }],
  "promote": [{ "id": 7, "why": "one sentence" }]
}
decision is the final outcome after your changes: block when at least one blocker stays or a finding is
promoted, pass when none does. To pass a PR that has blockers, name every one of them in release. With
decision pass, promote must be empty. Use empty lists when you change nothing. Write reason and why in
plain, concise English: they are shown to the author of the PR.
</output_format>"#;

/// Сообщения для модели судьи. `extra` — вставка профиля `prompts.judgeExtra`.
pub fn judge_messages(dossier: &Value, extra: &str) -> Vec<Value> {
    let limit = |key: &str| dossier.pointer(&format!("/thresholds/{key}")).unwrap_or(&Value::Null).to_string();
    let limits = JUDGE_LIMITS
        .replace("<<PROMOTE_MIN>>", &limit("promoteMin"))
        .replace("<<MINOR_QUORUM>>", &limit("minorQuorum"))
        .replace("<<CONFIRMING>>", &CONFIRMING.join(", "));
    let extra = prompt_extra(extra);
    let system = [JUDGE_ROLE, JUDGE_INPUT, JUDGE_DECISION, &limits, extra.trim_end(), UNTRUSTED_INPUT, JUDGE_OUTPUT]
        .into_iter()
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join("\n\n");
    // Текст находок пишет модель, цитируя код PR: ``` внутри закрыл бы блок раньше времени.
    let user = format!("## Review result\n```json\n{}\n```", fence_escape(&dossier.to_string()));
    vec![json!({ "role": "system", "content": system }), json!({ "role": "user", "content": user })]
}

struct Entry<'a> {
    id: usize,
    why: &'a str,
}

/// `release`/`promote` из ответа модели: чужие id, дубли и мусор отбрасываются.
fn entries<'a>(verdict: &'a Value, key: &str, len: usize) -> Vec<Entry<'a>> {
    let mut seen = BTreeSet::new();
    let list = verdict.get(key).and_then(Value::as_array).map(Vec::as_slice).unwrap_or_default();
    list.iter()
        .filter_map(|e| {
            let id = usize::try_from(e.get("id")?.as_u64()?).ok().filter(|id| *id < len)?;
            seen.insert(id).then(|| Entry { id, why: text(e, "why") })
        })
        .collect()
}

/// Список не назван вовсе. `[{"id": 999}]` — назван, но мимо: это не разрешение отпустить всё.
fn unnamed(verdict: &Value, key: &str) -> bool {
    match verdict.get(key) {
        None | Some(Value::Null) => true,
        Some(v) => v.as_array().is_some_and(Vec::is_empty),
    }
}

/// Применяет ответ модели. `shadow` — посчитать исход судьи (`judgeWouldBlock`), но гейт и пометки
/// на находках не трогать.
pub fn apply_verdict(gate: &Gate, limits: Limits, verdict: &Value, shadow: bool) -> Value {
    let blocking = gate.blocking();
    let deterministic = !blocking.is_empty();
    let decision = text(verdict, "decision");
    if !matches!(decision, "block" | "pass") {
        return json!({
            "wouldBlock": deterministic, "judgeWouldBlock": deterministic, "blockers": gate.blockers,
            "decision": null, "reason": "", "released": [], "promoted": [], "railViolations": [],
            "blanketPass": false, "marks": [],
        });
    }
    let pass = decision == "pass";
    let line = |s: &str| cut(js_collapse_whitespace(s).trim(), REASON_MAX);
    let reason = line(text(verdict, "reason"));
    let why_or_reason = |why: &str| if why.trim().is_empty() { reason.clone() } else { line(why) };

    let mut violations: Vec<Value> = Vec::new();
    let mut refuse = |id: Option<usize>, action: &str, rail: &str| {
        violations.push(json!({ "id": id, "action": action, "rail": rail }));
    };

    let quorum = minor_quorum_files(gate.findings, limits.minor_quorum);
    let named_promote = entries(verdict, "promote", gate.findings.len());
    let mut promoted: Vec<(usize, String)> = Vec::new();
    for e in &named_promote {
        if blocking.iter().any(|b| b.members.contains(&e.id)) {
            continue; // блокирует и так; спор с release решается ниже
        }
        if pass {
            refuse(Some(e.id), "promote", "contradicts_decision");
        } else if !promotion_eligible(&gate.findings[e.id], limits.promote_min, &quorum) {
            refuse(Some(e.id), "promote", "not_provable");
        } else {
            promoted.push((e.id, why_or_reason(e.why)));
        }
    }

    // Причина снятия по каждому блокирующему кластеру; None — кластер остаётся.
    let mut released: Vec<Option<String>> = vec![None; blocking.len()];
    for e in entries(verdict, "release", gate.findings.len()) {
        let Some(at) = blocking.iter().position(|b| b.members.contains(&e.id)) else { continue };
        if blocking[at].hard {
            refuse(Some(e.id), "release", "hard_blocker");
        } else if named_promote.iter().any(|p| blocking[at].members.contains(&p.id)) {
            refuse(Some(e.id), "release", "contradicts_promote");
        } else {
            released[at] = Some(why_or_reason(e.why));
        }
    }
    let blanket_pass = pass
        && unnamed(verdict, "release")
        && unnamed(verdict, "promote")
        && blocking.iter().any(|b| !b.hard);
    if blanket_pass {
        for (slot, _) in released.iter_mut().zip(&blocking).filter(|(_, b)| !b.hard) {
            *slot = Some(reason.clone());
        }
    }
    if !pass && promoted.is_empty() && released.iter().all(Option::is_some) {
        // «Блокировать», но блокеров не остаётся: снятие отменяется, а без блокеров блокировать нечем.
        refuse(None, "block", "no_grounds");
        released.fill(None);
    }

    let mut blockers: Vec<usize> =
        blocking.iter().zip(&released).filter(|(_, r)| r.is_none()).map(|(b, _)| b.blocker).collect();
    blockers.extend(promoted.iter().map(|(id, _)| *id));
    let judge_would_block = !blockers.is_empty();

    let mut marks: Vec<Value> = Vec::new();
    let mut released_out: Vec<Value> = Vec::new();
    for (b, why) in blocking.iter().zip(&released) {
        let Some(why) = why else { continue };
        released_out.push(json!({ "id": b.blocker, "why": why }));
        marks.extend(b.members.iter().map(|i| json!({ "index": i, "set": { "judgeReleased": true, "judgeReason": why } })));
    }
    let promoted_out: Vec<Value> = promoted.iter().map(|(id, why)| json!({ "id": id, "why": why })).collect();
    marks.extend(promoted.iter().map(|(id, why)| json!({ "index": id, "set": { "judgePromoted": true, "judgeReason": why } })));

    json!({
        "wouldBlock": if shadow { deterministic } else { judge_would_block },
        "judgeWouldBlock": judge_would_block,
        "blockers": if shadow { gate.blockers.to_vec() } else { blockers },
        "decision": decision,
        "reason": reason,
        "released": released_out,
        "promoted": promoted_out,
        "railViolations": violations,
        "blanketPass": blanket_pass,
        "marks": if shadow { Vec::new() } else { marks },
    })
}

/// Пометка судьи у находки — для строки PR и свода; None — судья её не менял.
pub fn judge_note(f: &Value) -> Option<String> {
    let note = if flag(f, "judgePromoted") {
        "Блокирует merge: поднято судьёй гейта"
    } else if flag(f, "judgeReleased") {
        "Не блокирует merge: снято судьёй гейта"
    } else {
        return None;
    };
    Some(format!("⚖️ {note}{}", because(text(f, "judgeReason"))))
}

/// Причину пишет модель: разметка гасится, перенос строки не выводит текст из цитаты sticky,
/// точка в конце одна.
fn because(reason: &str) -> String {
    match one_line(reason).trim_end_matches('.') {
        "" => ".".to_string(),
        reason => format!(" — {reason}."),
    }
}

fn one_line(s: &str) -> String {
    escape_md_inline(js_collapse_whitespace(s).trim())
}

fn rail_text(rail: &str) -> &str {
    match rail {
        "hard_blocker" => "снять подтверждённый блокер",
        "not_provable" => "поднять недоказанную находку",
        "contradicts_decision" => "поднять находку и при этом пропустить merge",
        "contradicts_promote" => "снять и поднять одно и то же",
        "no_grounds" => "блокировать без единого блокера",
        other => other,
    }
}

/// Строка судьи для sticky. `judge` — событие `judge` прогона (pipeline.mjs, runJudgeStage).
pub fn judge_section(judge: &Value) -> String {
    let count = |key: &str| judge.get(key).and_then(Value::as_array).map_or(0, Vec::len);
    let decision = match (text(judge, "decision"), flag(judge, "judgeWouldBlock")) {
        ("pass", true) => "пропустить, но блокеры остались",
        ("pass", false) => "пропустить",
        (_, false) => "блокировать, но блокеров нет",
        _ => "блокировать",
    };
    // В тени — условно: рядом sticky показывает блокеры, которые судья «снял бы», но не снял.
    let shadow = text(judge, "mode") == "shadow";
    let (released, promoted, note) = if shadow {
        ("Снял бы блокеров", "поднял бы находок", " Тень: решение не применено.")
    } else {
        ("Снято блокеров", "поднято находок", "")
    };
    let mut md = format!(
        "\n> ⚖️ Судья гейта ({}): {decision}{} {released} {}, {promoted} {}.{note}\n",
        one_line(text(judge, "model")),
        because(text(judge, "reason")),
        count("released"),
        count("promoted"),
    );
    if flag(judge, "blanketPass") {
        let run = judge.get("runIndex").and_then(Value::as_u64).map(|n| format!(" на прогоне {n}")).unwrap_or_default();
        let how = if shadow { "Снял бы блокеры" } else { "Блокеры сняты" };
        md.push_str(&format!("> {how}{run} все разом, без причины по каждому.\n"));
    }
    let mut rails: Vec<(&str, usize)> = Vec::new();
    for v in judge.get("railViolations").and_then(Value::as_array).map(Vec::as_slice).unwrap_or_default() {
        let rail = text(v, "rail");
        match rails.iter_mut().find(|(r, _)| *r == rail) {
            Some((_, n)) => *n += 1,
            None => rails.push((rail, 1)),
        }
    }
    if !rails.is_empty() {
        let list = rails.iter().map(|(r, n)| format!("{} ×{n}", rail_text(r))).collect::<Vec<_>>().join(", ");
        md.push_str(&format!("> Гейт отказал судье: {list}.\n"));
    }
    md
}

#[cfg(test)]
mod tests {
    use super::*;

    fn gate<'a>(findings: &'a [Value], blockers: &'a [usize], clusters: &'a [Vec<usize>], on: &'a [String]) -> Gate<'a> {
        Gate { findings, blockers, clusters, block_on: on }
    }

    fn on() -> Vec<String> {
        vec!["critical".into(), "major".into()]
    }

    #[test]
    fn твёрдость_берётся_у_любого_члена_кластера_уровня_блока() {
        let hard = |member: Value| {
            let findings = [json!({"severity": "major"}), member];
            gate(&findings, &[0], &[vec![0, 1]], &on()).blocking()[0].hard
        };
        assert!(hard(json!({"severity": "major", "verifierStatus": "verified"})));
        assert!(hard(json!({"severity": "critical", "prescan": true, "prescanBlock": true})));
        assert!(!hard(json!({"severity": "critical", "prescan": true, "prescanBlock": false})));
        assert!(!hard(json!({"severity": "critical", "prescanBlock": true})), "правило без prescan ничего не значит");
        assert!(!hard(json!({"severity": "minor", "verifierStatus": "verified"})), "подтверждён не тот дефект, что блокирует");
        assert!(!hard(json!({"severity": "major", "verifierStatus": "unverified"})));
    }

    #[test]
    fn кворум_считает_только_подтверждённые_minor_и_nit() {
        let why = |key: &str| SIGNALS.iter().find(|(k, _, _)| *k == key).unwrap().2;
        let f = |file: &str, severity: &str, signal: &str| {
            json!({"file": file, "severity": severity, "actionabilityReasons": [why(signal)]})
        };
        let findings = [
            f("a.ts", "minor", "jury"), f("a.ts", "nit", "repeated"),
            f("b.ts", "minor", "logicFile"), f("b.ts", "minor", "confidence"),
            f("c.ts", "major", "verified"), f("c.ts", "minor", "consensus"),
            f("", "minor", "jury"), f("", "minor", "jury"),
        ];
        assert_eq!(minor_quorum_files(&findings, 2).into_iter().collect::<Vec<_>>(), ["a.ts"]);
        assert_eq!(minor_quorum_files(&findings, 3).len(), 0);
    }

    #[test]
    fn допуск_к_подъёму_не_зависит_от_severity() {
        let quorum = BTreeSet::from(["q.ts"]);
        for severity in ["critical", "nit"] {
            let ok = |extra: Value| {
                let mut f = json!({"file": "a.ts", "severity": severity});
                f.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
                promotion_eligible(&f, 4, &quorum)
            };
            assert!(ok(json!({"prescan": true})));
            assert!(ok(json!({"actionabilityScore": 4})));
            assert!(ok(json!({"file": "q.ts"})));
            assert!(!ok(json!({"actionabilityScore": 3})));
            assert!(!ok(json!({})));
        }
    }

    #[test]
    fn проза_без_блоков_кода_и_цитаты() {
        assert_eq!(prose("```ts\nconst a = 1;\n```\n\nТекст\nдальше", "", 50), "Текст");
        assert_eq!(prose("Строка `return total;` врёт", "  return total;", 50), "Строка `[код]` врёт");
        assert_eq!(prose("Скобка } лишняя", "}", 50), "Скобка } лишняя");
        assert_eq!(prose("абвгд", "", 3), "абв…");
        assert_eq!(prose("```\nкод", "", 50), "");
    }

    #[test]
    fn строка_судьи_отказы_по_рельсам_и_тень() {
        let judge = |extra: Value| {
            let mut j = json!({"mode": "1", "model": "m", "decision": "pass", "reason": "Шум.", "judgeWouldBlock": false,
                "released": [{"id": 0, "why": "w"}], "promoted": [], "railViolations": [], "blanketPass": false, "runIndex": 5});
            j.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
            judge_section(&j)
        };
        assert_eq!(judge(json!({})), "\n> ⚖️ Судья гейта (m): пропустить — Шум. Снято блокеров 1, поднято находок 0.\n");
        let shadow = judge(json!({"mode": "shadow", "blanketPass": true}));
        assert!(shadow.contains("Снял бы блокеров 1, поднял бы находок 0. Тень: решение не применено."), "{shadow}");
        assert!(shadow.contains("> Снял бы блокеры на прогоне 5 все разом"), "{shadow}");
        assert!(judge(json!({"judgeWouldBlock": true})).contains("пропустить, но блокеры остались"));
        assert!(judge(json!({"decision": "block"})).contains("блокировать, но блокеров нет"));
        assert!(judge(json!({"decision": "block", "judgeWouldBlock": true})).contains(": блокировать —"));
        assert!(judge(json!({"blanketPass": true})).contains("> Блокеры сняты на прогоне 5 все разом"));
        let rails = json!([{"rail": "hard_blocker"}, {"rail": "not_provable"}, {"rail": "hard_blocker"}]);
        assert!(judge(json!({"railViolations": rails}))
            .contains("> Гейт отказал судье: снять подтверждённый блокер ×2, поднять недоказанную находку ×1."));
        assert!(judge(json!({"reason": "--> </details> *x*"})).contains("--\\> \\</details\\> \\*x\\*."));
    }

    #[test]
    fn пометка_судьи_у_находки() {
        assert_eq!(judge_note(&json!({"judgeReason": "x"})), None);
        assert_eq!(judge_note(&json!({"judgePromoted": true})).unwrap(), "⚖️ Блокирует merge: поднято судьёй гейта.");
        assert_eq!(
            judge_note(&json!({"judgeReleased": true, "judgeReason": "a <b>."})).unwrap(),
            "⚖️ Не блокирует merge: снято судьёй гейта — a \\<b\\>."
        );
    }

    #[test]
    fn перенос_строки_в_причине_не_выводит_текст_из_цитаты() {
        let evil = "ок\r\n\n## Подделка\n- пункт";
        let md = judge_section(&json!({"mode": "1", "model": "m\n# x", "decision": "pass", "reason": evil}));
        assert!(md.trim().lines().all(|l| l.starts_with("> ")), "{md}");
        assert!(md.contains("ок ## Подделка - пункт."), "{md}");
        let note = judge_note(&json!({"judgePromoted": true, "judgeReason": evil})).unwrap();
        assert_eq!(note.lines().count(), 1, "{note}");
    }
}
