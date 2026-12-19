//! Partial ACP updates. Command and args stay on the stored entry.
use super::super::{AcpConfig, OrchestratorConfig};
use super::redact::{redact_args, redact_text, secret_values};
use super::{
    STRUCTURE_MESSAGE, object_fields, optional_text, rejected, settings, text_field, u64_field,
    usize_field,
};
use crate::Result;
use serde_json::{Map, Value, json};

pub(super) fn input_schema() -> Value {
    json!({
        "agent_id": {"type":"string"},
        "auth_method": {"type":["string","null"]},
        "handshake_timeout_ms": {"type":"integer","minimum":1,"maximum":86400000},
        "run_timeout_ms": {"type":"integer","minimum":1,"maximum":86400000},
        "cancel_timeout_ms": {"type":"integer","minimum":1,"maximum":86400000},
        "idle_timeout_ms": {"type":"integer","minimum":1,"maximum":86400000}
    })
}

pub(super) fn fallback_input() -> Value {
    json!({
        "index": {"type":"integer","minimum":0},
        "agent_id": {"type":"string"},
        "auth_method": {"type":["string","null"]},
        "handshake_timeout_ms": {"type":"integer","minimum":1,"maximum":86400000},
        "run_timeout_ms": {"type":"integer","minimum":1,"maximum":86400000},
        "cancel_timeout_ms": {"type":"integer","minimum":1,"maximum":86400000},
        "idle_timeout_ms": {"type":"integer","minimum":1,"maximum":86400000}
    })
}

pub(super) fn view(config: &OrchestratorConfig) -> Value {
    config
        .acp
        .as_ref()
        .map(|acp| acp_public(acp, &secret_values(config)))
        .unwrap_or(Value::Null)
}

pub(super) fn fallbacks_view(config: &OrchestratorConfig) -> Value {
    let secrets = secret_values(config);
    json!(
        config
            .acp_fallbacks
            .iter()
            .map(|acp| acp_public(acp, &secrets))
            .collect::<Vec<_>>()
    )
}

pub(super) fn apply(next: &mut OrchestratorConfig, value: &Value) -> Result<Value> {
    if value.is_null() {
        return Err(settings(STRUCTURE_MESSAGE));
    }
    let Some(stored) = next.acp.clone() else {
        return Err(settings(STRUCTURE_MESSAGE));
    };
    let fields = object_fields(value)?;
    let mut merged = stored;
    patch_fields(&mut merged, fields, true)?;
    let public = acp_public(&merged, &secret_values(next));
    next.acp = Some(merged);
    Ok(public)
}

pub(super) fn apply_fallback(next: &mut OrchestratorConfig, value: &Value) -> Result<Value> {
    if value.is_null() || value.is_array() || next.acp_fallbacks.is_empty() {
        return Err(settings(STRUCTURE_MESSAGE));
    }
    let fields = object_fields(value)?;
    let index = locate(next, fields)?;
    let mut merged = next.acp_fallbacks[index].clone();
    patch_fields(&mut merged, fields, fields.contains_key("index"))?;
    let public = acp_public(&merged, &secret_values(next));
    next.acp_fallbacks[index] = merged;
    Ok(public)
}

fn locate(config: &OrchestratorConfig, fields: &Map<String, Value>) -> Result<usize> {
    if let Some(raw) = fields.get("index") {
        let index = usize_field(raw)?;
        if index < config.acp_fallbacks.len() {
            Ok(index)
        } else {
            Err(settings(STRUCTURE_MESSAGE))
        }
    } else if let Some(agent_id) = fields.get("agent_id").and_then(Value::as_str) {
        config
            .acp_fallbacks
            .iter()
            .position(|item| item.agent_id == agent_id)
            .ok_or_else(|| settings(STRUCTURE_MESSAGE))
    } else {
        Err(rejected())
    }
}

fn patch_fields(
    stored: &mut AcpConfig,
    fields: &Map<String, Value>,
    agent_is_value: bool,
) -> Result<()> {
    let mut saw = false;
    for (key, child) in fields {
        match key.as_str() {
            "index" => {}
            "agent_id" if agent_is_value => {
                stored.agent_id = text_field(child)?;
                saw = true;
            }
            "agent_id" => {}
            "auth_method" => {
                stored.auth_method = optional_text(child)?;
                saw = true;
            }
            "handshake_timeout_ms" => {
                stored.handshake_timeout_ms = u64_field(child)?;
                saw = true;
            }
            "run_timeout_ms" => {
                stored.run_timeout_ms = u64_field(child)?;
                saw = true;
            }
            "cancel_timeout_ms" => {
                stored.cancel_timeout_ms = u64_field(child)?;
                saw = true;
            }
            "idle_timeout_ms" => {
                stored.idle_timeout_ms = u64_field(child)?;
                saw = true;
            }
            _ => return Err(rejected()),
        }
    }
    if saw { Ok(()) } else { Err(rejected()) }
}

fn acp_public(acp: &AcpConfig, secrets: &[String]) -> Value {
    json!({
        "command": redact_text(&acp.command.display().to_string(), secrets),
        "args": redact_args(&acp.args, secrets),
        "agent_id": acp.agent_id,
        "auth_method": acp.auth_method,
        "handshake_timeout_ms": acp.handshake_timeout_ms,
        "run_timeout_ms": acp.run_timeout_ms,
        "cancel_timeout_ms": acp.cancel_timeout_ms,
        "idle_timeout_ms": acp.idle_timeout_ms,
    })
}
