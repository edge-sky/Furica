//! Partial updates for runtime limits. Startup fields stay in the saved document.
use super::super::{OrchestratorConfig, RuntimeLimits};
use super::{rejected, u32_field, u64_field, usize_field};
use crate::Result;
use serde_json::{Map, Value, json};

pub(super) fn startup_differs(saved: &OrchestratorConfig, live: &OrchestratorConfig) -> bool {
    saved.limits.channel_capacity != live.limits.channel_capacity
        || saved.limits.context_max_bytes != live.limits.context_max_bytes
}

pub(super) fn input_schema() -> Value {
    let mut fields = Map::new();
    fields.insert(
        "channel_capacity".into(),
        json!({"type":"integer","minimum":1,"maximum":4096,"effect":"restart"}),
    );
    fields.insert(
        "context_max_bytes".into(),
        json!({"type":"integer","minimum":1,"maximum":1073741824,"effect":"restart"}),
    );
    for name in [
        "inference_timeout_ms",
        "max_history_messages",
        "max_context_bytes",
        "max_output_tokens",
        "max_utterance_ms",
        "max_generated_audio_ms",
        "max_agent_connections",
        "max_runs",
        "question_timeout_ms",
        "heartbeat_timeout_ms",
        "upload_retry_limit",
        "upload_retry_window_ms",
    ] {
        fields.insert(name.into(), json!({"type":"integer"}));
    }
    Value::Object(fields)
}

pub(super) fn apply(next: &mut OrchestratorConfig, value: &Value) -> Result<Value> {
    let fields = value
        .as_object()
        .filter(|fields| !fields.is_empty())
        .ok_or_else(rejected)?;
    let mut limits = next.limits.clone();
    for (key, child) in fields {
        assign_field(&mut limits, key, child)?;
    }
    next.limits = limits;
    Ok(json!(next.limits))
}

fn assign_field(limits: &mut RuntimeLimits, key: &str, value: &Value) -> Result<()> {
    match key {
        "channel_capacity" => limits.channel_capacity = usize_field(value)?,
        "inference_timeout_ms" => limits.inference_timeout_ms = u64_field(value)?,
        "max_history_messages" => limits.max_history_messages = usize_field(value)?,
        "max_context_bytes" => limits.max_context_bytes = usize_field(value)?,
        "max_output_tokens" => limits.max_output_tokens = u32_field(value)?,
        "max_utterance_ms" => limits.max_utterance_ms = u64_field(value)?,
        "max_generated_audio_ms" => limits.max_generated_audio_ms = u64_field(value)?,
        "max_agent_connections" => limits.max_agent_connections = usize_field(value)?,
        "max_runs" => limits.max_runs = usize_field(value)?,
        "question_timeout_ms" => limits.question_timeout_ms = u64_field(value)?,
        "heartbeat_timeout_ms" => limits.heartbeat_timeout_ms = u64_field(value)?,
        "upload_retry_limit" => limits.upload_retry_limit = u32_field(value)?,
        "upload_retry_window_ms" => limits.upload_retry_window_ms = u64_field(value)?,
        "context_max_bytes" => limits.context_max_bytes = u64_field(value)?,
        _ => return Err(rejected()),
    }
    Ok(())
}
