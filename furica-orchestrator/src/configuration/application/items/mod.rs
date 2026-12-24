//! Configuration item rules and the bindings that can read or edit them.
mod acp;
mod limits;
mod providers;
mod redact;
mod speech;

pub(super) use super::present;
use super::{ModelReference, ModelsConfig, OrchestratorConfig};
use crate::{Error, Result};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use std::path::PathBuf;

pub(crate) use redact::{redact_json_args, redact_text, secret_values};

const MAX_ITEMS: usize = 32;
const MAX_OPTIONS: usize = 64;
const MAX_OPTION_BYTES: usize = 8 * 1024;
const MAX_DESCRIPTION: usize = 512;
const MAX_TEXT: usize = 8192;
pub(super) const MAX_DOCUMENT_BYTES: usize = 16 * 1024;
const WORKSPACE_MESSAGE: &str = "工作区请在设置页修改。";
const ADDRESS_MESSAGE: &str = "服务地址、启动命令和启动参数请在设置页修改。";
const SECRET_MESSAGE: &str = "密钥请在设置页修改，这里不会显示或保存密钥。";
const STRUCTURE_MESSAGE: &str = "不能在此增删、重排或更换带有地址或密钥的项目，请到设置页完成。";

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Item {
    pub key: String,
    pub description: String,
    pub rule: Rule,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Rule {
    Text {
        max_length: Option<usize>,
    },
    Number {
        minimum: Option<i64>,
        maximum: Option<i64>,
    },
    Boolean,
    /// `None` allows every model currently in the catalog.
    Models {
        allowed: Option<Vec<ModelReference>>,
    },
    Readonly,
    Document,
}

#[derive(Clone, Copy)]
enum Binding {
    Workspace,
    DefaultModel,
    Purpose(&'static str),
    Providers,
    Vad,
    Stt,
    Tts,
    Acp,
    AcpFallbacks,
    Limits,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Forbidden {
    Secret,
    Address,
}

impl Binding {
    fn accepts(self, rule: &Rule) -> bool {
        match self {
            Self::Workspace => matches!(rule, Rule::Readonly),
            Self::DefaultModel | Self::Purpose(_) => matches!(rule, Rule::Models { .. }),
            Self::Providers
            | Self::Vad
            | Self::Stt
            | Self::Tts
            | Self::Acp
            | Self::AcpFallbacks
            | Self::Limits => matches!(rule, Rule::Document),
        }
    }

    fn effect_name(self) -> &'static str {
        match self {
            Self::Workspace => "read",
            Self::DefaultModel | Self::Purpose(_) | Self::Providers => "later_tasks",
            Self::Vad | Self::Stt | Self::Tts | Self::Acp | Self::AcpFallbacks | Self::Limits => {
                "reload"
            }
        }
    }
}

fn binding(key: &str) -> Option<Binding> {
    Some(match key {
        "workspace" => Binding::Workspace,
        "default_model" => Binding::DefaultModel,
        "reply_model" => Binding::Purpose("reply"),
        "route_model" => Binding::Purpose("route"),
        "clarify_model" => Binding::Purpose("clarify"),
        "summary_model" => Binding::Purpose("summary"),
        "description_judgment_model" => Binding::Purpose("description_judgment"),
        "description_model" => Binding::Purpose("description"),
        "providers" => Binding::Providers,
        "vad" => Binding::Vad,
        "stt" => Binding::Stt,
        "tts" => Binding::Tts,
        "acp" => Binding::Acp,
        "acp_fallbacks" => Binding::AcpFallbacks,
        "limits" => Binding::Limits,
        _ => return None,
    })
}

pub(crate) fn legal_key(key: &str) -> bool {
    binding(key).is_some()
}

pub(crate) fn editable(item: &Item) -> bool {
    binding(&item.key).is_some_and(|bound| bound.accepts(&item.rule))
}

pub(crate) fn list(
    saved: &OrchestratorConfig,
    live: &OrchestratorConfig,
    items: &[Item],
) -> Result<Value> {
    let mut listed = Vec::new();
    let mut truncated = false;
    for item in items.iter().filter(|item| editable(item)) {
        if listed.len() == MAX_ITEMS {
            truncated = true;
            break;
        }
        listed.push(describe(item, saved, live, false, None)?);
    }
    let mut body = json!({"items": listed});
    if truncated {
        body["truncated"] = json!(true);
    }
    Ok(body)
}

pub(crate) fn read(
    saved: &OrchestratorConfig,
    live: &OrchestratorConfig,
    items: &[Item],
    key: &str,
    target: Option<&str>,
) -> Result<Value> {
    let item = available(items, key)?;
    if target.is_some() && !matches!(binding(&item.key), Some(Binding::Providers)) {
        return Err(rejected());
    }
    describe(item, saved, live, true, target)
}

pub(crate) fn assign(
    saved: &mut OrchestratorConfig,
    live: &OrchestratorConfig,
    items: &[Item],
    key: &str,
    value: &Value,
) -> Result<Value> {
    let item = available(items, key)?;
    let bound = binding(&item.key).ok_or_else(unavailable)?;
    if access(bound, saved) == "read" {
        return Err(settings(if matches!(bound, Binding::Workspace) {
            WORKSPACE_MESSAGE
        } else {
            STRUCTURE_MESSAGE
        }));
    }
    redact::guard_payload(value)?;
    let mut next = saved.clone();
    let stored = mutate(&mut next, bound, &item.rule, value)?;
    next.validate()?;
    let effect = effect_of(bound, &next, live);
    let pending = section_differs(&next, live, bound);
    *saved = next;
    Ok(json!({"key": item.key, "value": stored, "effect": effect, "pending": pending}))
}

fn available<'a>(items: &'a [Item], key: &str) -> Result<&'a Item> {
    items
        .iter()
        .find(|item| item.key == key && editable(item))
        .ok_or_else(unavailable)
}

