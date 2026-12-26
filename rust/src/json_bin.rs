//! Каркас бинаря-моста: JSON `{"op": "...", ...аргументы}` на stdin, результат — JSON на
//! stdout, ошибка — код 2 и `{"error": "..."}` на stderr (её текст читает `rustModule` в
//! lib/rust-bin.mjs).

use std::collections::HashMap;
use std::io::Read;

use anyhow::{Context, Result};
use serde_json::{json, Map, Value};

/// Обслуживает один вызов: `handle(op, вход)` возвращает результат операции.
pub fn serve(handle: impl FnOnce(&str, &Map<String, Value>) -> Result<Value>) {
    if let Err(e) = run(handle) {
        eprintln!("{}", json!({ "error": format!("{e:#}") }));
        std::process::exit(2);
    }
}

fn run(handle: impl FnOnce(&str, &Map<String, Value>) -> Result<Value>) -> Result<()> {
    let mut input = String::new();
    std::io::stdin().read_to_string(&mut input).context("чтение stdin")?;
    let v: Value = serde_json::from_str(&input).context("вход не является JSON")?;
    let obj = v.as_object().context("вход должен быть JSON-объектом")?;
    let op = obj.get("op").and_then(Value::as_str).unwrap_or("");
    println!("{}", serde_json::to_string(&handle(op, obj)?)?);
    Ok(())
}

/// Аргумент-массив: отсутствие и null — пустой список, как `|| []` в JS.
pub fn array<'a>(obj: &'a Map<String, Value>, name: &str) -> Result<&'a [Value]> {
    match obj.get(name) {
        None | Some(Value::Null) => Ok(&[]),
        Some(Value::Array(a)) => Ok(a),
        Some(_) => anyhow::bail!("аргумент '{name}' должен быть массивом"),
    }
}

/// Аргумент-массив строк; не-строки приводятся, как `String(x)` в JS.
pub fn strings(obj: &Map<String, Value>, name: &str) -> Result<Vec<String>> {
    Ok(array(obj, name)?.iter().map(crate::findings::js_to_string).collect())
}

/// Строковый аргумент; нет или не строка — пустая.
pub fn text<'a>(obj: &'a Map<String, Value>, name: &str) -> &'a str {
    obj.get(name).and_then(Value::as_str).unwrap_or("")
}

/// Числовой аргумент; NaN и ±Infinity приходят строками (в JSON их нет).
pub fn number(obj: &Map<String, Value>, name: &str) -> f64 {
    obj.get(name).and_then(crate::findings::js_to_number).unwrap_or(f64::NAN)
}

/// Аргумент `pathMap`: пары строк `[...map]` из JS.
pub fn path_map(obj: &Map<String, Value>) -> Result<HashMap<String, String>> {
    array(obj, "pathMap")?
        .iter()
        .map(|pair| {
            let at = |i: usize| pair.get(i).and_then(Value::as_str).map(String::from);
            at(0).zip(at(1)).context("'pathMap': ожидается пара строк")
        })
        .collect()
}

/// Аргумент-предел `slice(0, n)`; отсутствие — `default`.
pub fn limit(obj: &Map<String, Value>, default: usize) -> Result<usize> {
    match obj.get("limit") {
        None => Ok(default),
        Some(v) => v.as_u64().map(|n| n as usize).context("аргумент 'limit' должен быть целым ≥ 0"),
    }
}
