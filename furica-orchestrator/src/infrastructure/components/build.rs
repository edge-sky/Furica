use super::Components;
use crate::{
    Error, Result,
    configuration::application::{
        ModelProtocol, ModelReference, ModelsConfig, OrchestratorConfig, SttConfig, TtsConfig,
    },
};
use furica_adapters::{
    acp, aliyun,
    text_model::{anthropic, openai_compatible, openai_responses},
    volcengine,
};
use furica_executor::{stt::Stt, text_model::TextModel, tts::Tts};
use std::{collections::HashMap, path::Path, sync::Arc, time::Duration};

/// Read external inputs on every application, including an explicit same-config reload.
pub async fn load(config: &OrchestratorConfig, data_dir: &Path) -> Result<Components> {
    config.validate()?;
    let instructions = load_instructions(config, data_dir).await?;
    assemble(config, instructions).await
}

pub(crate) async fn load_instructions(
    config: &OrchestratorConfig,
    data_dir: &Path,
) -> Result<String> {
    if !config.models.enabled() {
        return Ok(String::new());
    }
    let directory = data_dir.to_owned();
    let workspace = config.workspace.clone();
    let max_bytes = config.limits.max_context_bytes;
    tokio::task::spawn_blocking(move || {
        crate::infrastructure::prompts::load_system(&directory, &workspace, max_bytes)
    })
    .await
    .map_err(|_| Error::config())?
    .map_err(|error| error.with_field("models"))
}

pub(crate) fn build_models(
    config: &ModelsConfig,
) -> Result<HashMap<ModelReference, Arc<dyn TextModel>>> {
    let mut models = HashMap::new();
    for reference in config.default.iter().chain(config.overrides.values()) {
        if models.contains_key(reference) {
            continue;
        }
        let (provider, model) = config.resolve(reference).ok_or_else(Error::config)?;
        let field = format!(
            "models.providers[{}]",
            config
                .providers
                .iter()
                .position(|p| p.id == provider.id)
                .unwrap()
        );
        let key = provider.api_key.clone();
        let endpoint = provider.endpoint();
        let timeout = Duration::from_millis(provider.connect_timeout_ms);
        let instance: Arc<dyn TextModel> = match provider.protocol {
            ModelProtocol::OpenaiCompatible => {
                let mut c = openai_compatible::Config::new(
                    endpoint,
                    key,
                    model.id.clone(),
                    provider.id.clone(),
                );
                c.connect_timeout = timeout;
                c.max_tokens_field = model.max_tokens_field.clone();
                c.supports_reasoning_effort = model.supports_reasoning_effort;
                Arc::new(
                    openai_compatible::OpenAiCompatible::new(c)
                        .map_err(|error| Error::from(error).with_field(&field))?,
                )
            }
            ModelProtocol::OpenaiResponses => {
                let mut c = openai_responses::Config::new(
                    endpoint,
                    key,
                    model.id.clone(),
                    provider.id.clone(),
                );
                c.connect_timeout = timeout;
                c.supports_reasoning = model.supports_reasoning;
                Arc::new(
                    openai_responses::OpenAiResponses::new(c)
                        .map_err(|error| Error::from(error).with_field(&field))?,
                )
            }
            ModelProtocol::Anthropic => {
                let mut c =
                    anthropic::Config::new(endpoint, key, model.id.clone(), provider.id.clone());
                c.connect_timeout = timeout;
                c.version = provider.version.clone();
                c.supports_adaptive_thinking = model.supports_adaptive_thinking;
                c.supports_thinking_budget = model.supports_thinking_budget;
                Arc::new(
                    anthropic::Anthropic::new(c)
                        .map_err(|error| Error::from(error).with_field(&field))?,
                )
            }
        };
        models.insert(reference.clone(), instance);
    }
    Ok(models)
}

