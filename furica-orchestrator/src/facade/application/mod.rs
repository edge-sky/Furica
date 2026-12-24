//! Embedded client API. Only the Router owns dispatch and the executor.
pub mod projection;

use crate::{
    Components, Result,
    configuration::application::OrchestratorConfig,
    infrastructure::audio::AudioReceiver,
    router::{Router, UserInput},
};
use furica_executor::{
    conversation::{Answer, JournalData},
    playback::{PlaybackPosition, PlaybackState},
    tasks::TaskSnapshot,
};
use serde_json::Value;
use std::{path::PathBuf, sync::Arc};
use tokio::sync::{broadcast, watch};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

pub struct Orchestrator {
    router: Arc<Router>,
}

impl Orchestrator {
    pub async fn new(components: Components, database_path: PathBuf) -> Result<Arc<Self>> {
        Ok(Arc::new(Self {
            router: Router::new(components, database_path).await?,
        }))
    }

    pub(crate) async fn hold_directory_lock(&self, lock: rusqlite::Connection) {
        self.router.hold_directory_lock(lock).await;
    }

    pub async fn input(&self, text: String) -> Result<()> {
        self.router.user(UserInput::Text(text)).await
    }

    pub async fn interrupt(&self) -> Result<()> {
        self.router.user(UserInput::Interrupt).await
    }

    pub async fn steer_task(&self, id: Uuid, instruction: String) -> Result<()> {
        self.router.user(UserInput::Steer(id, instruction)).await
    }

    pub async fn answer_question(
        &self,
        run_id: Uuid,
        question_id: Uuid,
        answer: Answer,
    ) -> Result<()> {
        self.router
            .user(UserInput::Answer {
                run_id,
                question_id,
                answer,
            })
            .await
    }

    pub async fn pending_questions(&self) -> Result<Value> {
        self.router.pending_questions().await
    }

    pub async fn attention_items(&self) -> Result<Value> {
        self.router.attention_items().await
    }

    pub async fn ignore_attention(&self, id: Uuid) -> Result<()> {
        self.router.ignore_attention(id).await
    }

    pub fn subscribe(&self) -> broadcast::Receiver<Value> {
        self.router.subscribe()
    }

    pub fn cancel_task(&self, id: Uuid) -> Result<()> {
        self.router.cancel_task(id)
    }

    pub fn forget_task(&self, id: Uuid) -> Result<()> {
        self.router.forget_task(id)
    }

    pub fn task(&self, id: Uuid) -> Result<TaskSnapshot> {
        self.router.task(id)
    }

    pub async fn task_page(&self, offset: usize, limit: usize) -> Result<Value> {
        self.router.task_page(offset, limit).await
    }

    pub async fn background_tasks(&self) -> Result<Value> {
        let tasks = self.router.background_tasks()?;
        Ok(projection::background_tasks_view(&tasks))
    }

    pub async fn agent_history(&self, id: Uuid) -> Result<Vec<Value>> {
        self.router.agent_history(id).await
    }

    pub async fn page(
        &self,
        tag: Option<String>,
        resource: String,
        offset: usize,
        limit: usize,
    ) -> Result<Value> {
        self.router.page(tag, resource, offset, limit).await
    }

    pub async fn query(&self) -> Result<JournalData> {
        self.router.query().await
    }

    pub async fn flush(&self) -> Result<()> {
        self.router.flush().await
    }

    pub async fn open_voice_input(&self, owner: String) -> Result<Value> {
        self.router.open_voice_input(owner).await
    }

    pub async fn upload(
        &self,
        id: Uuid,
        token: &str,
        sequence: u64,
        pcm: Vec<u8>,
    ) -> Result<Value> {
        self.router.upload(id, token, sequence, pcm).await
    }

    pub async fn take_audio(
        &self,
        id: Uuid,
        token: &str,
    ) -> Result<(
        AudioReceiver,
        watch::Receiver<PlaybackState>,
        CancellationToken,
    )> {
        self.router.take_audio(id, token).await
    }

    pub async fn playback(
        &self,
        id: Uuid,
        token: &str,
        generation: u64,
        position: PlaybackPosition,
    ) -> Result<()> {
        self.router
            .user(UserInput::Playback {
                id,
                token,
                generation,
                position,
            })
            .await
    }

    pub async fn heartbeat(&self, id: Uuid, token: &str) -> Result<()> {
        self.router.heartbeat(id, token).await
    }

    pub async fn close_voice(&self, id: Uuid, token: &str) -> Result<()> {
        self.router.close_voice(id, token).await
    }

    pub fn config(&self) -> OrchestratorConfig {
        self.router.config()
    }

    pub async fn saved_configuration(&self) -> Result<OrchestratorConfig> {
        self.router.saved_configuration().await
    }

    pub async fn update_configuration(&self, config: OrchestratorConfig) -> Result<()> {
        self.router.update_configuration(config).await
    }

    pub async fn reload_configuration(&self) -> Result<()> {
        self.router.reload_configuration().await
    }

    pub async fn health(&self) -> Value {
        self.router.health().await
    }

    pub async fn shutdown(&self) -> Result<()> {
        self.router.shutdown().await
    }
}
