//! Redaction for addresses, arguments and short credentials that only appear in context.
use super::super::{OrchestratorConfig, SttConfig, TtsConfig};
use super::{ADDRESS_MESSAGE, Forbidden, SECRET_MESSAGE, settings};
use crate::Result;
use serde_json::{Value, json};

pub(super) fn provider_secrets(models: &super::super::ModelsConfig) -> Vec<String> {
    let mut secrets = Vec::new();
    for provider in &models.providers {
        push_secret(&mut secrets, &provider.api_key);
    }
    secrets
}

pub(crate) fn secret_values(config: &OrchestratorConfig) -> Vec<String> {
    let mut secrets = provider_secrets(&config.models);
    let Some(speech) = &config.speech else {
        return secrets;
    };
    if let Some(SttConfig::Aliyun { api_key, .. } | SttConfig::Volcengine { api_key, .. }) =
        speech.stt.as_ref()
    {
        push_secret(&mut secrets, api_key);
    }
    if let Some(TtsConfig::Aliyun { api_key, .. } | TtsConfig::Volcengine { api_key, .. }) =
        speech.tts.as_ref()
    {
        push_secret(&mut secrets, api_key);
    }
    secrets
}

fn push_secret(secrets: &mut Vec<String>, value: &str) {
    // Short values are not substrings. They are redacted only as a bearer token, flag or query parameter.
    if value.len() >= 8 && secrets.iter().all(|secret| secret != value) {
        secrets.push(value.to_owned());
    }
}

pub(super) fn redact_args(args: &[String], secrets: &[String]) -> Vec<Value> {
    let mut redacted = Vec::with_capacity(args.len());
    let mut hide_next = false;
    for arg in args {
        if hide_next {
            redacted.push(json!("[redacted]"));
            hide_next = false;
            continue;
        }
        if secret_flag(arg) {
            redacted.push(json!(arg));
            hide_next = true;
            continue;
        }
        if inline_secret(arg) {
            redacted.push(json!("[redacted]"));
            continue;
        }
        redacted.push(json!(redact_text(arg, secrets)));
    }
    redacted
}

/// Persisted tool arguments use the same argument redaction as a configuration read.
pub(crate) fn redact_json_args(value: &Value) -> Option<Value> {
    let items = value.as_array()?;
    if items.iter().any(|item| !item.is_string()) {
        return None;
    }
    let args = items
        .iter()
        .filter_map(Value::as_str)
        .map(str::to_owned)
        .collect::<Vec<_>>();
    Some(Value::Array(redact_args(&args, &[])))
}

pub(crate) fn redact_text(text: &str, secrets: &[String]) -> String {
    let mut redacted = text.to_owned();
    for secret in secrets {
        if secret.len() >= 8 && redacted.contains(secret) {
            redacted = redacted.replace(secret, "[redacted]");
        }
    }
    redact_bearer(&redact_query(&redact_inline_flags(&redacted)))
}

fn secret_flag(arg: &str) -> bool {
    matches!(
        arg.to_ascii_lowercase().as_str(),
        "--api-key"
            | "--api_key"
            | "--apikey"
            | "--token"
            | "--secret"
            | "--password"
            | "--authorization"
            | "--access-token"
            | "--access_token"
    )
}

fn inline_secret(arg: &str) -> bool {
    let lower = arg.to_ascii_lowercase();
    [
        "api_key=",
        "api-key=",
        "apikey=",
        "token=",
        "secret=",
        "password=",
        "authorization=",
        "access_token=",
        "access-token=",
    ]
    .iter()
    .any(|marker| lower.contains(marker))
}

