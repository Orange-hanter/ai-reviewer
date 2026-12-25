//! Порт `lib/cost.mjs`: учёт токенов и оценка стоимости
//! LLM-вызовов за прогон.
//!
//! Переиспользуется, а не дублируется:
//!
//! * [`format_cost_sticky_line`] — реэкспорт из `crate::report`, куда строка
//!   sticky была портирована раньше (её единственный потребитель — `buildSummary`).
//!
//! Отличия от JS, осознанные:
//!
//! * Аккумулятор прогона живёт в JS (`createCostTracker`): он копит записи, а сумму
//!   [`cost_snapshot`] считает одним вызовом.
//! * JS-строка `totals.prompt_tokens += usage.prompt_tokens || 0` при нечисловом
//!   truthy-поле usage склеила бы аккумулятор в строку; здесь такое поле
//!   коэрсится `Number()`. Достижимо только в обход `normalizeUsage`
//!   (`crate::llm`), который на этом пути гарантирует числа.
//!
//! Паритет держим по: порядку ключей снимка (`prompt_tokens, completion_tokens,
//! total_tokens, calls, cost_usd, cost_known, byModel`), ключу разреза
//! `${callType || '?'}/${model || '?'}` и порядку его первого появления,
//! цепочке ставок `priceMap[model] || priceMap['*'] || priceMap.default`.

use indexmap::IndexMap;
use serde_json::{json, Map, Value};

use crate::findings::{js_to_number, js_truthy};

/// `formatCostStickyLine` живёт в `crate::report` (первый потребитель — sticky).
pub use crate::report::format_cost_sticky_line;

/// JS Number→JSON: целые печатаются без `.0` (как `JSON.stringify` в V8).
fn num_json(x: f64) -> Value {
    if x == x.trunc() && x.abs() < 9.0e15 {
        json!(x as i64)
    } else {
        json!(x)
    }
}

/// JS-доступ по ключу: у объекта — поле, у массива — числовой индекс
/// (`priceMap['*']` на массиве даёт undefined, `priceMap['0']` — элемент).
fn prop<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    match v {
        Value::Object(o) => o.get(key),
        Value::Array(a) => key.parse::<usize>().ok().and_then(|i| a.get(i)),
        _ => None,
    }
}

/// `parsePriceMap` + `loadPriceMap`: JSON-карта
/// `{"model": {"in": $/1M prompt, "out": $/1M completion}}` из `REVIEW_PRICE_JSON`.
///
/// `null`, если переменной нет, она пустая, JSON битый или это не объект
/// (массив в JS — тоже `typeof 'object'`, поэтому проходит).
pub fn load_price_map(raw: &str) -> Option<Value> {
    if raw.trim().is_empty() {
        return None;
    }
    match serde_json::from_str::<Value>(raw) {
        Ok(v) if v.is_object() || v.is_array() => Some(v),
        _ => None,
    }
}

/// Оценка $ по usage и таблице цен; `None`, если цены неизвестны.
///
/// Ставки ищутся по цепочке `priceMap[model] || priceMap['*'] || priceMap.default`;
/// если ни `in`, ни `out` не конечны — цены считаются неизвестными. Одна конечная
/// ставка достаточна: вторая половина суммы просто нулевая (как в JS).
pub fn estimate_cost(usage: Option<&Value>, model: &str, price_map: Option<&Value>) -> Option<f64> {
    let usage = usage.filter(|u| js_truthy(u))?;
    let price_map = price_map.filter(|p| js_truthy(p))?;
    if model.is_empty() {
        return None;
    }
    let rates = prop(price_map, model)
        .filter(|v| js_truthy(v))
        .or_else(|| prop(price_map, "*").filter(|v| js_truthy(v)))
        .or_else(|| prop(price_map, "default").filter(|v| js_truthy(v)))?;
    // typeof rates === 'object': объекты и массивы (null отсеян truthiness выше).
    if !rates.is_object() && !rates.is_array() {
        return None;
    }
    let rate = |key: &str| prop(rates, key).and_then(js_to_number).filter(|x| x.is_finite());
    let in_rate = rate("in");
    let out_rate = rate("out");
    if in_rate.is_none() && out_rate.is_none() {
        return None;
    }
    let field = |key: &str| match prop(usage, key).and_then(js_to_number) {
        Some(x) if x != 0.0 && !x.is_nan() => x, // Number(x) || 0
        _ => 0.0,
    };
    let prompt = field("prompt_tokens");
    let completion = field("completion_tokens");
    let dollars = in_rate.map_or(0.0, |r| prompt / 1_000_000.0 * r)
        + out_rate.map_or(0.0, |r| completion / 1_000_000.0 * r);
    if dollars.is_finite() {
        Some(dollars)
    } else {
        None
    }
}

