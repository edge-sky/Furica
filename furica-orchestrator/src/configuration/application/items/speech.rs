//! Partial speech updates. Provider, endpoint and key stay on the stored variant.
use super::super::{SpeechConfig, SttConfig, TtsConfig};
use super::redact::{redact_text, secret_values};
use super::{
    STRUCTURE_MESSAGE, f64_field, object_fields, path_field, rejected, settings, text_field,
    u64_field,
};
use crate::Result;
use serde_json::{Value, json};

pub(super) fn vad_input() -> Value {
    json!({
        "speech_threshold": {"type":"number","exclusiveMinimum":0,"exclusiveMaximum":1},
        "silence_threshold": {"type":"number","exclusiveMinimum":0},
        "min_speech_ms": {"type":"integer","minimum":1,"maximum":1000},
        "min_silence_ms": {"type":"integer","minimum":1,"maximum":5000}
    })
}

pub(super) fn stt_input(config: &super::super::OrchestratorConfig) -> Option<Value> {
    match config
        .speech
        .as_ref()
        .and_then(|speech| speech.stt.as_ref())
    {
        Some(SttConfig::Sensevoice { .. }) => Some(json!({
            "model_path": {"type":"string"},
            "tokens_path": {"type":"string"}
        })),
        Some(SttConfig::Aliyun { .. }) => Some(json!({"model": {"type":"string"}})),
        Some(SttConfig::Volcengine { .. }) => Some(json!({
            "model": {"type":"string"},
            "resource_id": {"type":"string"}
        })),
        None => None,
    }
}

pub(super) fn tts_input(config: &super::super::OrchestratorConfig) -> Option<Value> {
    match config
        .speech
        .as_ref()
        .and_then(|speech| speech.tts.as_ref())
    {
        Some(TtsConfig::Aliyun { .. }) => Some(json!({
            "model": {"type":"string"},
            "voice": {"type":"string"}
        })),
        Some(TtsConfig::Volcengine { .. }) => Some(json!({
            "model": {"type":"string"},
            "voice": {"type":"string"},
            "resource_id": {"type":"string"}
        })),
        None => None,
    }
}

pub(super) fn vad_view(config: &super::super::OrchestratorConfig) -> Value {
    json!(
        config
            .speech
            .as_ref()
            .map(|speech| speech.vad.clone())
            .unwrap_or_default()
    )
}

pub(super) fn stt_view(config: &super::super::OrchestratorConfig) -> Value {
    config
        .speech
        .as_ref()
        .and_then(|speech| speech.stt.as_ref())
        .map(|stt| stt_public(stt, &secret_values(config)))
        .unwrap_or(Value::Null)
}

pub(super) fn tts_view(config: &super::super::OrchestratorConfig) -> Value {
    config
        .speech
        .as_ref()
        .and_then(|speech| speech.tts.as_ref())
        .map(|tts| tts_public(tts, &secret_values(config)))
        .unwrap_or(Value::Null)
}

pub(super) fn apply_vad(
    next: &mut super::super::OrchestratorConfig,
    value: &Value,
) -> Result<Value> {
    let fields = object_fields(value)?;
    let mut vad = next
        .speech
        .as_ref()
        .map(|speech| speech.vad.clone())
        .unwrap_or_default();
    for (key, child) in fields {
        match key.as_str() {
            "speech_threshold" => vad.speech_threshold = f64_field(child)?,
            "silence_threshold" => vad.silence_threshold = f64_field(child)?,
            "min_speech_ms" => vad.min_speech_ms = u64_field(child)?,
            "min_silence_ms" => vad.min_silence_ms = u64_field(child)?,
            _ => return Err(rejected()),
        }
    }
    if let Some(speech) = next.speech.as_mut() {
        speech.vad = vad.clone();
    } else {
        next.speech = Some(SpeechConfig {
            stt: None,
            tts: None,
            vad: vad.clone(),
        });
    }
    Ok(json!(vad))
}

pub(super) fn apply_stt(
    next: &mut super::super::OrchestratorConfig,
    value: &Value,
) -> Result<Value> {
    if value.is_null() {
        return Err(settings(STRUCTURE_MESSAGE));
    }
    let fields = object_fields(value)?;
    if fields.contains_key("provider") {
        return Err(settings(STRUCTURE_MESSAGE));
    }
    let secrets = secret_values(next);
    let Some(speech) = next.speech.as_mut() else {
        return Err(settings(STRUCTURE_MESSAGE));
    };
    let Some(stored) = speech.stt.clone() else {
        return Err(settings(STRUCTURE_MESSAGE));
    };
    let merged = patch_stt(stored, fields)?;
    let public = stt_public(&merged, &secrets);
    speech.stt = Some(merged);
    Ok(public)
}

