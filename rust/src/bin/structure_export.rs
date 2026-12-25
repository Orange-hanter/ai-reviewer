//! Мост lib/structure-export.mjs. Запись файлов остаётся в JS.
//!
//!   buildStructureMarkdown {facts, assessment, owner?, generatedAt?} → string

use ai_reviewer::json_bin::serve;
use ai_reviewer::structure_export::{build_structure_markdown, MarkdownOptions};
use serde_json::Value;

fn main() {
    serve(|op, obj| {
        let text = |name: &str| obj.get(name).and_then(Value::as_str).map(String::from);
        match op {
            "buildStructureMarkdown" => {
                let options = MarkdownOptions { owner: text("owner"), generated_at: text("generatedAt") };
                Ok(Value::String(build_structure_markdown(&Value::Object(obj.clone()), &options)?))
            }
            other => anyhow::bail!("unknown op: '{other}'"),
        }
    });
}
