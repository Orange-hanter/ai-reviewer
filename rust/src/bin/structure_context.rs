//! Мост lib/structure-context.mjs.
//!
//!   buildStructureContext {facts, assessment, request: {headSha?, snapshotFingerprint?, scopeRefs?,
//!     taskRef?, contractRefs?, tokenBudget?, dependencyDepth?, limits?}} → structure_context
//!
//! Не-конечные числа request приходят строками ("Infinity"): JSON их не несёт.

use ai_reviewer::json_bin::serve;
use ai_reviewer::structure_context::{build_structure_context, ContextRequest};
use serde_json::Value;

fn main() {
    serve(|op, obj| {
        let arg = |name: &str| obj.get(name).unwrap_or(&Value::Null);
        match op {
            "buildStructureContext" => build_structure_context(
                arg("facts"),
                arg("assessment"),
                &ContextRequest::from_value(arg("request")),
            ),
            other => anyhow::bail!("unknown op: '{other}'"),
        }
    });
}
