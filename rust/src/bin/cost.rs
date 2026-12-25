//! Мост lib/cost.mjs → `ai_reviewer::cost`.
//!
//! Операции:
//!   loadPriceMap      {raw}                      → {priceMap: таблица цен | null}
//!   estimateCost      {usage, model, priceMap}   → {usd: number | null}
//!   snapshot          {records, priceMap}        → снимок createCostTracker
//!   efficiencyMetrics {snapshot, outcome}        → {metrics: метрики | null}
//!   usageEventFields  {usage}                    → поля события llm_call (обёртка считает сама, операция — для parity)

use anyhow::bail;
use serde_json::{json, Value};

use ai_reviewer::cost::{cost_snapshot, efficiency_metrics, estimate_cost, load_price_map, usage_event_fields};
use ai_reviewer::json_bin::{array, serve, text};

fn main() {
    serve(|op, obj| {
        let arg = |name: &str| obj.get(name).unwrap_or(&Value::Null);
        Ok(match op {
            "loadPriceMap" => json!({ "priceMap": load_price_map(text(obj, "raw")) }),
            "estimateCost" => {
                json!({ "usd": estimate_cost(obj.get("usage"), text(obj, "model"), obj.get("priceMap")) })
            }
            "snapshot" => cost_snapshot(array(obj, "records")?, obj.get("priceMap")),
            "efficiencyMetrics" => json!({ "metrics": efficiency_metrics(arg("snapshot"), arg("outcome")) }),
            "usageEventFields" => Value::Object(usage_event_fields(arg("usage"))),
            _ => bail!("неизвестная операция: '{op}'"),
        })
    });
}
