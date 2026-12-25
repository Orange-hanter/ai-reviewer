//! Мост lib/blast-findings.mjs → `ai_reviewer::blast_findings`.
//!
//! Операции:
//!   parseDependents  {blocks}                                                       → [зависимость]
//!   emit             {blocks, changedPaths, symbols, changes, model?, dropAmbiguous, layout} → [находка]

use anyhow::bail;
use serde_json::{Map, Value};

use ai_reviewer::blast_findings::{
    emit_blast_radius_findings, parse_blast_dependents, BlastDependent, BlastFindingsOpts, Layout,
};
use ai_reviewer::json_bin::{serve, strings, text};

fn main() {
    serve(|op, obj| {
        let blocks = strings(obj, "blocks")?;
        Ok(match op {
            "parseDependents" => parse_blast_dependents(&blocks).iter().map(BlastDependent::to_value).collect(),
            "emit" => {
                let empty = Map::new();
                let profile = obj.get("layout").and_then(Value::as_object).unwrap_or(&empty);
                let layout = Layout {
                    app_dir: text(profile, "appDir").to_string(),
                    layer_dirs: strings(profile, "layerDirs")?,
                };
                let symbols = strings(obj, "symbols")?;
                let opts = BlastFindingsOpts {
                    symbols: &symbols,
                    changes: obj.get("changes").and_then(Value::as_object),
                    model: obj.get("model").and_then(Value::as_str),
                    drop_ambiguous: obj.get("dropAmbiguous") != Some(&Value::Bool(false)),
                    layout: &layout,
                };
                Value::Array(emit_blast_radius_findings(&blocks, &strings(obj, "changedPaths")?, &opts))
            }
            _ => bail!("неизвестная операция: '{op}'"),
        })
    });
}
