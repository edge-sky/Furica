use super::*;
use crate::infrastructure::sqlite::MAIN;
use furica_executor::{
    sessions::{MessageCategory, MessageSource, MessageState},
    tasks::TaskResult,
    text_model::ModelMessage,
};
use std::collections::BTreeSet;

impl Orchestrator {
    /// Keyboard input enters the conversation without a preselected session.
    pub async fn input(self: &Arc<Self>, text: String) -> Result<()> {
        deliver(
            |text| self.input_from(text, MessageSource::UserText, None),
            text,
        )
        .await
    }
    pub(super) async fn accept_voice_transcript(
        self: Arc<Self>,
        (text, source): (String, MessageSource),
    ) -> Result<()> {
        let text = crate::voice::domain::normalize_transcript(&text);
        if text.is_empty() {
            return Ok(());
        }
        self.input_from(text, source, None).await
    }

    pub(super) async fn input_from(
        self: &Arc<Self>,
        text: String,
        source: MessageSource,
        target_main: Option<Uuid>,
    ) -> Result<()> {
        self.accepting()?;
        {
            let state = self.state.lock().await;
            self.usable(&state)?;
        }
        if text.trim().is_empty() || text.len() > 65536 {
            return Err(Error::new(
                "invalid_text",
                "text must contain 1–65536 bytes",
            ));
        }
        let orchestrator = self.clone();
        // Caller disconnection cannot abandon accepted input between routing and persistence.
        tokio::spawn(async move {
            orchestrator
                .accept_message(
                    source,
                    MessageCategory::UserInput,
                    ModelMessage::User(text),
                    target_main,
                )
                .await
        })
        .await
        .map_err(|_| Error::retryable("routing_failed", "input worker failed"))?
    }
    pub(super) async fn accept_message(
        self: &Arc<Self>,
        source: MessageSource,
        category: MessageCategory,
        content: ModelMessage,
        target_main: Option<Uuid>,
    ) -> Result<()> {
        let _admission = self.routing.ingress.lock().await;
        self.accepting()?;
        if let Some(target) = target_main
            && !self
                .primary_task()?
                .is_some_and(|main| main.task_id.get() == Some(&target))
        {
            return Err(Error::conflict());
        }
        if self.components.current().model_for("route").is_none() {
            return Err(Error::retryable(
                "model_unavailable",
                "tagging model is not configured",
            ));
        }
        self.database(|store| store.ensure_main()).await?;
        let manager = self.routed_context(MAIN).await?;
        let message =
            manager.append_message(MAIN, source, content.clone(), MessageState::Complete)?;
        manager.annotate_message(message.id, category, Default::default())?;
        self.receive_messages(&manager).await?;
        if let ModelMessage::ExecutionContext(event) = &content
            && let Some(completed) = event.get("subtask_completed")
        {
            self.emit(json!({"kind":"subtask_completed","event":completed}));
        }
        let tags = self.classify(message.id, category, &manager).await?;
        let input = message.id;
        if let ModelMessage::User(text) = content {
            self.emit(json!({"kind":"transcript","user":true,"text":text,"final_chunk":true}));
        }

        if let Some(primary) = self.primary_task()? {
            let task = *primary.task_id.get().ok_or_else(Error::conflict)?;
            if primary.tags == tags {
                self.database(move |s| s.assign_input(input)).await?;
                match self.routing.scheduler.steer_input(task, input) {
                    Ok(()) => {
                        if category == MessageCategory::Event {
                            self.emit(json!({"kind":"event_routed","action":"steer","primary_task_id":task}));
                        }
                        return Ok(());
                    }
                    Err(
                        furica_executor::Error::State(_)
                        | furica_executor::Error::Busy(_)
                        | furica_executor::Error::NotFound(_),
                    ) => {
                        self.database(move |s| s.release_input(input)).await?;
                    }
                    Err(error) => {
                        self.database(move |s| s.release_input(input)).await?;
                        return Err(error.into());
                    }
                }
            }
            return Ok(());
        }
        self.start_waiting().await
    }