/// Разрез usage по паре «тип вызова / модель».
#[derive(Debug, Default, Clone, Copy)]
struct ModelTotals {
    calls: f64,
    prompt_tokens: f64,
    completion_tokens: f64,
    total_tokens: f64,
}

#[derive(Debug, Default)]
struct Totals {
    prompt_tokens: f64,
    completion_tokens: f64,
    total_tokens: f64,
    calls: f64,
    cost_usd: f64,
    cost_known: bool,
    by_model: IndexMap<String, ModelTotals>,
}

/// Сумма usage за прогон (`createCostTracker().snapshot()`): `records` — вызовы в порядке
/// поступления, `{usage, model, callType}`. Порядок ключей — как у JS-объекта.
pub fn cost_snapshot(records: &[Value], price_map: Option<&Value>) -> Value {
    let mut t = Totals::default();
    for record in records {
        // JS: if (!usage) return
        let Some(usage) = record.get("usage").filter(|u| js_truthy(u)) else { continue };
        let text = |key: &str| record.get(key).and_then(Value::as_str).unwrap_or("");
        let (model, call_type) = (text("model"), text("callType"));
        let field = |key: &str| match prop(usage, key).and_then(js_to_number) {
            Some(x) if !x.is_nan() => x, // usage.prompt_tokens || 0
            _ => 0.0,
        };
        t.prompt_tokens += field("prompt_tokens");
        t.completion_tokens += field("completion_tokens");
        t.total_tokens += field("total_tokens");
        t.calls += 1.0;
        if let Some(cost) = estimate_cost(Some(usage), model, price_map) {
            t.cost_usd += cost;
            t.cost_known = true;
        }
        let or_unknown = |s: &str| if s.is_empty() { "?".to_string() } else { s.to_string() };
        let entry = t.by_model.entry(format!("{}/{}", or_unknown(call_type), or_unknown(model))).or_default();
        entry.calls += 1.0;
        entry.prompt_tokens += field("prompt_tokens");
        entry.completion_tokens += field("completion_tokens");
        entry.total_tokens += field("total_tokens");
    }

    let by_model: Map<String, Value> = t
        .by_model
        .iter()
        .map(|(key, m)| {
            let totals = json!({
                "calls": num_json(m.calls),
                "prompt_tokens": num_json(m.prompt_tokens),
                "completion_tokens": num_json(m.completion_tokens),
                "total_tokens": num_json(m.total_tokens),
            });
            (key.clone(), totals)
        })
        .collect();
    json!({
        "prompt_tokens": num_json(t.prompt_tokens),
        "completion_tokens": num_json(t.completion_tokens),
        "total_tokens": num_json(t.total_tokens),
        "calls": num_json(t.calls),
        "cost_usd": num_json(t.cost_usd),
        "cost_known": t.cost_known,
        "byModel": by_model,
    })
}

/// Поля usage для события `llm_call` (AIR-006). `cached_tokens` — только когда провайдер его
/// отдал; иначе `provider_omits: true`: без отметки 0% hit в отчёте не отличить от «нечего
/// считать». Нет usage — полей нет вовсе.
pub fn usage_event_fields(usage: &Value) -> Map<String, Value> {
    const TOKENS: [&str; 3] = ["prompt_tokens", "completion_tokens", "total_tokens"];
    let mut out = Map::new();
    if !TOKENS.iter().any(|k| usage.get(k).is_some_and(Value::is_number)) {
        return out;
    }
    for key in TOKENS {
        if let Some(v) = usage.get(key) {
            out.insert(key.into(), v.clone());
        }
    }
    let cached = usage.get("cached_tokens").filter(|v| !v.is_null()).and_then(js_to_number);
    match cached {
        Some(n) if n.is_finite() && n >= 0.0 => out.insert("cached_tokens".into(), num_json(n)),
        _ => out.insert("provider_omits".into(), json!(true)),
    };
    out
}

/// `Number(v) || 0` над полем JSON: отсутствие, NaN и нечисло — 0.
fn num_or_zero(v: Option<&Value>) -> f64 {
    match v.and_then(js_to_number) {
        Some(x) if !x.is_nan() => x,
        _ => 0.0,
    }
}

