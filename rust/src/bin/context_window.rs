//! Мост lib/context-window.mjs → `ai_reviewer::context_window`.
//!
//! Операции:
//!   window          {entry, lines, margin}                                 → запись
//!   chunks          {entries: [[путь, запись]], files: {путь: {validLines}}, margin, minChars}
//!                                     → {windowed: [[путь, запись]], before, after} (только урезанные)
//!   verifier        {entries, candidates, margin, outside, outsideMargin}  → {text, files, before, after}
//!   callLines       {entry, symbol}                                        → [номер строки]
//!   symbolMention   {entry, symbol}                                        → "absent" | "import" | "used"
//!   exportedUnderOtherName {texts, symbol}                                 → bool (хотя бы один текст)

use anyhow::{bail, Context, Result};
use indexmap::IndexMap;
use serde_json::{json, Map, Value};

use ai_reviewer::context_window::{
    build_verifier_file_contents, exported_under_other_name, find_call_lines, symbol_mention,
    window_chunk_file_contents, window_file_entry,
};
use ai_reviewer::findings::js_to_number;
use ai_reviewer::json_bin::{array, number, serve, strings, text};

/// `[...map]` из JS: пары «путь, запись» в порядке карты.
fn entries(obj: &Map<String, Value>, name: &str) -> Result<IndexMap<String, String>> {
    array(obj, name)?
        .iter()
        .map(|pair| {
            let at = |i: usize| pair.get(i).and_then(Value::as_str).map(String::from);
            at(0).zip(at(1)).with_context(|| format!("'{name}': ожидается пара строк"))
        })
        .collect()
}

fn main() {
    serve(|op, obj| {
        Ok(match op {
            "window" => {
                let lines: Vec<f64> = array(obj, "lines")?.iter().filter_map(js_to_number).collect();
                json!(window_file_entry(text(obj, "entry"), &lines, number(obj, "margin")))
            }
            "chunks" => {
                let files = obj.get("files").and_then(Value::as_object);
                let (margin, min_chars) = (number(obj, "margin"), number(obj, "minChars"));
                let out = window_chunk_file_contents(&entries(obj, "entries")?, files, margin, min_chars);
                let windowed: Vec<_> = out.windowed.iter().map(|p| json!([p, out.map[p]])).collect();
                json!({ "windowed": windowed, "before": out.before, "after": out.after })
            }
            "verifier" => {
                let out = build_verifier_file_contents(
                    &entries(obj, "entries")?,
                    array(obj, "candidates")?,
                    number(obj, "margin"),
                    &entries(obj, "outside")?,
                    number(obj, "outsideMargin"),
                );
                json!({ "text": out.text, "files": out.files, "before": out.before, "after": out.after })
            }
            "callLines" => json!(find_call_lines(text(obj, "entry"), text(obj, "symbol"))),
            "symbolMention" => json!(symbol_mention(text(obj, "entry"), text(obj, "symbol"))),
            "exportedUnderOtherName" => {
                let symbol = text(obj, "symbol");
                json!(strings(obj, "texts")?.iter().any(|t| exported_under_other_name(t, symbol)))
            }
            _ => bail!("неизвестная операция: '{op}'"),
        })
    });
}
