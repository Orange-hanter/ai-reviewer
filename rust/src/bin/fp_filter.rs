//! Мост lib/{fp-patterns,absent-path,findings}.mjs → `ai_reviewer::{fp_patterns, absent_path, fp_filter}`.
//!
//! Операции:
//!   parsePatterns  {text}                                       → [{id, regex, requiresPath, matchChangedBasename}]
//!   matchPatterns  {text, changedPaths, patterns}               → {id: string | null}
//!   filter         {findings, changedPaths, patterns, repoFiles?} → [{index, pattern} | {index, path}]
//!   buildIndex     {repoFiles, changedPaths}                    → {files: [путь] | null}
//!   resolvePath    {token, file?, repoFiles}                    → {path: string | null}
//!   findExisting   {finding, repoFiles}                         → {path: string | null}
//!
//! `patterns` — `{id, regex: {source, flags}, requiresPath, matchChangedBasename}`; `repoFiles` в
//! операциях, кроме buildIndex, — уже нормализованный список из него. «Не нашлось» — null внутри
//! объекта: голый null для обёртки значит «бинаря нет».

use anyhow::{bail, Context, Result};
use serde_json::{json, Map, Value};

use ai_reviewer::absent_path::{
    build_repo_path_index, find_absent_but_existing_path, resolve_mentioned_path, RepoPathIndex,
};
use ai_reviewer::fp_filter::{filter_false_positives, Reason};
use ai_reviewer::fp_patterns::{match_fp_patterns, parse_fp_patterns_text, FpPattern};
use ai_reviewer::json_bin::{array, serve, strings, text};

fn patterns(obj: &Map<String, Value>) -> Result<Vec<FpPattern>> {
    array(obj, "patterns")?
        .iter()
        .map(|p| FpPattern::from_value(p).with_context(|| format!("FP-паттерн не компилируется: {}", p["id"])))
        .collect()
}

fn index(obj: &Map<String, Value>) -> Result<Option<RepoPathIndex>> {
    match obj.get("repoFiles") {
        None | Some(Value::Null) => Ok(None),
        Some(_) => Ok(Some(RepoPathIndex::from_files(strings(obj, "repoFiles")?))),
    }
}

fn main() {
    serve(|op, obj| {
        Ok(match op {
            "parsePatterns" => parse_fp_patterns_text(text(obj, "text")).iter().map(FpPattern::to_value).collect(),
            "matchPatterns" => {
                let patterns = patterns(obj)?;
                json!({ "id": match_fp_patterns(text(obj, "text"), &strings(obj, "changedPaths")?, &patterns) })
            }
            "filter" => filter_false_positives(
                array(obj, "findings")?,
                &strings(obj, "changedPaths")?,
                &patterns(obj)?,
                index(obj)?.as_ref(),
            )
            .into_iter()
            .map(|(index, reason)| match reason {
                Reason::Pattern(id) => json!({ "index": index, "pattern": id }),
                Reason::PathExists(path) => json!({ "index": index, "path": path }),
            })
            .collect(),
            "buildIndex" => {
                let built = build_repo_path_index(Some(&strings(obj, "repoFiles")?), &strings(obj, "changedPaths")?);
                json!({ "files": built.as_ref().map(RepoPathIndex::files) })
            }
            "resolvePath" => {
                let index = index(obj)?.context("нужен repoFiles")?;
                let file = obj.get("file").and_then(Value::as_str);
                json!({ "path": resolve_mentioned_path(text(obj, "token"), file, &index) })
            }
            "findExisting" => {
                let finding = obj.get("finding").unwrap_or(&Value::Null);
                json!({ "path": find_absent_but_existing_path(finding, index(obj)?.as_ref()) })
            }
            _ => bail!("неизвестная операция: '{op}'"),
        })
    });
}
