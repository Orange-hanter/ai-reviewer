//! Мост lib/structure-drift.mjs.
//!
//!   suggestObligationLinks     {obligations?, facts?, limit?}          → [suggestion]
//!   computeStructureDrift      {facts, assessment, obligationsExport?, confirmedClaims?,
//!                               linkSuggestions?}                      → structure_drift
//!   reconcileStructureFindings {previous?, current?, snapshotFingerprint} → [finding]
//!   applyStructureWaivers      {findings?, waivers?, expiresMs, nowMs} → [finding]
//!   triageStructureFindings    {findings?, limit?}                     → [finding]
//!
//! Часы и `Date.parse` остаются в JS: `expiresMs[i]` — срок waivers[i], null — дата не разобрана.

use ai_reviewer::json_bin::{array, limit, serve};
use ai_reviewer::structure_drift::{
    apply_structure_waivers, compute_structure_drift, reconcile_structure_findings,
    suggest_obligation_links, triage_structure_findings, DriftInput,
};
use anyhow::Context;
use serde_json::Value;

fn main() {
    serve(|op, obj| {
        let arg = |name: &str| obj.get(name).unwrap_or(&Value::Null);
        Ok(match op {
            "suggestObligationLinks" => Value::Array(suggest_obligation_links(
                obj.get("obligations"),
                obj.get("facts"),
                limit(obj, 5)?,
            )),
            "computeStructureDrift" => compute_structure_drift(&DriftInput {
                facts: arg("facts"),
                assessment: arg("assessment"),
                obligations_export: obj.get("obligationsExport"),
                confirmed_claims: obj.get("confirmedClaims"),
                link_suggestions: obj.get("linkSuggestions"),
            })?,
            "reconcileStructureFindings" => Value::Array(reconcile_structure_findings(
                array(obj, "previous")?,
                array(obj, "current")?,
                arg("snapshotFingerprint").as_str().context("аргумент 'snapshotFingerprint' должен быть строкой")?,
            )),
            "applyStructureWaivers" => {
                let expires: Vec<Option<f64>> = array(obj, "expiresMs")?.iter().map(Value::as_f64).collect();
                let now = arg("nowMs").as_f64().context("аргумент 'nowMs' должен быть числом")?;
                Value::Array(apply_structure_waivers(array(obj, "findings")?, array(obj, "waivers")?, &expires, now))
            }
            "triageStructureFindings" => {
                Value::Array(triage_structure_findings(array(obj, "findings")?, limit(obj, 20)?)?)
            }
            other => anyhow::bail!("unknown op: '{other}'"),
        })
    });
}