fn describe(
    item: &Item,
    saved: &OrchestratorConfig,
    live: &OrchestratorConfig,
    detailed: bool,
    target: Option<&str>,
) -> Result<Value> {
    let Some(bound) = binding(&item.key) else {
        return Ok(json!({}));
    };
    let mut entry = json!({
        "key": item.key,
        "description": clip(&item.description, MAX_DESCRIPTION),
        "edit": edit_name(&item.rule),
        "access": access(bound, saved),
        "effect": effect_of(bound, saved, live),
        "pending": section_differs(saved, live, bound),
    });
    if let Some(input) = input_of(bound, saved) {
        entry["input"] = input;
    }
    if let Rule::Text {
        max_length: Some(limit),
    } = &item.rule
    {
        entry["max_length"] = json!(limit);
    }
    if let Rule::Number { minimum, maximum } = &item.rule {
        if let Some(minimum) = minimum {
            entry["minimum"] = json!(minimum);
        }
        if let Some(maximum) = maximum {
            entry["maximum"] = json!(maximum);
        }
    }
    if let Rule::Models { allowed } = &item.rule {
        if allowed.is_none() {
            entry["options_from"] = json!("models");
        } else {
            entry["whitelist"] = json!(true);
        }
        if detailed {
            let (options, truncated) = visible_options(&saved.models, allowed.as_deref());
            entry["options"] = json!(options);
            entry["options_truncated"] = json!(truncated);
        }
    }
    if let Some(fields) = read_only_fields(bound, saved) {
        entry["read_only_fields"] = json!(fields);
    }
    if matches!(bound, Binding::Limits) {
        entry["restart_fields"] = json!(["channel_capacity", "context_max_bytes"]);
    }
    if matches!(bound, Binding::Providers) {
        entry["read_target"] = json!("provider id or provider/model id");
    }
    if detailed {
        if matches!(bound, Binding::Providers) {
            let (value, truncated) = providers::view(&saved.models, target)?;
            entry["value"] = value;
            entry["value_truncated"] = json!(truncated);
        } else {
            entry["value"] = stored_value(bound, saved)?;
        }
    }
    Ok(entry)
}

