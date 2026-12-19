use super::column;
use crate::{
    Error, Result,
    configuration::application::{
        ModelConfig, ModelProtocol, ModelReference, ModelsConfig, ProviderConfig,
    },
};
use rusqlite::{Connection, params};
use std::collections::HashMap;

pub(super) fn write(db: &Connection, config: &ModelsConfig) -> Result<()> {
    let mut providers = db.prepare(
        "INSERT INTO configuration_providers(id,position,name,base_url,protocol,api_key,connect_timeout_ms,version)
        VALUES(?1,?2,?3,?4,?5,?6,?7,?8)",
    ).map_err(|_| Error::storage())?;
    let mut models = db.prepare(
        "INSERT INTO configuration_models(provider_id,id,position,max_tokens_field,supports_reasoning_effort,
        supports_reasoning,supports_adaptive_thinking,supports_thinking_budget)
        VALUES(?1,?2,?3,?4,?5,?6,?7,?8)",
    ).map_err(|_| Error::storage())?;
    for (position, provider) in config.providers.iter().enumerate() {
        let protocol = match provider.protocol {
            ModelProtocol::OpenaiCompatible => "openai_compatible",
            ModelProtocol::OpenaiResponses => "openai_responses",
            ModelProtocol::Anthropic => "anthropic",
        };
        providers
            .execute(params![
                provider.id,
                position,
                provider.name,
                provider.base_url,
                protocol,
                provider.api_key,
                provider.connect_timeout_ms,
                provider.version,
            ])
            .map_err(|_| Error::storage())?;
        for (position, model) in provider.models.iter().enumerate() {
            models
                .execute(params![
                    provider.id,
                    model.id,
                    position,
                    model.max_tokens_field,
                    model.supports_reasoning_effort,
                    model.supports_reasoning,
                    model.supports_adaptive_thinking,
                    model.supports_thinking_budget,
                ])
                .map_err(|_| Error::storage())?;
        }
    }
    let mut selections = db
        .prepare("INSERT INTO configuration_model_selections(purpose,provider_id,model_id) VALUES(?1,?2,?3)")
        .map_err(|_| Error::storage())?;
    if let Some(reference) = &config.default {
        selections
            .execute(params!["default", reference.provider, reference.model])
            .map_err(|_| Error::storage())?;
    }
    for (purpose, reference) in &config.overrides {
        selections
            .execute(params![purpose, reference.provider, reference.model])
            .map_err(|_| Error::storage())?;
    }
    Ok(())
}

pub(super) fn read(db: &Connection) -> Result<ModelsConfig> {
    let mut config = ModelsConfig::default();
    let mut provider_indices = HashMap::new();
    let mut statement = db
        .prepare("SELECT * FROM configuration_providers ORDER BY position")
        .map_err(|_| Error::storage())?;
    let mut rows = statement.query([]).map_err(|_| Error::storage())?;
    while let Some(row) = rows.next().map_err(|_| Error::storage())? {
        let id: String = column(row, "id")?;
        provider_indices.insert(id.clone(), config.providers.len());
        config.providers.push(ProviderConfig {
            id,
            name: column(row, "name")?,
            base_url: column(row, "base_url")?,
            protocol: match column::<String>(row, "protocol")?.as_str() {
                "openai_compatible" => ModelProtocol::OpenaiCompatible,
                "openai_responses" => ModelProtocol::OpenaiResponses,
                "anthropic" => ModelProtocol::Anthropic,
                _ => return Err(Error::config()),
            },
            api_key: column(row, "api_key")?,
            connect_timeout_ms: column(row, "connect_timeout_ms")?,
            version: column(row, "version")?,
            models: Vec::new(),
        });
    }
    let mut statement = db
        .prepare("SELECT * FROM configuration_models ORDER BY provider_id,position")
        .map_err(|_| Error::storage())?;
    let mut rows = statement.query([]).map_err(|_| Error::storage())?;
    while let Some(row) = rows.next().map_err(|_| Error::storage())? {
        let provider: String = column(row, "provider_id")?;
        let index = provider_indices.get(&provider).ok_or_else(Error::config)?;
        config.providers[*index].models.push(ModelConfig {
            id: column(row, "id")?,
            max_tokens_field: column(row, "max_tokens_field")?,
            supports_reasoning_effort: column(row, "supports_reasoning_effort")?,
            supports_reasoning: column(row, "supports_reasoning")?,
            supports_adaptive_thinking: column(row, "supports_adaptive_thinking")?,
            supports_thinking_budget: column(row, "supports_thinking_budget")?,
        });
    }
    let mut statement = db
        .prepare("SELECT purpose,provider_id,model_id FROM configuration_model_selections")
        .map_err(|_| Error::storage())?;
    let mut rows = statement.query([]).map_err(|_| Error::storage())?;
    while let Some(row) = rows.next().map_err(|_| Error::storage())? {
        let purpose: String = column(row, "purpose")?;
        let reference = ModelReference {
            provider: column(row, "provider_id")?,
            model: column(row, "model_id")?,
        };
        if purpose == "default" {
            config.default = Some(reference);
        } else {
            config.overrides.insert(purpose, reference);
        }
    }
    Ok(config)
}
