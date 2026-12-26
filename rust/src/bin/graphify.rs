//! Мост lib/graphify.mjs → `ai_reviewer::graphify`.
//!
//! `graph` — `graphPayload(index)` из обёртки или null, если граф не прочитан; для `plan` обязателен.
//!
//! Операции:
//!   plan               {graph, symbols, changedPaths}            → {outsidePaths, symbols: [{own, importers}]}
//!   outsideDefinitions {files: [[путь, текст]], symbols}         → [[путь]] (по символам)
//!   assemble           {graph, answers, changedPaths, texts, dropAmbiguous, freshness, limits}
//!                                                                → {blocks, metrics}
//!   unavailableReason  {metrics}                                 → {reason}
//!   resolveNode        {graph, query}                            → {at: номер в graph.nodes}
//!   enrich             {graph, dep, seedQuery}                   → добавленные поля
//!   formatDep          {dep}                                     → строка
//!   formatBlock        {symbol, deps, limits, seedIsGodNode}     → строка
//!   dedupe             {deps, dropAmbiguous}                     → [номер в deps]
//!   namespaceCalls     {text, importer, target, symbol}          → [номер строки]
//!   definesSymbol      {text, symbol}                            → bool

use anyhow::{bail, Context, Result};
use serde::de::DeserializeOwned;
use serde_json::{json, Map, Value};

use ai_reviewer::graphify::{
    assemble, blast_unavailable_reason, dedupe_deps_by_file, defines_symbol, enrich_affected_dep, find_namespace_calls,
    format_blast_block, format_dep_entry, outside_definitions, plan, resolve_unique_node, AssembleInput, Dep, GraphIndex,
    Limits,
};
use ai_reviewer::json_bin::{number, serve, strings, text};

fn arg<T: DeserializeOwned>(obj: &Map<String, Value>, name: &str) -> Result<T> {
    T::deserialize(obj.get(name).unwrap_or(&Value::Null)).with_context(|| format!("аргумент '{name}'"))
}

fn graph(obj: &Map<String, Value>) -> Result<Option<GraphIndex>> {
    Ok(arg::<Option<_>>(obj, "graph")?.map(GraphIndex::new))
}

fn limits(obj: &Map<String, Value>) -> Result<Limits> {
    let limits = obj.get("limits").and_then(Value::as_object).context("аргумент 'limits'")?;
    Ok(Limits {
        god_node_threshold: number(limits, "godNodeThreshold"),
        max_deps_per_symbol: number(limits, "maxDepsPerSymbol"),
    })
}

fn flag(obj: &Map<String, Value>, name: &str) -> bool {
    obj.get(name).and_then(Value::as_bool).unwrap_or(false)
}

fn main() {
    serve(|op, obj| {
        Ok(match op {
            "plan" => {
                let index = graph(obj)?.context("аргумент 'graph'")?;
                plan(&index, &strings(obj, "symbols")?, &strings(obj, "changedPaths")?.into_iter().collect())
            }
            "outsideDefinitions" => {
                json!(outside_definitions(&arg::<Vec<(String, String)>>(obj, "files")?, &strings(obj, "symbols")?))
            }
            "assemble" => {
                let input = AssembleInput {
                    answers: arg(obj, "answers")?,
                    changed_paths: strings(obj, "changedPaths")?.into_iter().collect(),
                    texts: arg(obj, "texts")?,
                    drop_ambiguous: flag(obj, "dropAmbiguous"),
                    freshness: arg(obj, "freshness")?,
                };
                assemble(graph(obj)?.as_ref(), &input, limits(obj)?)
            }
            "unavailableReason" => {
                json!({ "reason": blast_unavailable_reason(obj.get("metrics").unwrap_or(&Value::Null)) })
            }
            "resolveNode" => {
                let index = graph(obj)?;
                json!({ "at": index.as_ref().and_then(|i| i.position(resolve_unique_node(i, text(obj, "query"))?)) })
            }
            "enrich" => {
                enrich_affected_dep(arg::<Dep>(obj, "dep")?, text(obj, "seedQuery"), graph(obj)?.as_ref()).enriched_fields()
            }
            "formatDep" => json!(format_dep_entry(&arg::<Dep>(obj, "dep")?)),
            "formatBlock" => json!(format_blast_block(
                text(obj, "symbol"),
                &arg::<Vec<Dep>>(obj, "deps")?,
                limits(obj)?,
                flag(obj, "seedIsGodNode"),
            )),
            "dedupe" => json!(dedupe_deps_by_file(&arg::<Vec<Dep>>(obj, "deps")?, flag(obj, "dropAmbiguous"))),
            "namespaceCalls" => json!(find_namespace_calls(
                text(obj, "text"),
                text(obj, "importer"),
                text(obj, "target"),
                text(obj, "symbol"),
            )),
            "definesSymbol" => json!(defines_symbol(text(obj, "text"), text(obj, "symbol"))),
            _ => bail!("неизвестная операция '{op}'"),
        })
    })
}