fn effect_of(
    bound: Binding,
    saved: &OrchestratorConfig,
    live: &OrchestratorConfig,
) -> &'static str {
    // Reload cannot apply while a startup field is still unapplied; Shell rejects that reload.
    if bound.effect_name() == "reload" && limits::startup_differs(saved, live) {
        "restart"
    } else {
        bound.effect_name()
    }
}

fn input_of(bound: Binding, saved: &OrchestratorConfig) -> Option<Value> {
    Some(match bound {
        Binding::Workspace => return None,
        Binding::DefaultModel | Binding::Purpose(_) => {
            json!({"provider":{"type":"string"},"model":{"type":"string"}})
        }
        Binding::Providers => providers::input_schema(),
        Binding::Vad => speech::vad_input(),
        Binding::Stt => return speech::stt_input(saved),
        Binding::Tts => return speech::tts_input(saved),
        Binding::Acp => acp::input_schema(),
        Binding::AcpFallbacks => acp::fallback_input(),
        Binding::Limits => limits::input_schema(),
    })
}

fn access(bound: Binding, saved: &OrchestratorConfig) -> &'static str {
    let writable = match bound {
        Binding::Workspace => false,
        Binding::Stt => saved
            .speech
            .as_ref()
            .and_then(|speech| speech.stt.as_ref())
            .is_some(),
        Binding::Tts => saved
            .speech
            .as_ref()
            .and_then(|speech| speech.tts.as_ref())
            .is_some(),
        Binding::Acp => saved.acp.is_some(),
        Binding::AcpFallbacks => !saved.acp_fallbacks.is_empty(),
        Binding::DefaultModel
        | Binding::Purpose(_)
        | Binding::Providers
        | Binding::Vad
        | Binding::Limits => true,
    };
    if writable { "write" } else { "read" }
}

fn read_only_fields(bound: Binding, saved: &OrchestratorConfig) -> Option<Vec<&'static str>> {
    let fields: &[&str] = match bound {
        Binding::Providers => &["base_url", "api_key"],
        Binding::Stt => speech::read_only_stt(saved),
        Binding::Tts => &["provider", "endpoint", "api_key"],
        Binding::Acp | Binding::AcpFallbacks => &["command", "args"],
        _ => return None,
    };
    Some(fields.to_vec())
}

fn section_differs(saved: &OrchestratorConfig, live: &OrchestratorConfig, bound: Binding) -> bool {
    match bound {
        Binding::Workspace => saved.workspace != live.workspace,
        Binding::DefaultModel | Binding::Purpose(_) | Binding::Providers => {
            saved.models != live.models
        }
        _ => snapshot(saved, bound) != snapshot(live, bound),
    }
}

fn snapshot(config: &OrchestratorConfig, bound: Binding) -> Value {
    match bound {
        Binding::Workspace => json!(config.workspace),
        Binding::DefaultModel | Binding::Purpose(_) | Binding::Providers => json!(config.models),
        Binding::Vad => json!(config.speech.as_ref().map(|speech| &speech.vad)),
        Binding::Stt => json!(
            config
                .speech
                .as_ref()
                .and_then(|speech| speech.stt.as_ref())
        ),
        Binding::Tts => json!(
            config
                .speech
                .as_ref()
                .and_then(|speech| speech.tts.as_ref())
        ),
        Binding::Acp => json!(config.acp),
        Binding::AcpFallbacks => json!(config.acp_fallbacks),
        Binding::Limits => json!(config.limits),
    }
}

