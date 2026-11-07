use super::*;
use furica_executor::{
    sessions::{MessageSource, MessageState, SessionState},
    tasks::TaskResult,
    text_model::ModelMessage,
};

impl Orchestrator {
    /// User input carries no business session. Routing itself is a Executor task.
    pub async fn input(self: &Arc<Self>, text: String) -> Result<()> {
        self.input_from(text, MessageSource::UserText).await
    }
    pub(super) async fn input_from(
        self: &Arc<Self>,
        text: String,
        source: MessageSource,
    ) -> Result<()> {
        self.accepting()?;
        {
            let state = self.state.lock().await;
            self.usable(&state)?;
        }
        if text.trim().is_empty() || text.len() > 65536 {
            return Err(Error::new(
                400,
                "invalid_text",
                "text must contain 1–65536 bytes",
            ));
        }
        let orchestrator = self.clone();
        // Caller disconnection cannot abandon accepted input between routing and persistence.
        tokio::spawn(async move { orchestrator.route_input(text, source).await })
            .await
            .map_err(|_| Error::new(503, "routing_failed", "input worker failed"))?
    }
    async fn route_input(self: &Arc<Self>, text: String, source: MessageSource) -> Result<()> {
        // Serialize primary-task admission, including attribution and publication of its marker.
        let admission = self.routing.ingress.lock().await;
        self.accepting()?;
        if let Some(primary) = self.primary_task()? {
            if self
                .steer_primary_input(&primary, &text, source.clone())
                .await?
            {
                return Ok(());
            }
            // Steering may close just before the terminal callback. Do not overlap a successor.
            let _ = self
                .wait_routed_task(*primary.task_id.get().unwrap(), Some(primary.owner))
                .await;
        }
        if self.components.current().model_for("route").is_none() {
            return Err(Error::new(
                503,
                "model_unavailable",
                "conversation model is not configured",
            ));
        }
        self.interrupt_output().await?;
        let candidates = self.database(|store| store.routing_sessions()).await?;
        let temporary = candidates
            .iter()
            .rev()
            .find(|(s, _, temp)| *temp && s.state == SessionState::Active)
            .map(|(s, _, _)| s.id);
        let descriptions: Vec<_> = candidates
            .iter()
            .filter(|(s, _, temp)| !*temp && s.state == SessionState::Active)
            .map(|(s, d, _)| json!({"id":s.id,"description":d,"name":s.name}))
            .collect();
        let mut messages = self
            .routing
            .recent
            .lock()
            .await
            .iter()
            .cloned()
            .collect::<Vec<_>>();
        if let Some(id) = temporary {
            messages.extend(super::events::complete_context(
                self.routed_context(id).await?.main_history(id)?,
            ));
        }
        messages.push(ModelMessage::ExecutionContext(
            json!({"candidates":descriptions}),
        ));
        messages.push(ModelMessage::User(text.clone()));
        let decision = self.internal("route", messages).await?;
        let value: Value = serde_json::from_str(decision.trim())
            .map_err(|_| Error::new(503, "invalid_route", "router returned an invalid decision"))?;
        if value.as_object().is_none_or(|object| object.len() != 1) {
            return Err(Error::new(
                503,
                "invalid_route",
                "router returned conflicting decisions",
            ));
        }
        let ambiguous = value.get("clarify").and_then(Value::as_bool) == Some(true);
        let owner = if ambiguous {
            match temporary {
                Some(id) => id,
                None => {
                    let session = self.create_session().await?;
                    let id = session.id;
                    self.database(move |store| store.describe(id, "", true))
                        .await?;
                    id
                }
            }
        } else if value.get("new").and_then(Value::as_bool) == Some(true) {
            self.create_session().await?.id
        } else {
            let id = value
                .get("session_id")
                .and_then(Value::as_str)
                .and_then(|id| Uuid::parse_str(id).ok())
                .ok_or_else(|| {
                    Error::new(503, "invalid_route", "router returned an invalid decision")
                })?;
            if !candidates
                .iter()
                .any(|(s, _, temp)| !*temp && s.id == id && s.state == SessionState::Active)
            {
                return Err(Error::new(
                    503,
                    "invalid_route",
                    "router selected an unavailable session",
                ));
            }
            id
        };
        let serial = self
            .routing
            .locks
            .lock()
            .await
            .entry(owner)
            .or_insert_with(|| Arc::new(Mutex::new(())))
            .clone();
        let session_guard = serial.lock_owned().await;
        let manager = self.routed_context(owner).await?;
        if !ambiguous && let Some(temp) = temporary {
            let temp_manager = self.routed_context(temp).await?;
            let mut history = super::events::complete_context(temp_manager.main_history(temp)?);
            history.push(ModelMessage::User(text.clone()));
            let summary = self.internal("summary", history).await?;
            manager.append_message(
                owner,
                MessageSource::System,
                ModelMessage::ExecutionContext(json!({"clarified_request":summary})),
                MessageState::Complete,
            )?;
            self.receive_messages(&manager).await?;
            temp_manager.archive_session(temp)?;
            self.receive_messages(&temp_manager).await?;
        }
        manager.append_message(
            owner,
            source,
            ModelMessage::User(text.clone()),
            MessageState::Complete,
        )?;
        self.receive_messages(&manager).await?;
        self.accepted_user(&text).await;
        let mut context = super::events::complete_context(manager.main_history(owner)?);
        if ambiguous {
            let mut clarification = self
                .routing
                .recent
                .lock()
                .await
                .iter()
                .cloned()
                .collect::<Vec<_>>();
            clarification.extend(context);
            context = clarification;
            context.push(ModelMessage::ExecutionContext(
                json!({"candidates":descriptions}),
            ));
        }
        let instructions = if ambiguous {
            Some(self.router_prompt("clarify").await?)
        } else {
            self.components.current().instructions.clone()
        };
        let id = self
            .submit_model_task(
                Some(owner),
                if ambiguous { "clarify" } else { "reply" },
                context,
                instructions,
                Some(manager),
            )
            .await?;
        self.observe_primary(id, owner, ambiguous, session_guard);
        drop(admission);
        Ok(())
    }

