//! One existing provider, addressed by id. Models may be patched, added, or removed by id.
use super::super::{ModelConfig, ModelProtocol, ModelsConfig, ProviderConfig};
use super::redact::{provider_secrets, redact_text};
use super::{
    MAX_DOCUMENT_BYTES, STRUCTURE_MESSAGE, bool_field, json_len, object_fields, parse_value,
    rejected, settings, text_field, u64_field,
};
use crate::Result;
use serde_json::{Map, Value, json};

fn model_properties() -> Value {
    json!({
        "id": {"type":"string"},
        "max_tokens_field": {"type":"string","enum":["max_tokens","max_completion_tokens"]},
        "supports_reasoning_effort": {"type":"boolean"},
        "supports_reasoning": {"type":"boolean"},
        "supports_adaptive_thinking": {"type":"boolean"},
        "supports_thinking_budget": {"type":"boolean"}
    })
}

pub(super) fn input_schema() -> Value {
    json!({
        "id": {"type":"string"},
        "name": {"type":"string"},
        "protocol": {"type":"string","enum":["openai_compatible","openai_responses","anthropic"]},
        "connect_timeout_ms": {"type":"integer","minimum":1,"maximum":86400000},
        "version": {"type":"string"},
        "model": {"type":"object","properties": model_properties()},
        "add_model": {"type":"object","properties": model_properties()},
        "remove_model": {"type":"string"}
    })
}

pub(super) fn view(models: &ModelsConfig, target: Option<&str>) -> Result<(Value, bool)> {
    let secrets = provider_secrets(models);
    if let Some(target) = target {
        return one(models, target, &secrets);
    }
    let full: Vec<_> = models
        .providers
        .iter()
        .map(|provider| provider_public(provider, None, &secrets))
        .collect();
    if json_len(&full) <= MAX_DOCUMENT_BYTES {
        return Ok((json!(full), false));
    }
    let brief: Vec<_> = models
        .providers
        .iter()
        .map(|provider| json!({"id": provider.id, "name": provider.name, "model_ids": provider.models.iter().map(|model| &model.id).collect::<Vec<_>>()}))
        .collect();
    if json_len(&brief) <= MAX_DOCUMENT_BYTES {
        return Ok((json!(brief), true));
    }
    let ids: Vec<_> = models
        .providers
        .iter()
        .map(|provider| json!({"id": provider.id}))
        .collect();
    Ok((json!(ids), true))
}

pub(super) fn apply(next: &mut super::super::OrchestratorConfig, value: &Value) -> Result<Value> {
    if value.is_null() || value.is_array() {
        return Err(settings(STRUCTURE_MESSAGE));
    }
    let fields = object_fields(value)?;
    if fields.contains_key("models") {
        return Err(settings(STRUCTURE_MESSAGE));
    }
    let id = fields
        .get("id")
        .and_then(Value::as_str)
        .ok_or_else(|| settings(STRUCTURE_MESSAGE))?;
    let index = next
        .models
        .providers
        .iter()
        .position(|provider| provider.id == id)
        .ok_or_else(|| settings(STRUCTURE_MESSAGE))?;
    let secrets = provider_secrets(&next.models);
    let mut provider = next.models.providers[index].clone();
    let touched = patch_provider(&mut provider, fields)?;
    let public = published_provider(&provider, touched.as_deref(), &secrets);
    next.models.providers[index] = provider;
    Ok(public)
}

fn one(models: &ModelsConfig, target: &str, secrets: &[String]) -> Result<(Value, bool)> {
    let (provider_id, model_id) = split_target(target)?;
    let provider = models
        .providers
        .iter()
        .find(|provider| provider.id == provider_id)
        .ok_or_else(rejected)?;
    if let Some(model_id) = model_id {
        let model = provider
            .models
            .iter()
            .find(|model| model.id == model_id)
            .ok_or_else(rejected)?;
        return Ok((
            json!({
                "id": provider.id,
                "name": provider.name,
                "protocol": provider.protocol,
                "model": model
            }),
            false,
        ));
    }
    let public = provider_public(provider, None, secrets);
    if json_len(&public) <= MAX_DOCUMENT_BYTES {
        return Ok((public, false));
    }
    Ok((bounded_model_ids(provider, secrets), true))
}

fn split_target(target: &str) -> Result<(&str, Option<&str>)> {
    if target.is_empty() || target.contains('\0') {
        return Err(rejected());
    }
    match target.split_once('/') {
        Some((provider, model)) if !provider.is_empty() && !model.is_empty() => {
            Ok((provider, Some(model)))
        }
        Some(_) => Err(rejected()),
        None => Ok((target, None)),
    }
}