fn stored_value(bound: Binding, saved: &OrchestratorConfig) -> Result<Value> {
    Ok(match bound {
        Binding::Workspace => json!(saved.workspace),
        Binding::DefaultModel => saved
            .models
            .default
            .as_ref()
            .map(model_json)
            .unwrap_or(Value::Null),
        Binding::Purpose(purpose) => saved
            .models
            .selected(purpose)
            .map(model_json)
            .unwrap_or(Value::Null),
        Binding::Providers => return Ok(providers::view(&saved.models, None)?.0),
        Binding::Vad => speech::vad_view(saved),
        Binding::Stt => speech::stt_view(saved),
        Binding::Tts => speech::tts_view(saved),
        Binding::Acp => acp::view(saved),
        Binding::AcpFallbacks => acp::fallbacks_view(saved),
        Binding::Limits => json!(saved.limits),
    })
}

fn edit_name(rule: &Rule) -> &'static str {
    match rule {
        Rule::Text { .. } => "text",
        Rule::Number { .. } => "number",
        Rule::Boolean => "boolean",
        Rule::Models { .. } => "select",
        Rule::Readonly => "readonly",
        Rule::Document => "document",
    }
}

fn visible_options(
    models: &ModelsConfig,
    allowed: Option<&[ModelReference]>,
) -> (Vec<Value>, bool) {
    let mut options = Vec::new();
    let mut bytes = 0usize;
    let mut seen = 0usize;
    for provider in &models.providers {
        for model in &provider.models {
            if allowed.is_some_and(|allowed| {
                !allowed
                    .iter()
                    .any(|item| item.provider == provider.id && item.model == model.id)
            }) {
                continue;
            }
            seen += 1;
            if seen > MAX_OPTIONS {
                return (options, true);
            }
            let value = json!({"provider": provider.id, "model": model.id});
            let size = value.to_string().len();
            if bytes.saturating_add(size) > MAX_OPTION_BYTES {
                return (options, true);
            }
            bytes += size;
            options.push(value);
        }
    }
    (options, false)
}

fn mutate(
    next: &mut OrchestratorConfig,
    bound: Binding,
    rule: &Rule,
    value: &Value,
) -> Result<Value> {
    match bound {
        Binding::Workspace => Err(settings(WORKSPACE_MESSAGE)),
        Binding::DefaultModel => apply_selection(next, None, rule, value),
        Binding::Purpose(purpose) => apply_selection(next, Some(purpose), rule, value),
        Binding::Providers => providers::apply(next, value),
        Binding::Vad => speech::apply_vad(next, value),
        Binding::Stt => speech::apply_stt(next, value),
        Binding::Tts => speech::apply_tts(next, value),
        Binding::Acp => acp::apply(next, value),
        Binding::AcpFallbacks => acp::apply_fallback(next, value),
        Binding::Limits => limits::apply(next, value),
    }
}

fn apply_selection(
    next: &mut OrchestratorConfig,
    purpose: Option<&str>,
    rule: &Rule,
    value: &Value,
) -> Result<Value> {
    let Rule::Models { allowed } = rule else {
        return Err(rejected());
    };
    if value.is_null() {
        if let Some(allowed) = allowed {
            let fallback = match purpose {
                Some(_) => next.models.default.clone(),
                None => None,
            };
            if fallback
                .as_ref()
                .is_none_or(|reference| !allowed.contains(reference))
            {
                return Err(rejected());
            }
        }
        match purpose {
            Some(purpose) => {
                next.models.overrides.remove(purpose);
            }
            None => next.models.default = None,
        }
        return Ok(Value::Null);
    }
    let stored = checked_value(rule, &next.models, value)?;
    let reference: ModelReference = parse_value(&stored)?;
    match purpose {
        Some(purpose) => {
            next.models
                .overrides
                .insert(purpose.to_owned(), reference.clone());
        }
        None => next.models.default = Some(reference.clone()),
    }
    Ok(model_json(&reference))
}

pub(super) fn json_len(value: &impl serde::Serialize) -> usize {
    serde_json::to_string(value)
        .map(|text| text.len())
        .unwrap_or(usize::MAX)
}

