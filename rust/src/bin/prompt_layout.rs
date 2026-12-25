//! Мост lib/prompt-layout.mjs → `ai_reviewer::prompt_layout`.
//!
//! Операции:
//!   advisor     {roleMessages}               → {messages: [сообщение] | null}
//!   aggregator  {baseMessages, aggMessages}  → {messages: [сообщение] | null}
//!   prefixChars {messages}                   → число (обёртка считает сама, операция — для parity)

use anyhow::bail;
use serde_json::json;

use ai_reviewer::json_bin::{array, serve};
use ai_reviewer::prompt_layout::{shared_prefix_advisor, shared_prefix_aggregator, shared_prefix_chars};

fn main() {
    serve(|op, obj| {
        Ok(match op {
            "advisor" => json!({ "messages": shared_prefix_advisor(array(obj, "roleMessages")?) }),
            "aggregator" => {
                let (base, agg) = (array(obj, "baseMessages")?, array(obj, "aggMessages")?);
                json!({ "messages": shared_prefix_aggregator(base, agg) })
            }
            "prefixChars" => json!(shared_prefix_chars(array(obj, "messages")?)),
            _ => bail!("неизвестная операция: '{op}'"),
        })
    });
}