fn patch_provider(
    provider: &mut ProviderConfig,
    fields: &Map<String, Value>,
) -> Result<Option<String>> {
    let mut saw = false;
    let mut touched = None;
    for (key, child) in fields {
        match key.as_str() {
            "id" => {}
            "name" => {
                provider.name = text_field(child)?;
                saw = true;
            }
            "protocol" => {
                provider.protocol = parse_value::<ModelProtocol>(child)?;
                saw = true;
            }
            "connect_timeout_ms" => {
                provider.connect_timeout_ms = u64_field(child)?;
                saw = true;
            }
            "version" => {
                provider.version = text_field(child)?;
                saw = true;
            }
            "model" => {
                touched = Some(patch_model(provider, child)?);
                saw = true;
            }
            "add_model" => {
                touched = Some(add_model(provider, child)?);
                saw = true;
            }
            "remove_model" => {
                remove_model(provider, child)?;
                saw = true;
            }
            _ => return Err(rejected()),
        }
    }
    if saw { Ok(touched) } else { Err(rejected()) }
}

fn patch_model(provider: &mut ProviderConfig, value: &Value) -> Result<String> {
    let fields = object_fields(value)?;
    let id = fields
        .get("id")
        .and_then(Value::as_str)
        .ok_or_else(rejected)?
        .to_owned();
    let model = provider
        .models
        .iter_mut()
        .find(|model| model.id == id)
        .ok_or_else(|| settings(STRUCTURE_MESSAGE))?;
    if !assign_model_fields(model, fields)? {
        return Err(rejected());
    }
    Ok(id)
}

fn add_model(provider: &mut ProviderConfig, value: &Value) -> Result<String> {
    let fields = object_fields(value)?;
    let id = text_field(fields.get("id").ok_or_else(rejected)?)?;
    let mut model = ModelConfig {
        id: id.clone(),
        max_tokens_field: "max_completion_tokens".to_owned(),
        supports_reasoning_effort: false,
        supports_reasoning: false,
        supports_adaptive_thinking: false,
        supports_thinking_budget: false,
    };
    assign_model_fields(&mut model, fields)?;
    provider.models.push(model);
    Ok(id)
}

fn remove_model(provider: &mut ProviderConfig, value: &Value) -> Result<()> {
    let id = text_field(value)?;
    let Some(index) = provider.models.iter().position(|model| model.id == id) else {
        return Err(rejected());
    };
    provider.models.remove(index);
    Ok(())
}

fn assign_model_fields(model: &mut ModelConfig, fields: &Map<String, Value>) -> Result<bool> {
    let mut saw = false;
    for (key, child) in fields {
        match key.as_str() {
            "id" => {}
            "max_tokens_field" => {
                model.max_tokens_field = text_field(child)?;
                saw = true;
            }
            "supports_reasoning_effort" => {
                model.supports_reasoning_effort = bool_field(child)?;
                saw = true;
            }
            "supports_reasoning" => {
                model.supports_reasoning = bool_field(child)?;
                saw = true;
            }
            "supports_adaptive_thinking" => {
                model.supports_adaptive_thinking = bool_field(child)?;
                saw = true;
            }
            "supports_thinking_budget" => {
                model.supports_thinking_budget = bool_field(child)?;
                saw = true;
            }
            _ => return Err(rejected()),
        }
    }
    Ok(saw)
}

fn published_provider(
    provider: &ProviderConfig,
    only_model: Option<&str>,
    secrets: &[String],
) -> Value {
    if only_model.is_some() {
        return provider_public(provider, only_model, secrets);
    }
    let full = provider_public(provider, None, secrets);
    if json_len(&full) <= MAX_DOCUMENT_BYTES {
        full
    } else {
        bounded_model_ids(provider, secrets)
    }
}

fn provider_header(provider: &ProviderConfig, secrets: &[String]) -> Value {
    json!({
        "id": provider.id,
        "name": provider.name,
        "base_url": redact_text(&provider.base_url, secrets),
        "protocol": provider.protocol,
        "api_key": {"configured": !provider.api_key.is_empty()},
        "connect_timeout_ms": provider.connect_timeout_ms,
        "version": provider.version
    })
}

fn bounded_model_ids(provider: &ProviderConfig, secrets: &[String]) -> Value {
    let mut value = provider_header(provider, secrets);
    value["models_omitted"] = json!(true);
    value["model_ids"] = json!([]);
    if json_len(&value) > MAX_DOCUMENT_BYTES {
        value["model_ids_truncated"] = json!(true);
        return value;
    }
    let mut ids = Vec::new();
    let mut truncated = false;
    for model in &provider.models {
        ids.push(model.id.as_str());
        value["model_ids"] = json!(&ids);
        if json_len(&value) > MAX_DOCUMENT_BYTES {
            ids.pop();
            value["model_ids"] = json!(&ids);
            truncated = true;
            break;
        }
    }
    if ids.len() != provider.models.len() {
        truncated = true;
    }
    if truncated {
        value["model_ids_truncated"] = json!(true);
    }
    value
}

fn provider_public(
    provider: &ProviderConfig,
    only_model: Option<&str>,
    secrets: &[String],
) -> Value {
    let models: Vec<&ModelConfig> = match only_model {
        Some(id) => provider
            .models
            .iter()
            .filter(|model| model.id == id)
            .collect(),
        None => provider.models.iter().collect(),
    };
    let mut value = provider_header(provider, secrets);
    value["models"] = json!(models);
    if only_model.is_some() && provider.models.len() != models.len() {
        value["models_omitted"] = json!(true);
    }
    value
}