pub(super) fn apply_tts(
    next: &mut super::super::OrchestratorConfig,
    value: &Value,
) -> Result<Value> {
    if value.is_null() {
        return Err(settings(STRUCTURE_MESSAGE));
    }
    let fields = object_fields(value)?;
    if fields.contains_key("provider") {
        return Err(settings(STRUCTURE_MESSAGE));
    }
    let secrets = secret_values(next);
    let Some(speech) = next.speech.as_mut() else {
        return Err(settings(STRUCTURE_MESSAGE));
    };
    let Some(stored) = speech.tts.clone() else {
        return Err(settings(STRUCTURE_MESSAGE));
    };
    let merged = patch_tts(stored, fields)?;
    let public = tts_public(&merged, &secrets);
    speech.tts = Some(merged);
    Ok(public)
}

fn patch_stt(mut stored: SttConfig, fields: &serde_json::Map<String, Value>) -> Result<SttConfig> {
    for (key, child) in fields {
        match (&mut stored, key.as_str()) {
            (SttConfig::Sensevoice { model_path, .. }, "model_path") => {
                *model_path = path_field(child)?;
            }
            (SttConfig::Sensevoice { tokens_path, .. }, "tokens_path") => {
                *tokens_path = path_field(child)?;
            }
            (SttConfig::Aliyun { model, .. } | SttConfig::Volcengine { model, .. }, "model") => {
                *model = text_field(child)?;
            }
            (SttConfig::Volcengine { resource_id, .. }, "resource_id") => {
                *resource_id = text_field(child)?;
            }
            _ => return Err(rejected()),
        }
    }
    Ok(stored)
}

fn patch_tts(mut stored: TtsConfig, fields: &serde_json::Map<String, Value>) -> Result<TtsConfig> {
    for (key, child) in fields {
        match (&mut stored, key.as_str()) {
            (TtsConfig::Aliyun { model, .. } | TtsConfig::Volcengine { model, .. }, "model") => {
                *model = text_field(child)?
            }
            (TtsConfig::Aliyun { voice, .. } | TtsConfig::Volcengine { voice, .. }, "voice") => {
                *voice = text_field(child)?
            }
            (TtsConfig::Volcengine { resource_id, .. }, "resource_id") => {
                *resource_id = text_field(child)?;
            }
            _ => return Err(rejected()),
        }
    }
    Ok(stored)
}

fn stt_public(stt: &SttConfig, secrets: &[String]) -> Value {
    match stt {
        SttConfig::Sensevoice {
            model_path,
            tokens_path,
        } => json!({
            "provider": "sensevoice",
            "model_path": model_path.display().to_string(),
            "tokens_path": tokens_path.display().to_string(),
        }),
        SttConfig::Aliyun {
            endpoint,
            model,
            api_key,
        } => json!({
            "provider": "aliyun",
            "endpoint": redact_text(endpoint, secrets),
            "model": model,
            "api_key": {"configured": !api_key.is_empty()},
        }),
        SttConfig::Volcengine {
            endpoint,
            model,
            api_key,
            resource_id,
        } => json!({
            "provider": "volcengine",
            "endpoint": redact_text(endpoint, secrets),
            "model": model,
            "resource_id": resource_id,
            "api_key": {"configured": !api_key.is_empty()},
        }),
    }
}

fn tts_public(tts: &TtsConfig, secrets: &[String]) -> Value {
    match tts {
        TtsConfig::Aliyun {
            endpoint,
            model,
            voice,
            api_key,
        } => json!({
            "provider": "aliyun",
            "endpoint": redact_text(endpoint, secrets),
            "model": model,
            "voice": voice,
            "api_key": {"configured": !api_key.is_empty()},
        }),
        TtsConfig::Volcengine {
            endpoint,
            model,
            voice,
            api_key,
            resource_id,
        } => json!({
            "provider": "volcengine",
            "endpoint": redact_text(endpoint, secrets),
            "model": model,
            "voice": voice,
            "resource_id": resource_id,
            "api_key": {"configured": !api_key.is_empty()},
        }),
    }
}

pub(super) fn read_only_stt(config: &super::super::OrchestratorConfig) -> &'static [&'static str] {
    match config
        .speech
        .as_ref()
        .and_then(|speech| speech.stt.as_ref())
    {
        Some(SttConfig::Sensevoice { .. }) => &["provider"],
        _ => &["provider", "endpoint", "api_key"],
    }
}