pub async fn assemble(config: &OrchestratorConfig, instructions: String) -> Result<Components> {
    config.validate()?;
    let models = build_models(&config.models)?;
    let model = config
        .models
        .default
        .as_ref()
        .and_then(|r| models.get(r))
        .cloned();
    let mut agents = Vec::new();
    if let Some(c) = &config.acp {
        let process = |c: &crate::configuration::application::AcpConfig| {
            let mut execution = acp::AcpConfig::new(c.command.clone());
            execution.agent_id = c.agent_id.clone();
            execution.args = c.args.clone();
            execution.auth_method = c.auth_method.clone();
            execution.handshake_timeout = Duration::from_millis(c.handshake_timeout_ms);
            execution.run_timeout = Duration::from_millis(c.run_timeout_ms);
            execution.cancel_timeout = Duration::from_millis(c.cancel_timeout_ms);
            execution.idle_timeout = Duration::from_millis(c.idle_timeout_ms);
            execution
        };
        let executor = Arc::new(
            acp::AcpExecutor::in_workspace(
                process(c),
                config.acp_fallbacks.iter().map(process).collect(),
                config.workspace.clone(),
            )
            .map_err(|error| Error::from(error).with_field("acp"))?,
        );
        agents.push(furica_executor::conversation::AgentBinding {
            id: c.agent_id.clone(),
            description: "Configured coding agent".into(),
            executor,
            workspaces: vec![furica_executor::conversation::WorkspaceOption {
                id: "default".into(),
                description: "Configured agent workspace".into(),
                path: config.workspace.clone(),
            }],
        });
    }
    let stt: Option<Arc<dyn Stt>> =
        if let Some(stt) = config.speech.as_ref().and_then(|s| s.stt.as_ref()) {
            Some(match stt {
                SttConfig::Sensevoice {
                    model_path,
                    tokens_path,
                } => {
                    let model = model_path.clone();
                    let tokens = tokens_path.clone();
                    Arc::new(
                        tokio::task::spawn_blocking(move || {
                            furica_local::asr::SenseVoiceStt::from_files(model, tokens)
                        })
                        .await
                        .map_err(|_| Error::config().with_field("speech.stt"))?
                        .map_err(|error| Error::from(error).with_field("speech.stt"))?,
                    )
                }
                SttConfig::Aliyun {
                    endpoint,
                    model,
                    api_key,
                } => Arc::new(
                    aliyun::AliyunStt::new(aliyun::SttConfig {
                        endpoint: endpoint.clone(),
                        model: model.clone(),
                        api_key: api_key.clone(),
                    })
                    .map_err(|error| Error::from(error).with_field("speech.stt"))?,
                ),
                SttConfig::Volcengine {
                    endpoint,
                    model,
                    api_key,
                    resource_id,
                } => Arc::new(
                    volcengine::VolcengineStt::new(volcengine::SttConfig {
                        endpoint: endpoint.clone(),
                        model: model.clone(),
                        api_key: api_key.clone(),
                        resource_id: resource_id.clone(),
                    })
                    .map_err(|error| Error::from(error).with_field("speech.stt"))?,
                ),
            })
        } else {
            None
        };
    let tts: Option<Arc<dyn Tts>> =
        if let Some(tts) = config.speech.as_ref().and_then(|s| s.tts.as_ref()) {
            Some(match tts {
                TtsConfig::Aliyun {
                    endpoint,
                    model,
                    voice,
                    api_key,
                } => Arc::new(
                    aliyun::AliyunTts::new(aliyun::TtsConfig {
                        endpoint: endpoint.clone(),
                        model: model.clone(),
                        voice: voice.clone(),
                        api_key: api_key.clone(),
                        sample_rate: 16000,
                    })
                    .map_err(|error| Error::from(error).with_field("speech.tts"))?,
                ),
                TtsConfig::Volcengine {
                    endpoint,
                    model,
                    voice,
                    api_key,
                    resource_id,
                } => Arc::new(
                    volcengine::VolcengineTts::new(volcengine::TtsConfig {
                        endpoint: endpoint.clone(),
                        model: model.clone(),
                        voice: voice.clone(),
                        api_key: api_key.clone(),
                        sample_rate: 16000,
                        resource_id: resource_id.clone(),
                    })
                    .map_err(|error| Error::from(error).with_field("speech.tts"))?,
                ),
            })
        } else {
            None
        };
    let mut components = Components::new(
        config.clone(),
        config.models.enabled().then_some(instructions),
        model,
        stt,
        tts,
        agents,
    );
    components.models = models;
    if components.voice_available() {
        tokio::task::spawn_blocking(|| furica_local::vad::SileroVad::builtin(Default::default()))
            .await
            .map_err(|_| Error::config())?
            .map_err(|_| {
                Error::new(
                    "invalid_vad_model",
                    "built-in Silero model could not be loaded",
                )
            })?;
    }
    Ok(components)
}
