//! Мост lib/symbol-cards.mjs → `ai_reviewer::symbol_cards`.
//!
//! `graph` — `graphPayload(index)` из lib/graphify.mjs или null; `lines` — строки файла.
//!
//! Операции:
//!   buildSymbolCards {paths, graph, sections, windows, files, bodyMaxLines, root, appDir}
//!                                     → {byPath: [[путь, [карточка]]], metrics, needs: [путь]}
//!       files: {путь: [строка] | null}; непустой needs — прочитать эти файлы и повторить
//!   selectChunkCards {byPath, chunkPaths, max, maxChars, visibleText} → {cards, names, dropped, chars, visible}
//!   hashInputs       {cards: [[карточка]]}                            → [строка]
//!   outcome          {chunks, llmFindings, finalFindings, inline: [номер в finalFindings]} → сводка
//!   batch            {corpus, calls} → [результат]: много вызовов одним процессом, для parity;
//!       `linesRef`/`textRef` вызова ссылаются на элемент corpus
//! и по одной на функцию: extractUsedIdentifiers, packageImportedNames, relativeImportBindings,
//! extractNamespaceCalls, maskNonCode, scanDeclaration, cardDeclaration, declarationTest,
//! hasLocalBinding, addedEntriesOfSection, isAbsenceClaim, isSymbolCardPath, resolveImportPath,
//! resolveCardNode, renderSymbolCard.

use std::collections::{HashMap, HashSet};
use std::path::Path;

use anyhow::{bail, Context, Result};
use indexmap::IndexMap;
use serde::de::DeserializeOwned;
use serde::Deserialize;
use serde_json::{json, Map, Value};

use ai_reviewer::graphify::GraphIndex;
use ai_reviewer::json_bin::{array, number, serve, strings, text};
use ai_reviewer::symbol_cards::*;

fn arg<T: DeserializeOwned>(obj: &Map<String, Value>, name: &str) -> Result<T> {
    T::deserialize(obj.get(name).unwrap_or(&Value::Null)).with_context(|| format!("аргумент '{name}'"))
}

fn graph(obj: &Map<String, Value>) -> Result<Option<GraphIndex>> {
    Ok(arg::<Option<_>>(obj, "graph")?.map(GraphIndex::new))
}

/// Строка объявления: номер вне файла (в том числе отрицательный) — пустой заголовок.
fn start(obj: &Map<String, Value>) -> usize {
    obj.get("startIdx").and_then(Value::as_u64).map_or(usize::MAX, |n| n as usize)
}

fn decl(d: Declaration) -> Value {
    json!({ "header": d.header, "endIdx": d.end_idx })
}

fn call(op: &str, c: &Map<String, Value>) -> Result<Value> {
    let lines = || strings(c, "lines");
    Ok(match op {
        "buildSymbolCards" => {
            let index = graph(c)?;
            let (sections, windows): (HashMap<_, _>, HashMap<_, _>) = (arg(c, "sections")?, arg(c, "windows")?);
            let r = build_symbol_cards(
                &strings(c, "paths")?,
                &BuildOpts {
                    graph_index: index.as_ref(),
                    sections: &sections,
                    windows: &windows,
                    files: &arg(c, "files")?,
                    body_max_lines: number(c, "bodyMaxLines"),
                    root: Path::new(text(c, "root")),
                    app_dir: text(c, "appDir"),
                },
            );
            json!({ "byPath": r.by_path.into_iter().collect::<Vec<_>>(), "metrics": r.metrics, "needs": r.needs })
        }
        "selectChunkCards" => {
            let by_path: IndexMap<String, Vec<SymbolCard>> =
                arg::<Vec<(String, Vec<SymbolCard>)>>(c, "byPath")?.into_iter().collect();
            json!(select_chunk_cards(
                &by_path,
                &strings(c, "chunkPaths")?,
                number(c, "max"),
                number(c, "maxChars"),
                text(c, "visibleText"),
            ))
        }
        "hashInputs" => {
            let groups: Vec<Vec<SymbolCard>> = arg(c, "cards")?;
            json!(groups.iter().map(|cards| symbol_cards_hash_input(cards)).collect::<Vec<_>>())
        }
        "outcome" => symbol_cards_outcome(
            array(c, "chunks")?,
            array(c, "llmFindings")?,
            array(c, "finalFindings")?,
            &arg::<Vec<usize>>(c, "inline")?,
        ),
        "batch" => {
            let corpus = array(c, "corpus")?;
            json!(array(c, "calls")?.iter().map(|one| batched(one, corpus)).collect::<Result<Vec<_>>>()?)
        }
        "extractUsedIdentifiers" => json!(extract_used_identifiers(&lines()?).into_iter().collect::<Vec<_>>()),
        "packageImportedNames" => json!(package_imported_names(&lines()?)),
        "relativeImportBindings" => json!(relative_import_bindings(&lines()?).into_iter().collect::<Vec<_>>()),
        "extractNamespaceCalls" => {
            let namespaces: HashSet<String> = strings(c, "namespaces")?.into_iter().collect();
            json!(extract_namespace_calls(&lines()?, &namespaces).into_iter().collect::<Vec<_>>())
        }
        "maskNonCode" => json!(mask_non_code(&lines()?)),
        "scanDeclaration" => decl(scan_declaration(&lines()?, start(c), number(c, "maxLines") as usize)),
        "cardDeclaration" => decl(card_declaration(&lines()?, start(c), text(c, "name"))),
        "declarationTest" => json!(declaration_test(text(c, "name"), text(c, "text"))),
        "hasLocalBinding" => json!(has_local_binding(&lines()?, text(c, "name"))),
        "addedEntriesOfSection" => {
            let entries = added_entries_of_section(text(c, "section"));
            json!(entries.iter().map(|e| json!({ "line": e.line, "text": e.text })).collect::<Vec<_>>())
        }
        "isAbsenceClaim" => json!(is_absence_claim(c.get("finding").unwrap_or(&Value::Null))),
        "isSymbolCardPath" => json!(is_symbol_card_path(text(c, "path"))),
        "resolveImportPath" => {
            let files: HashSet<String> = strings(c, "files")?.into_iter().collect();
            json!({ "path": resolve_import_path(text(c, "caller"), text(c, "spec"), &|f| files.contains(f)) })
        }
        "resolveCardNode" => {
            let index = graph(c)?;
            let r = resolve_card_node(index.as_ref(), text(c, "name"));
            json!({ "id": r.node.map(|n| &n.id), "reason": r.reason })
        }
        "renderSymbolCard" => json!(render_symbol_card(&arg(c, "card")?)),
        _ => bail!("неизвестная операция '{op}'"),
    })
}

fn batched(one: &Value, corpus: &[Value]) -> Result<Value> {
    let mut args = one.as_object().context("вызов — не объект")?.clone();
    let at = |args: &Map<String, Value>, key: &str| args.get(key).and_then(Value::as_u64).and_then(|i| corpus.get(i as usize));
    if let Some(lines) = at(&args, "linesRef") {
        args.insert("lines".into(), lines.clone());
    }
    if let Some(lines) = at(&args, "textRef") {
        let lines: Vec<String> = Vec::deserialize(lines).context("corpus")?;
        args.insert("text".into(), json!(lines.join("\n")));
    }
    call(text(&args, "op"), &args)
}

fn main() {
    serve(call);
}