fn checked_value(rule: &Rule, models: &ModelsConfig, value: &Value) -> Result<Value> {
    match rule {
        Rule::Text { max_length } => text_value(*max_length, value),
        Rule::Number { minimum, maximum } => number_value(*minimum, *maximum, value),
        Rule::Boolean => boolean_value(value),
        Rule::Models { allowed } => {
            let reference = model_reference(models, allowed.as_deref(), value)?;
            Ok(model_json(&reference))
        }
        Rule::Readonly | Rule::Document => Err(rejected()),
    }
}

fn text_value(max_length: Option<usize>, value: &Value) -> Result<Value> {
    let text = value
        .as_str()
        .filter(|text| !text.contains('\0'))
        .ok_or_else(rejected)?;
    if text.len() > MAX_TEXT || max_length.is_some_and(|limit| text.chars().count() > limit) {
        return Err(rejected());
    }
    Ok(json!(text))
}

fn number_value(minimum: Option<i64>, maximum: Option<i64>, value: &Value) -> Result<Value> {
    let number = value.as_i64().ok_or_else(rejected)?;
    if minimum.is_some_and(|minimum| number < minimum)
        || maximum.is_some_and(|maximum| number > maximum)
    {
        return Err(rejected());
    }
    Ok(json!(number))
}

fn boolean_value(value: &Value) -> Result<Value> {
    value
        .as_bool()
        .map(|value| json!(value))
        .ok_or_else(rejected)
}

fn model_reference(
    models: &ModelsConfig,
    allowed: Option<&[ModelReference]>,
    value: &Value,
) -> Result<ModelReference> {
    let reference: ModelReference = parse_value(value)?;
    let permitted = allowed.is_none_or(|allowed| allowed.contains(&reference));
    if permitted && models.resolve(&reference).is_some() {
        Ok(reference)
    } else {
        Err(rejected())
    }
}

fn model_json(reference: &ModelReference) -> Value {
    json!({"provider": reference.provider, "model": reference.model})
}

pub(super) fn parse_value<T: for<'de> Deserialize<'de>>(value: &Value) -> Result<T> {
    serde_json::from_value(value.clone()).map_err(|_| rejected())
}

pub(super) fn object_fields(value: &Value) -> Result<&Map<String, Value>> {
    value
        .as_object()
        .filter(|fields| !fields.is_empty())
        .ok_or_else(rejected)
}

pub(super) fn text_field(value: &Value) -> Result<String> {
    value
        .as_str()
        .filter(|text| present(text))
        .map(str::to_owned)
        .ok_or_else(rejected)
}

pub(super) fn optional_text(value: &Value) -> Result<Option<String>> {
    match value {
        Value::Null => Ok(None),
        Value::String(text) if present(text) => Ok(Some(text.clone())),
        _ => Err(rejected()),
    }
}

pub(super) fn path_field(value: &Value) -> Result<PathBuf> {
    Ok(PathBuf::from(text_field(value)?))
}

pub(super) fn f64_field(value: &Value) -> Result<f64> {
    value
        .as_f64()
        .filter(|number| number.is_finite())
        .ok_or_else(rejected)
}

pub(super) fn bool_field(value: &Value) -> Result<bool> {
    value.as_bool().ok_or_else(rejected)
}

pub(super) fn u64_field(value: &Value) -> Result<u64> {
    value.as_u64().ok_or_else(rejected)
}

pub(super) fn usize_field(value: &Value) -> Result<usize> {
    usize::try_from(u64_field(value)?).map_err(|_| rejected())
}

pub(super) fn u32_field(value: &Value) -> Result<u32> {
    u32::try_from(u64_field(value)?).map_err(|_| rejected())
}

fn clip(text: &str, max: usize) -> String {
    if text.len() <= max {
        return text.to_owned();
    }
    let mut end = max;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    text[..end].to_owned()
}

fn unavailable() -> Error {
    Error::new("invalid_tool", "config item is unavailable")
}

fn rejected() -> Error {
    Error::new("invalid_tool", "config value is not allowed")
}

pub(super) fn settings(message: &'static str) -> Error {
    Error::new("settings_required", message)
}

#[cfg(test)]
mod tests;