    async fn steer_primary_input(
        self: &Arc<Self>,
        primary: &Arc<super::output::AnswerOutput>,
        text: &str,
        source: MessageSource,
    ) -> Result<bool> {
        let id = *primary.task_id.get().ok_or_else(Error::conflict)?;
        // Keep record delivery behind durable acceptance so callback records do not duplicate input.
        let mut pending = primary.steered.lock().await;
        match self.routing.scheduler.steer(id, text.to_owned()) {
            Ok(()) => (),
            Err(furica_executor::Error::State(_) | furica_executor::Error::NotFound(_)) => {
                return Ok(false);
            }
            Err(error) => return Err(error.into()),
        }
        let manager = self.routed_context(primary.owner).await?;
        manager.append_message(
            primary.owner,
            source,
            ModelMessage::User(text.to_owned()),
            MessageState::Complete,
        )?;
        pending.push_back(text.to_owned());
        self.receive_messages(&manager).await?;
        self.accepted_user(text).await;
        Ok(true)
    }

    async fn accepted_user(&self, text: &str) {
        self.emit(json!({"kind":"transcript","user":true,"text":text,"final_chunk":true}));
        let mut recent = self.routing.recent.lock().await;
        recent.push_back(ModelMessage::User(text.to_owned()));
        while recent.len() > 20 {
            recent.pop_front();
        }
    }

    pub(super) fn observe_primary(
        self: &Arc<Self>,
        id: Uuid,
        owner: Uuid,
        temporary: bool,
        session_guard: tokio::sync::OwnedMutexGuard<()>,
    ) {
        let orchestrator = self.clone();
        let cancelled = self.components.current().cancelled.clone();
        tokio::spawn(async move {
            let result = orchestrator.wait_routed_task(id, Some(owner)).await;
            {
                let mut primary = orchestrator.routing.primary.lock().unwrap();
                if primary
                    .as_ref()
                    .is_some_and(|p| p.task_id.get() == Some(&id))
                {
                    *primary = None;
                }
            }
            drop(session_guard);
            if cancelled.is_cancelled() {
                return;
            }
            if let Ok(TaskResult::Model(_)) = result {
                if orchestrator
                    .maintain_description(owner, temporary)
                    .await
                    .is_err()
                {
                    orchestrator.emit(json!({"kind":"maintenance_failed"}));
                }
            } else if orchestrator
                .task(id)
                .is_ok_and(|t| t.state == furica_executor::tasks::TaskState::Failed)
            {
                orchestrator.emit(json!({"kind":"error","code":"reply_failed"}));
            }
        });
    }

    pub(super) async fn internal(
        self: &Arc<Self>,
        purpose: &'static str,
        messages: Vec<ModelMessage>,
    ) -> Result<String> {
        match self
            .model_task(
                None,
                purpose,
                messages,
                Some(self.router_prompt(purpose).await?),
                None,
            )
            .await?
        {
            TaskResult::Model(response) => Ok(response.message.text()),
            _ => Err(Error::new(503, "invalid_result", "expected model result")),
        }
    }
    async fn maintain_description(self: &Arc<Self>, owner: Uuid, temporary: bool) -> Result<()> {
        // A maintenance result is never treated as a user-visible response.
        let lock = self
            .routing
            .locks
            .lock()
            .await
            .entry(owner)
            .or_insert_with(|| Arc::new(Mutex::new(())))
            .clone();
        let _guard = lock.lock().await;
        let manager = self.routed_context(owner).await?;
        if manager.session(owner)?.state != SessionState::Active {
            return Ok(());
        }
        let current = self
            .database(move |store| store.routing_sessions())
            .await?
            .into_iter()
            .find(|(s, _, _)| s.id == owner)
            .map(|(_, d, _)| d)
            .unwrap_or_default();
        let history = manager.main_history(owner)?;
        let mut messages = super::events::complete_context(history.clone());
        messages.push(ModelMessage::ExecutionContext(
            json!({"current_description":current}),
        ));
        drop(_guard);
        let decision = self
            .internal("description_judgment", messages.clone())
            .await?;
        let value: Value = serde_json::from_str(decision.trim())
            .map_err(|_| Error::new(503, "invalid_judgment", "invalid description judgment"))?;
        if value.get("update").and_then(Value::as_bool) != Some(true) {
            return Ok(());
        }
        let description = self.internal("description", messages).await?;
        if description.trim().is_empty() || description.len() > 4096 {
            return Err(Error::new(
                503,
                "invalid_description",
                "invalid session description",
            ));
        }
        let _guard = lock.lock().await;
        if manager.session(owner)?.state != SessionState::Active
            || manager.main_history(owner)? != history
        {
            return Ok(());
        }
        self.database(move |store| store.describe(owner, &description, temporary))
            .await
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