    async fn classify(
        self: &Arc<Self>,
        input: Uuid,
        category: MessageCategory,
        manager: &SessionManager,
    ) -> Result<BTreeSet<String>> {
        let _slot = self.routing.tagging.lock().await;
        let id = self
            .submit_model_task(
                None,
                "tag",
                Vec::new(),
                Some(self.router_prompt("tag").await?),
                None,
                Some(input),
            )
            .await?;
        let TaskResult::Model(response) = self.wait_routed_task(id, None).await? else {
            return Err(Error::conflict());
        };
        #[derive(serde::Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Decision {
            tags: Vec<String>,
        }
        let invalid = || Error::new("invalid_tags", "expected a nonempty list of topic tags");
        let decision: Decision =
            serde_json::from_str(&response.message.text()).map_err(|_| invalid())?;
        let tags: BTreeSet<_> = decision
            .tags
            .into_iter()
            .map(|s| s.trim().to_owned())
            .collect();
        if tags.is_empty() || tags.iter().any(String::is_empty) {
            return Err(invalid());
        }
        manager.annotate_message(input, category, tags.clone())?;
        self.receive_messages(manager).await?;
        Ok(tags)
    }

    pub(in crate::facade::application) async fn resume_waiting(self: &Arc<Self>) {
        let _admission = self.routing.ingress.lock().await;
        if self.components.current().model_for("reply").is_some()
            && self.start_waiting().await.is_err()
        {
            self.emit(json!({"kind":"error","code":"main_dispatch_failed"}));
        }
    }

    // Caller holds ingress. A finished task may still have undelivered steering IDs.
    pub(in crate::facade::application) async fn start_waiting(self: &Arc<Self>) -> Result<()> {
        if self.primary_task()?.is_some() {
            return Ok(());
        }
        self.database(|s| s.release_inputs()).await?;
        let Some(input) = self.database(|s| s.next_input()).await? else {
            return Ok(());
        };
        let manager = self.routed_context(MAIN).await?;
        self.database(move |s| s.assign_input(input)).await?;
        let capacity = self.routing.scheduler.capacity_changes();
        let result = self
            .submit_model_task(
                Some(MAIN),
                "reply",
                Vec::new(),
                self.components.current().instructions.clone(),
                Some(manager.clone()),
                Some(input),
            )
            .await;
        let task = match result {
            Ok(id) => id,
            Err(error) => {
                self.database(move |s| s.release_input(input)).await?;
                if error.code == "scheduler_full" {
                    self.retry_when_available(capacity);
                    return Ok(());
                }
                return Err(error);
            }
        };
        let output = self
            .routing
            .primary
            .lock()
            .map_err(|_| Error::conflict())?
            .clone()
            .ok_or_else(Error::conflict)?;
        self.observe_main(task, output, manager);
        Ok(())
    }

    fn retry_when_available(self: &Arc<Self>, mut capacity: watch::Receiver<()>) {
        if self
            .routing
            .waiting_for_capacity
            .swap(true, Ordering::AcqRel)
        {
            return;
        }
        let host = Arc::downgrade(self);
        let stop = self.lifetime.clone();
        tokio::spawn(async move {
            tokio::select! { _ = stop.cancelled() => return, _ = capacity.changed() => () }
            if let Some(host) = host.upgrade() {
                host.routing
                    .waiting_for_capacity
                    .store(false, Ordering::Release);
                host.resume_waiting().await;
            }
        });
    }

    fn observe_main(
        self: &Arc<Self>,
        task: Uuid,
        output: Arc<super::output::AnswerOutput>,
        manager: SessionManager,
    ) {
        let host = self.clone();
        let cancelled = self.components.current().cancelled.clone();
        tokio::spawn(async move {
            let result = host.wait_routed_task(task, Some(MAIN)).await;
            if cancelled.is_cancelled() || host.accepting().is_err() {
                return;
            }
            if result.is_ok()
                && let Some(input) = output.result_message.get()
            {
                if host
                    .classify(*input, MessageCategory::ExecutionResult, &manager)
                    .await
                    .is_err()
                {
                    host.emit(
                        json!({"kind":"maintenance_failed","task_id":task,"message_id":input}),
                    );
                }
            }
            let _admission = host.routing.ingress.lock().await;
            if !cancelled.is_cancelled()
                && host.accepting().is_ok()
                && host.start_waiting().await.is_err()
            {
                host.emit(json!({"kind":"error","code":"main_dispatch_failed"}));
            }
        });
    }

    pub(super) async fn router_prompt(&self, name: &'static str) -> Result<String> {
        let directory = self.config_store.directory().to_owned();
        let components = self.components.current();
        let workspace = components.config.workspace.clone();
        let max_bytes = components.config.limits.max_context_bytes;
        tokio::task::spawn_blocking(move || {
            let template = crate::infrastructure::prompts::load_router_template(&directory, name)?;
            let workspace = workspace.to_string_lossy();
            crate::prompts::render_router(
                name,
                template.as_deref(),
                &crate::prompts::application::runtime_variables(&workspace),
                max_bytes,
            )
        })
        .await
        .map_err(|_| Error::config())?
    }
}
