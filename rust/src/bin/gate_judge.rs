//! Мост lib/gate-judge.mjs → `ai_reviewer::gate_judge`.
//!
//! Общие аргументы: findings, blockers — индексы, clusters — массивы индексов, blockOn, promoteMin,
//! minorQuorum.
//!
//! Операции:
//!   buildDossier {…, maxFindings, runIndex, runs} → досье
//!   applyVerdict {…, verdict, shadow}             → исход; marks — [{index, set}] для находок

use anyhow::{bail, ensure, Context, Result};
use serde_json::{Map, Value};

use ai_reviewer::gate_judge::{apply_verdict, build_dossier, Gate, Limits};
use ai_reviewer::json_bin::{array, serve, strings};

fn int(obj: &Map<String, Value>, name: &str) -> Result<i64> {
    // Порог из env бывает дробным; сравнивается с целым, поэтому округление вверх его не меняет.
    let n = obj.get(name).and_then(Value::as_f64).with_context(|| format!("аргумент '{name}' должен быть числом"))?;
    Ok(n.ceil() as i64)
}

fn indexes(list: &[Value], len: usize) -> Result<Vec<usize>> {
    list.iter()
        .map(|v| {
            let i = v.as_u64().context("индекс находки должен быть целым ≥ 0")? as usize;
            ensure!(i < len, "индекс находки {i} вне набора из {len}");
            Ok(i)
        })
        .collect()
}

fn main() {
    serve(|op, obj| {
        let findings = array(obj, "findings")?;
        let blockers = indexes(array(obj, "blockers")?, findings.len())?;
        let clusters = array(obj, "clusters")?
            .iter()
            .map(|c| indexes(c.as_array().context("кластер должен быть массивом")?, findings.len()))
            .collect::<Result<Vec<_>>>()?;
        let block_on = strings(obj, "blockOn")?;
        let gate = Gate { findings, blockers: &blockers, clusters: &clusters, block_on: &block_on };
        let limits = Limits { promote_min: int(obj, "promoteMin")?, minor_quorum: int(obj, "minorQuorum")?.max(1) as usize };
        Ok(match op {
            "buildDossier" => build_dossier(
                &gate,
                limits,
                int(obj, "maxFindings")?.max(0) as usize,
                obj.get("runIndex").unwrap_or(&Value::Null),
                array(obj, "runs")?,
            ),
            "applyVerdict" => apply_verdict(
                &gate,
                limits,
                obj.get("verdict").unwrap_or(&Value::Null),
                obj.get("shadow").and_then(Value::as_bool).unwrap_or(false),
            ),
            _ => bail!("неизвестная операция: '{op}'"),
        })
    });
}