/// `efficiencyMetrics(snapshot, outcome)`: токены на единицу результата.
///
/// Знаменатель — не число находок вообще (их легко нагенерировать), а то, что заняло
/// внимание человека: находки (`outcome.total`), строки в PR (`outcome.inline`) и
/// блокеры (`outcome.blockers`). Знаменатель 0 → поле отсутствует, а не Infinity:
/// «ничего не нашли» — отдельный случай, тренд по нему считать нельзя.
/// Токенов нет вовсе → `None` (JS `null`). `cost_usd` — только при `cost_known`.
/// `Math.round` для положительных — `floor(x + 0.5)`.
pub fn efficiency_metrics(snapshot: &Value, outcome: &Value) -> Option<Value> {
    let total = num_or_zero(snapshot.get("total_tokens"));
    if total == 0.0 {
        return None;
    }
    let per = |key: &str| {
        let d = num_or_zero(outcome.get(key));
        (d > 0.0).then(|| num_json((total / d + 0.5).floor()))
    };
    let mut out = Map::new();
    out.insert("tokens_total".into(), num_json(total));
    out.insert("prompt_tokens".into(), num_json(num_or_zero(snapshot.get("prompt_tokens"))));
    out.insert(
        "completion_tokens".into(),
        num_json(num_or_zero(snapshot.get("completion_tokens"))),
    );
    out.insert("llm_calls".into(), num_json(num_or_zero(snapshot.get("calls"))));
    for (key, field) in [
        ("tokens_per_finding", "total"),
        ("tokens_per_inline", "inline"),
        ("tokens_per_blocker", "blockers"),
    ] {
        if let Some(v) = per(field) {
            out.insert(key.into(), v);
        }
    }
    if snapshot.get("cost_known").is_some_and(js_truthy) {
        out.insert("cost_usd".into(), num_json(num_or_zero(snapshot.get("cost_usd"))));
    }
    Some(Value::Object(out))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rec(prompt: i64, completion: i64, model: &str, call_type: &str) -> Value {
        json!({
            "usage": { "prompt_tokens": prompt, "completion_tokens": completion, "total_tokens": prompt + completion },
            "model": model, "callType": call_type,
        })
    }

    #[test]
    fn price_map_only_object_or_array() {
        assert_eq!(load_price_map(r#"{"m":{"in":1}}"#), Some(json!({ "m": { "in": 1 } })));
        for raw in ["", "  ", "{", "1", "null", "\"x\""] {
            assert_eq!(load_price_map(raw), None, "{raw}");
        }
    }

    #[test]
    fn rates_fall_back_to_star_and_default() {
        let usage = json!({ "prompt_tokens": 1_000_000, "completion_tokens": 500_000 });
        let map = json!({ "a": { "in": 1, "out": 2 }, "*": { "in": 3 } });
        assert_eq!(estimate_cost(Some(&usage), "a", Some(&map)), Some(2.0));
        assert_eq!(estimate_cost(Some(&usage), "b", Some(&map)), Some(3.0));
        assert_eq!(estimate_cost(Some(&usage), "b", Some(&json!({ "a": { "in": 1 } }))), None);
        assert_eq!(estimate_cost(Some(&usage), "", Some(&map)), None);
    }

    #[test]
    fn snapshot_sums_records_by_call_and_model() {
        let records = [rec(10, 5, "a", "advisor"), rec(1, 1, "a", "advisor"), rec(2, 0, "", ""), json!({ "usage": null })];
        let snap = cost_snapshot(&records, Some(&json!({ "a": { "in": 1, "out": 1 } })));
        assert_eq!(snap["calls"], json!(3));
        assert_eq!(snap["total_tokens"], json!(19));
        assert_eq!(snap["cost_known"], json!(true));
        assert_eq!(snap["byModel"]["advisor/a"]["calls"], json!(2));
        assert_eq!(snap["byModel"]["?/?"]["prompt_tokens"], json!(2));
        assert_eq!(cost_snapshot(&records, None)["cost_known"], json!(false));
    }

    #[test]
    fn zero_denominator_drops_the_field() {
        let snap = json!({ "total_tokens": 100, "calls": 2 });
        let m = efficiency_metrics(&snap, &json!({ "total": 3, "inline": 0 })).unwrap();
        assert_eq!(m["tokens_per_finding"], json!(33));
        assert!(m.get("tokens_per_inline").is_none() && m.get("cost_usd").is_none());
        assert_eq!(efficiency_metrics(&json!({}), &json!({ "total": 1 })), None);
    }

    #[test]
    fn missing_cached_tokens_are_marked() {
        let f = usage_event_fields(&json!({ "prompt_tokens": 1, "cached_tokens": 0 }));
        assert_eq!(Value::Object(f), json!({ "prompt_tokens": 1, "cached_tokens": 0 }));
        let f = usage_event_fields(&json!({ "prompt_tokens": 1, "cached_tokens": null }));
        assert_eq!(Value::Object(f), json!({ "prompt_tokens": 1, "provider_omits": true }));
        assert!(usage_event_fields(&json!({ "prompt_tokens": "1" })).is_empty());
        assert!(usage_event_fields(&Value::Null).is_empty());
    }
}
