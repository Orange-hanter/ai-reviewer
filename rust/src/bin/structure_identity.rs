//! Мост lib/structure-identity.mjs.
//!
//!   reconcileIdentity {current, previous?} → {entities, events}

use ai_reviewer::json_bin::{array, serve};
use ai_reviewer::structure_identity::reconcile_identity;

fn main() {
    serve(|op, obj| match op {
        "reconcileIdentity" => Ok(reconcile_identity(array(obj, "current")?, array(obj, "previous")?)),
        other => anyhow::bail!("unknown op: '{other}'"),
    });
}
