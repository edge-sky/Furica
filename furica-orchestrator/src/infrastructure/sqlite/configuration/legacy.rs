//! One-time reader for the version 4 JSON key/value configuration.
use crate::{Error, Result, configuration::application::OrchestratorConfig};
use rusqlite::Connection;
use serde_json::{Map, Value};

pub(super) fn read_config(db: &Connection) -> Result<OrchestratorConfig> {
    let mut statement = db
        .prepare("SELECT key,value FROM host_configuration ORDER BY key")
        .map_err(|_| Error::storage())?;
    let rows = statement
        .query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })
        .map_err(|_| Error::storage())?;
    let mut document = Value::Object(Map::new());
    for row in rows {
        let (key, value) = row.map_err(|_| Error::storage())?;
        if matches!(
            key.as_str(),
            "instructions"
                | "speech.vad_model"
                | "limits.connect_timeout_ms"
                | "limits.idle_timeout_ms"
                | "http.listen"
                | "http.token"
                | "http.allowed_origins"
        ) {
            continue;
        }
        let mut path = key.split('.').peekable();
        let mut current = &mut document;
        while let Some(field) = path.next() {
            if field.is_empty() {
                return Err(Error::config());
            }
            let object = current.as_object_mut().ok_or_else(Error::config)?;
            if path.peek().is_none() {
                let value: Value = serde_json::from_str(&value).map_err(|_| Error::config())?;
                if value.is_object() || object.insert(field.into(), value).is_some() {
                    return Err(Error::config());
                }
                break;
            }
            current = object
                .entry(field)
                .or_insert_with(|| Value::Object(Map::new()));
        }
    }
    if let Some(old) = document
        .as_object_mut()
        .and_then(|root| root.remove("model"))
    {
        if document.get("models").is_some() {
            return Err(Error::config());
        }
        if !old.is_null() {
            document["models"] = single_model(old)?;
        }
    }
    let config: OrchestratorConfig =
        serde_json::from_value(document).map_err(|_| Error::config())?;
    config.validate()?;
    Ok(config)
}

// Early v4 builds stored the complete endpoint for one model. Newer builds
// store a provider base URL and select a catalog model for each purpose.
fn single_model(value: Value) -> Result<Value> {
    use crate::configuration::application::ModelProtocol;
    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct LegacyModel {
        protocol: ModelProtocol,
        endpoint: String,
        model: String,
        #[serde(default)]
        isolation_scope: Option<String>,
        api_key: String,
        connect_timeout_ms: u64,
        max_tokens_field: String,
        #[serde(default)]
        supports_reasoning_effort: bool,
    }
    let model: LegacyModel = serde_json::from_value(value).map_err(|_| Error::config())?;
    let suffix = match model.protocol {
        ModelProtocol::OpenaiCompatible => "/chat/completions",
        ModelProtocol::OpenaiResponses => "/responses",
        ModelProtocol::Anthropic => "/messages",
    };
    let base_url = model
        .endpoint
        .trim_end_matches('/')
        .strip_suffix(suffix)
        .ok_or_else(Error::config)?;
    let provider_id = model
        .isolation_scope
        .filter(|id| !id.trim().is_empty())
        .unwrap_or_else(|| "default".into());
    Ok(serde_json::json!({
        "providers":[{"id":provider_id,"name":provider_id,"protocol":model.protocol,"base_url":base_url,"api_key":model.api_key,"connect_timeout_ms":model.connect_timeout_ms,
        "models":[{"id":model.model,"max_tokens_field":model.max_tokens_field,"supports_reasoning_effort":model.supports_reasoning_effort}]}],
        "default":{"provider":provider_id,"model":model.model}
    }))
}
