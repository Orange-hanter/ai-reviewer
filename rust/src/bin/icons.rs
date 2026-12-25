//! Мост lib/icons.mjs → `ai_reviewer::icons`. Операция: iconize {markdown, baseUrl} → текст.

use anyhow::bail;
use serde_json::json;

use ai_reviewer::icons::iconize;
use ai_reviewer::json_bin::{serve, text};

fn main() {
    serve(|op, obj| match op {
        "iconize" => Ok(json!(iconize(text(obj, "markdown"), text(obj, "baseUrl")))),
        _ => bail!("неизвестная операция: '{op}'"),
    });
}