fn redact_inline_flags(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    let mut hide_next = false;
    while !rest.is_empty() {
        let whitespace = rest
            .find(|ch: char| !ch.is_whitespace())
            .unwrap_or(rest.len());
        out.push_str(&rest[..whitespace]);
        rest = &rest[whitespace..];
        if rest.is_empty() {
            break;
        }
        let token_end = rest.find(char::is_whitespace).unwrap_or(rest.len());
        let token = &rest[..token_end];
        if hide_next {
            out.push_str("[redacted]");
            hide_next = false;
        } else {
            out.push_str(token);
            hide_next = secret_flag(token);
        }
        rest = &rest[token_end..];
    }
    out
}

fn redact_query(text: &str) -> String {
    let Some((head, rest)) = text.split_once('?') else {
        return text.to_owned();
    };
    let (query, fragment) = rest
        .split_once('#')
        .map(|(query, fragment)| (query, Some(fragment)))
        .unwrap_or((rest, None));
    let params = query
        .split('&')
        .map(|param| match param.split_once('=') {
            Some((name, _)) if credential_param(name) => format!("{name}=[redacted]"),
            _ => param.to_owned(),
        })
        .collect::<Vec<_>>()
        .join("&");
    match fragment {
        Some(fragment) => format!("{head}?{params}#{fragment}"),
        None => format!("{head}?{params}"),
    }
}

fn credential_param(name: &str) -> bool {
    let normalized = normalize_key(name);
    matches!(
        normalized.as_str(),
        "key"
            | "apikey"
            | "token"
            | "secret"
            | "password"
            | "authorization"
            | "accesstoken"
            | "refreshtoken"
    )
}

fn redact_bearer(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut index = 0;
    while index < bytes.len() {
        let Some(relative) = bytes[index..]
            .windows(7)
            .position(|window| window.eq_ignore_ascii_case(b"bearer "))
        else {
            out.push_str(&text[index..]);
            break;
        };
        let start = index + relative;
        let token_start = start + "bearer ".len();
        out.push_str(&text[index..token_start]);
        let rest = &text[token_start..];
        let token_len = rest
            .find(|ch: char| ch.is_whitespace() || matches!(ch, ',' | '"' | '\'' | '&'))
            .unwrap_or(rest.len());
        let token = &rest[..token_len];
        if token.is_empty() || token == "[redacted]" {
            out.push_str(token);
        } else {
            out.push_str("[redacted]");
        }
        index = token_start + token_len;
    }
    out
}

pub(super) fn guard_payload(value: &Value) -> Result<()> {
    match forbidden_key(value) {
        Some(Forbidden::Secret) => Err(settings(SECRET_MESSAGE)),
        Some(Forbidden::Address) => Err(settings(ADDRESS_MESSAGE)),
        None => Ok(()),
    }
}

fn forbidden_key(value: &Value) -> Option<Forbidden> {
    match value {
        Value::Object(map) => {
            let mut found = None;
            for (key, child) in map {
                if let Some(kind) = forbidden_name(key) {
                    if kind == Forbidden::Secret {
                        return Some(kind);
                    }
                    found = Some(kind);
                }
                if let Some(kind) = forbidden_key(child) {
                    if kind == Forbidden::Secret {
                        return Some(kind);
                    }
                    found = Some(kind);
                }
            }
            found
        }
        Value::Array(items) => {
            let mut found = None;
            for item in items {
                if let Some(kind) = forbidden_key(item) {
                    if kind == Forbidden::Secret {
                        return Some(kind);
                    }
                    found = Some(kind);
                }
            }
            found
        }
        _ => None,
    }
}

fn forbidden_name(key: &str) -> Option<Forbidden> {
    match normalize_key(key).as_str() {
        "apikey" | "token" | "secret" | "password" | "authorization" | "accesstoken"
        | "refreshtoken" => Some(Forbidden::Secret),
        "baseurl" | "endpoint" | "command" | "args" | "workspace" => Some(Forbidden::Address),
        _ => None,
    }
}

fn normalize_key(key: &str) -> String {
    key.chars()
        .filter(|ch| *ch != '-' && *ch != '_')
        .flat_map(|ch| ch.to_lowercase())
        .collect()
}
