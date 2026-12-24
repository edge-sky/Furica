//! Configuration-bound capability instances. Business task lifecycle remains in Orchestrator.
mod build;

pub use build::{assemble, load};
pub(crate) use build::{build_models, load_instructions};

use crate::{
    Error, Result,
    configuration::application::{ModelReference, OrchestratorConfig},
};
use furica_executor::{conversation::AgentBinding, stt::Stt, text_model::TextModel, tts::Tts};
use std::{
    collections::HashMap,
    sync::{Arc, RwLock},
    time::Duration,
};
use tokio::sync::Mutex;
use tokio_util::sync::CancellationToken;

pub struct Components {
    pub(crate) config: OrchestratorConfig,
    pub(crate) instructions: Option<String>,
    pub(crate) model: Option<Arc<dyn TextModel>>,
    pub(crate) models: HashMap<ModelReference, Arc<dyn TextModel>>,
    pub(crate) stt: Option<Arc<dyn Stt>>,
    pub(crate) tts: Option<Arc<dyn Tts>>,
    pub(crate) agents: Vec<AgentBinding>,
    pub(crate) global_skills_dir: Option<std::path::PathBuf>,
    pub(crate) attention_idle_delay: Duration,
    pub(crate) cancelled: CancellationToken,
    lifetime: Arc<tokio_util::sync::DropGuard>,
}

impl Components {
    pub fn config(&self) -> &OrchestratorConfig {
        &self.config
    }
    pub fn instructions(&self) -> Option<&str> {
        self.instructions.as_deref()
    }
    pub fn model(&self) -> Option<&dyn TextModel> {
        self.model.as_deref()
    }
    pub fn stt(&self) -> Option<&dyn Stt> {
        self.stt.as_deref()
    }
    pub fn tts(&self) -> Option<&dyn Tts> {
        self.tts.as_deref()
    }
    pub fn agents(&self) -> &[AgentBinding] {
        &self.agents
    }

    /// Supply the models and tools used by Executor tasks.
    pub fn new(
        config: OrchestratorConfig,
        instructions: Option<String>,
        model: Option<Arc<dyn TextModel>>,
        stt: Option<Arc<dyn Stt>>,
        tts: Option<Arc<dyn Tts>>,
        agents: Vec<AgentBinding>,
    ) -> Self {
        let mut models = HashMap::new();
        if let (Some(reference), Some(model)) = (&config.models.default, &model) {
            models.insert(reference.clone(), model.clone());
        }
        let cancelled = CancellationToken::new();
        let lifetime = Arc::new(cancelled.clone().drop_guard());
        Self {
            config,
            instructions,
            model,
            models,
            stt,
            tts,
            agents,
            global_skills_dir: crate::infrastructure::skills::default_global_skills_dir(),
            attention_idle_delay: crate::attention::ATTENTION_IDLE_DELAY,
            cancelled,
            lifetime,
        }
    }

    pub fn with_global_skills_dir(mut self, path: Option<std::path::PathBuf>) -> Self {
        self.global_skills_dir = path;
        self
    }

    pub fn with_attention_idle_delay(mut self, delay: Duration) -> Self {
        self.attention_idle_delay = delay;
        self
    }
    pub fn model_for(&self, purpose: &str) -> Option<Arc<dyn TextModel>> {
        self.config
            .models
            .selected(purpose)
            .and_then(|r| self.models.get(r))
            .cloned()
    }

    pub(crate) fn with_models(
        &self,
        config: OrchestratorConfig,
        instructions: String,
        models: HashMap<ModelReference, Arc<dyn TextModel>>,
    ) -> Self {
        Self {
            model: config
                .models
                .default
                .as_ref()
                .and_then(|r| models.get(r))
                .cloned(),
            instructions: config.models.enabled().then_some(instructions),
            config,
            models,
            stt: self.stt.clone(),
            tts: self.tts.clone(),
            agents: self.agents.clone(),
            global_skills_dir: self.global_skills_dir.clone(),
            attention_idle_delay: self.attention_idle_delay,
            cancelled: self.cancelled.clone(),
            lifetime: self.lifetime.clone(),
        }
    }

    pub fn voice_available(&self) -> bool {
        self.model.is_some() && self.stt.is_some()
    }
    pub(crate) fn validate(&self) -> Result<()> {
        self.config.validate()?;
        crate::configuration::application::runtime::validate_agents(
            &self.agents,
            &self.config.agent_limits(),
        )
    }

    pub(crate) async fn shutdown(&self) -> Result<()> {
        self.cancelled.cancel();
        let mut result = Ok(());
        for agent in &self.agents {
            let stopped = tokio::time::timeout(
                std::time::Duration::from_secs(12),
                agent.executor.shutdown(),
            )
            .await
            .map_err(|_| Error::new("shutdown_failed", "executor cleanup did not complete"))
            .and_then(|result| result.map_err(Into::into));
            result = result.and(stopped);
        }
        result
    }
}

pub(crate) struct ComponentManager {
    current: RwLock<Arc<Components>>,
    pub(crate) update_lock: Mutex<()>,
}

impl ComponentManager {
    pub(crate) fn new(components: Components) -> Self {
        Self {
            current: RwLock::new(Arc::new(components)),
            update_lock: Mutex::new(()),
        }
    }

    pub(crate) fn current(&self) -> Arc<Components> {
        self.current
            .read()
            .unwrap_or_else(|error| error.into_inner())
            .clone()
    }

    pub(crate) async fn prepare(
        &self,
        config: &OrchestratorConfig,
        directory: &std::path::Path,
    ) -> Result<Components> {
        let components = load(config, directory).await?;
        if let Err(error) = components.validate() {
            let _ = components.shutdown().await;
            return Err(error);
        }
        Ok(components)
    }

    pub(crate) fn publish(&self, components: Arc<Components>) {
        *self
            .current
            .write()
            .unwrap_or_else(|error| error.into_inner()) = components;
    }
}
