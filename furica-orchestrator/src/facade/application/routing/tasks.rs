use super::*;
use async_trait::async_trait;
use furica_executor::{
    sessions::{MessageCategory, MessageSource, MessageState},
    tasks::{TaskCallback, TaskEvent, TaskRequest, TaskResult, TaskSnapshot},
    text_model::{ModelMessage, ModelRequest},
};
use std::sync::Weak;

struct Callback {
    orchestrator: Weak<Orchestrator>,
    owner: Option<Uuid>,
    purpose: &'static str,
    model_source: Option<String>,
    manager: Option<SessionManager>,
    task_id: Arc<std::sync::OnceLock<Uuid>>,
    output: super::output::TaskOutput,
    input: Option<Uuid>,
    loaded: Mutex<std::collections::HashSet<Uuid>>,
    last_assistant: StdMutex<Option<Uuid>>,
    truncated: AtomicBool,
}
#[async_trait]
impl TaskCallback for Callback {
    async fn load_context(
        &self,
        steering: Option<Uuid>,
        limit: usize,
        bytes: usize,
    ) -> furica_executor::Result<Vec<ModelMessage>> {
        let Some(input) = steering.or(self.input) else {
            return Ok(Vec::new());
        };
        let host = self
            .orchestrator
            .upgrade()
            .ok_or(furica_executor::Error::Closed)?;
        let mut loaded = self.loaded.lock().await;
        let seen = loaded.clone();
        let classify = self.purpose == "tag";
        let records = host
            .database(move |s| s.load_memory(input, classify, &seen, limit, bytes))
            .await
            .map_err(|e| furica_executor::Error::State(e.to_string()))?;
        let mut messages = Vec::with_capacity(records.len());
        for (id, m) in records {
            loaded.insert(id);
            messages.push(m);
        }
        if steering.is_none()
            && self.purpose == "reply"
            && let Some(unheard) = host
                .unheard_context(self.owner.unwrap())
                .map_err(|e| furica_executor::Error::State(e.to_string()))?
        {
            messages.insert(0, ModelMessage::ExecutionContext(unheard));
        }
        Ok(messages)
    }
    async fn steering_context(&self, _id: Uuid) -> furica_executor::Result<Option<Value>> {
        let Some(output) = &self.output.answer else {
            return Ok(None);
        };
        let orchestrator = self
            .orchestrator
            .upgrade()
            .ok_or(furica_executor::Error::Closed)?;
        orchestrator
            .unheard_context(output.owner)
            .map_err(|e| furica_executor::Error::State(e.to_string()))
    }
    async fn event(&self, id: Uuid, event: TaskEvent) -> furica_executor::Result<()> {
        let orchestrator = self
            .orchestrator
            .upgrade()
            .ok_or(furica_executor::Error::Closed)?;
        let failure = |e: Error| furica_executor::Error::State(e.to_string());
        let _ = self.task_id.set(id);
        orchestrator
            .routing
            .associations
            .lock()
            .map_err(|_| furica_executor::Error::Closed)?
            .insert(id, (self.owner, self.purpose));
        if matches!(
            &event,
            TaskEvent::State(_) | TaskEvent::Result(_) | TaskEvent::Error(_)
        ) {
            let persisted = event.clone();
            let owner = self.owner;
            let purpose = self.purpose;
            orchestrator
                .database(move |store| store.task_event(id, owner, purpose, &persisted))
                .await
                .map_err(failure)?;
        }
        match event {
            TaskEvent::Model(furica_executor::text_model::ModelEvent::Finished {
                reason, ..
            }) => {
                self.truncated.store(
                    reason == furica_executor::text_model::FinishReason::Truncated,
                    Ordering::Release,
                );
            }
            TaskEvent::Record { sequence, message } => {
                let journal = message.clone();
                orchestrator
                    .database(move |store| store.receive_task(id, sequence, &journal))
                    .await
                    .map_err(failure)?;
                if self.purpose != "subtask"
                    && let (Some(manager), Some(owner)) = (&self.manager, self.owner)
                {
                    let source = match &message {
                        ModelMessage::Assistant(_) => MessageSource::Model {
                            source: self.model_source.clone().unwrap_or_default(),
                        },
                        ModelMessage::User(_) => MessageSource::UserText,
                        _ => MessageSource::Tool { name: None },
                    };
                    let state = if matches!(&message, ModelMessage::Assistant(_))
                        && self.truncated.swap(false, Ordering::AcqRel)
                    {
                        MessageState::Interrupted
                    } else {
                        MessageState::Complete
                    };
                    let record = manager.append_message(owner, source, message, state)?;
                    self.loaded.lock().await.insert(record.id);
                    if record.role == furica_executor::sessions::MessageRole::Assistant {
                        *self
                            .last_assistant
                            .lock()
                            .map_err(|_| furica_executor::Error::Closed)? = Some(record.id);
                    }
                    orchestrator
                        .receive_messages(manager)
                        .await
                        .map_err(failure)?;
                }
                orchestrator.routing.scheduler.acknowledge(id, sequence)?;
            }
            TaskEvent::Result(TaskResult::Model(response)) if self.purpose == "reply" => {
                let output = self
                    .output
                    .answer
                    .as_ref()
                    .ok_or(furica_executor::Error::Closed)?;
                let input = self
                    .last_assistant
                    .lock()
                    .map_err(|_| furica_executor::Error::Closed)?
                    .ok_or(furica_executor::Error::Closed)?;
                let manager = self
                    .manager
                    .as_ref()
                    .ok_or(furica_executor::Error::Closed)?;
                manager.annotate_message(
                    input,
                    MessageCategory::ExecutionResult,
                    output.tags.clone(),
                )?;
                orchestrator
                    .receive_messages(manager)
                    .await
                    .map_err(failure)?;
                let _ = output.result_message.set(input);
                self.output
                    .receive(
                        &orchestrator,
                        id,
                        TaskEvent::Result(TaskResult::Model(response)),
                    )
                    .await?;
            }
            output => self.output.receive(&orchestrator, id, output).await?,
        }
        Ok(())
    }
}
impl Orchestrator {
    pub(super) async fn routed_context(&self, owner: Uuid) -> Result<SessionManager> {
        let mut contexts = self.routing.contexts.lock().await;
        if let Some(manager) = contexts.get(&owner) {
            return Ok(manager.clone());
        }
        let data = self
            .database(move |store| store.runtime_context(owner))
            .await?;
        let components = self.components.current();
        let manager = SessionManager::with_agents(
            data,
            components.agents.clone(),
            components.config.session_limits(),
        )?;
        self.receive_messages(&manager).await?;
        let mut changes = manager.messages_available();
        let copy = manager.clone();
        let store = self.store.clone();
        let serial = self.receiver_serial.clone();
        let events = self.events.clone();
        let healthy = self.storage_healthy.clone();
        let cancel = components.cancelled.child_token();
        let stopped = cancel.clone();
        let worker = tokio::spawn(async move {
            loop {
                tokio::select! { biased; _ = stopped.cancelled() => break, result = changes.changed() => if result.is_err() { break; } }
                changes.borrow_and_update();
                let saved =
                    super::super::delivery::receive(&copy, store.clone(), serial.clone()).await;
                healthy.store(saved.is_ok(), Ordering::Release);
                let _ = events.send(json!({"kind":"sessions_changed"}));
            }
        });
        self.routing.receivers.lock().await.push((cancel, worker));
        contexts.insert(owner, manager.clone());
        Ok(manager)
    }
    fn bind_tools(
        self: &Arc<Self>,
        manager: SessionManager,
        owner: Uuid,
        answer: Option<&Arc<super::output::AnswerOutput>>,
    ) -> super::tools::Tools {
        use super::tools::{TaskChannel, Tools};
        let Some(answer) = answer else {
            return Tools::new(manager, owner, None, None);
        };
        let host = Arc::downgrade(self);
        let task = answer.task_id.clone();
        let subtask: super::tools::SubtaskChannel = Box::new(move |prompt, history| {
            let host = host.upgrade();
            let parent = task.get().copied();
            Box::pin(async move {
                let host = host.ok_or(furica_executor::Error::Closed)?;
                let parent = parent.ok_or(furica_executor::Error::Closed)?;
                host.create_subtask(parent, owner, prompt, history)
                    .await
                    .map_err(|e| furica_executor::Error::State(e.to_string()))
            })
        });
        let speech_ready = self.components.current().tts.is_some()
            && self.delivery.lock().ok().is_some_and(|delivery| {
                delivery
                    .as_ref()
                    .is_some_and(|(_, _, cancel)| !cancel.is_cancelled())
            });
        let speech = speech_ready.then(|| -> TaskChannel {
            let host = Arc::downgrade(self);
            let answer = answer.clone();
            Box::new(move |text| {
                let host = host.upgrade();
                let answer = answer.clone();
                Box::pin(async move {
                    let host = host.ok_or(furica_executor::Error::Closed)?;
                    host.speak_task(answer, text)
                        .await
                        .map_err(|e| furica_executor::Error::State(e.to_string()))
                })
            })
        });
        Tools::new(manager, owner, Some(subtask), speech)
    }

    pub(super) async fn submit_model_task(
        self: &Arc<Self>,
        owner: Option<Uuid>,
        purpose: &'static str,
        mut messages: Vec<ModelMessage>,
        instructions: Option<String>,
        manager: Option<SessionManager>,
        input: Option<Uuid>,
    ) -> Result<Uuid> {
        let state = self.state.lock().await;
        self.usable(&state)?;
        let components = self.components.current();
        let model_purpose = match purpose {
            "tag" => "route",
            "subtask" => "reply",
            purpose => purpose,
        };
        let model = components.model_for(model_purpose).ok_or_else(|| {
            Error::retryable("model_unavailable", "conversation model is not configured")
        })?;
        // Opaque protocol continuations may only be reused with their original model scope.
        for message in &mut messages {
            if let ModelMessage::Assistant(assistant) = message
                && assistant
                    .continuation
                    .as_ref()
                    .is_some_and(|c| c.source != model.continuation_source())
            {
                assistant.continuation = None;
                assistant.content.retain(|part| {
                    !matches!(
                        part,
                        furica_executor::text_model::ModelContent::ReasoningSummary(_)
                    )
                });
            }
        }
        let output = if purpose == "reply" {
            if self.primary_task()?.is_some() {
                return Err(Error::conflict());
            }
            let target = input.ok_or_else(Error::conflict)?;
            let tags = self.database(move |s| s.tags(target)).await?;
            Some(
                self.new_answer(owner.ok_or_else(Error::conflict)?, tags)
                    .await?,
            )
        } else {
            None
        };
        let task_id = output
            .as_ref()
            .map(|o| o.task_id.clone())
            .unwrap_or_else(|| Arc::new(std::sync::OnceLock::new()));
        let tools = manager.as_ref().map(|manager| {
            Arc::new(self.bind_tools(
                manager.clone(),
                owner.expect("business task has owner"),
                output.as_ref(),
            ))
        });
        let definitions = tools.as_ref().map(|t| t.definitions()).unwrap_or_default();
        let limits = &components.config.limits;
        let request = TaskRequest::Generate {
            request: ModelRequest {
                messages,
                tools: definitions,
                instructions,
                max_output_tokens: limits.max_output_tokens,
                reasoning: None,
            },
            model,
            tools: tools.map(|t| t as Arc<dyn furica_executor::tasks::TaskTools>),
            max_messages: limits.max_history_messages,
            max_context_bytes: limits.max_context_bytes,
            max_rounds: 32,
            timeout: Duration::from_millis(limits.inference_timeout_ms),
        };
        let id = self
            .submit_routed_task_locked(
                request,
                owner,
                purpose,
                manager,
                output.clone(),
                task_id,
                input,
            )
            .await?;
        if let Some(output) = output {
            let _ = output.task_id.set(id);
            *self.routing.primary.lock().map_err(|_| Error::conflict())? = Some(output);
        }
        Ok(id)
    }
    pub(super) async fn submit_routed_task(
        self: &Arc<Self>,
        request: TaskRequest,
        owner: Option<Uuid>,
        purpose: &'static str,
        manager: Option<SessionManager>,
    ) -> Result<Uuid> {
        let state = self.state.lock().await;
        self.usable(&state)?;
        self.submit_routed_task_locked(
            request,
            owner,
            purpose,
            manager,
            None,
            Arc::new(std::sync::OnceLock::new()),
            None,
        )
        .await
    }

    pub(super) async fn submit_routed_task_locked(
        self: &Arc<Self>,
        request: TaskRequest,
        owner: Option<Uuid>,
        purpose: &'static str,
        manager: Option<SessionManager>,
        output: Option<Arc<super::output::AnswerOutput>>,
        task_id: Arc<std::sync::OnceLock<Uuid>>,
        input: Option<Uuid>,
    ) -> Result<Uuid> {
        let speech = match &request {
            TaskRequest::Synthesize { text, .. } => Some((
                text.clone(),
                output
                    .as_ref()
                    .ok_or_else(Error::conflict)?
                    .generation
                    .load(Ordering::Acquire),
            )),
            _ => None,
        };
        let model_source = match &request {
            TaskRequest::Generate { model, .. } => Some(model.continuation_source().to_owned()),
            _ => None,
        };
        let id = {
            if let Some(manager) = &manager
                && !self
                    .routing
                    .contexts
                    .lock()
                    .await
                    .values()
                    .any(|active| active.delivery_id() == manager.delivery_id())
            {
                return Err(Error::retryable(
                    "orchestrator_not_ready",
                    "request context was replaced",
                ));
            }
            self.routing
                .associations
                .lock()
                .map_err(|_| Error::conflict())?
                .retain(|id, _| self.routing.scheduler.query(*id).is_ok());
            let callback = Arc::new(Callback {
                orchestrator: Arc::downgrade(self),
                owner,
                purpose,
                model_source,
                manager,
                task_id,
                output: super::output::TaskOutput::new(output, speech),
                input,
                loaded: Mutex::new(Default::default()),
                last_assistant: StdMutex::new(None),
                truncated: AtomicBool::new(false),
            });
            deliver(
                |request| {
                    if purpose == "tag" {
                        self.routing.scheduler.submit_control(request, callback)
                    } else {
                        self.routing.scheduler.submit(request, callback)
                    }
                },
                request,
            )
            .map_err(|error| match error {
                furica_executor::Error::Busy("task scheduler") if purpose == "reply" => {
                    Error::retryable("scheduler_full", "task scheduler is full")
                }
                other => other.into(),
            })?
        };
        Ok(id)
    }
    pub(super) async fn wait_routed_task(
        &self,
        id: Uuid,
        owner: Option<Uuid>,
    ) -> Result<TaskResult> {
        let mut status = self.routing.scheduler.subscribe(id)?;
        loop {
            let snapshot = status.borrow_and_update().clone();
            if snapshot.state.is_terminal() {
                // Keep business tasks queryable; internal tasks can be discarded immediately.
                if owner.is_none() {
                    let _ = self.routing.scheduler.forget(id);
                    self.routing
                        .associations
                        .lock()
                        .map_err(|_| Error::conflict())?
                        .remove(&id);
                }
                return snapshot
                    .result
                    .filter(|_| snapshot.error.is_none())
                    .ok_or_else(|| {
                        Error::retryable("task_failed", "task did not complete successfully")
                    });
            }
            status
                .changed()
                .await
                .map_err(|_| Error::retryable("task_failed", "task control channel closed"))?;
        }
    }
    pub fn task(&self, id: Uuid) -> Result<TaskSnapshot> {
        match self.routing.scheduler.query(id) {
            Ok(snapshot) => Ok(snapshot),
            Err(furica_executor::Error::NotFound(_)) => self.store.task(id),
            Err(error) => Err(error.into()),
        }
    }
    pub async fn task_page(&self, offset: usize, limit: usize) -> Result<Value> {
        self.database(move |store| store.task_page(offset, limit))
            .await
    }
    pub fn cancel_task(&self, id: Uuid) -> Result<()> {
        self.routing.scheduler.cancel(id).map_err(Into::into)
    }
    pub async fn steer_task(self: &Arc<Self>, id: Uuid, instruction: String) -> Result<()> {
        if self
            .primary_task()?
            .is_some_and(|main| main.task_id.get() == Some(&id))
        {
            return self
                .input_from(instruction, MessageSource::UserText, Some(id))
                .await;
        }
        let purpose = self
            .routing
            .associations
            .lock()
            .map_err(|_| Error::conflict())?
            .get(&id)
            .map(|(_, purpose)| *purpose);
        if matches!(purpose, Some("reply" | "tag")) {
            return Err(Error::conflict());
        }
        self.routing
            .scheduler
            .steer(id, instruction)
            .map_err(Into::into)
    }
    pub fn forget_task(&self, id: Uuid) -> Result<()> {
        self.routing.scheduler.forget(id)?;
        self.routing
            .associations
            .lock()
            .map_err(|_| Error::conflict())?
            .remove(&id);
        Ok(())
    }
    pub(in crate::facade::application) async fn stop_routed_tasks(&self) -> Result<()> {
        self.routing.scheduler.cancel_all().await?;
        *self.routing.primary.lock().map_err(|_| Error::conflict())? = None;
        *self.routing.output.lock().map_err(|_| Error::conflict())? = None;
        self.routing
            .speeches
            .lock()
            .map_err(|_| Error::conflict())?
            .clear();
        let contexts: Vec<_> = self
            .routing
            .contexts
            .lock()
            .await
            .drain()
            .map(|(_, manager)| manager)
            .collect();
        for manager in contexts {
            manager.shutdown(Duration::from_secs(10)).await?;
            self.receive_messages(&manager).await?;
            let stream = manager.delivery_id();
            self.database(move |store| store.finish_delivery(stream))
                .await?;
        }
        for (cancel, worker) in self.routing.receivers.lock().await.drain(..) {
            cancel.cancel();
            let _ = worker.await;
        }
        Ok(())
    }
}

impl Orchestrator {
    pub(super) async fn speak_task(
        self: &Arc<Self>,
        answer: Arc<super::output::AnswerOutput>,
        text: String,
    ) -> Result<Uuid> {
        let state = self.state.lock().await;
        self.usable(&state)?;
        let components = self.components.current();
        let model = components
            .tts
            .clone()
            .ok_or_else(|| Error::retryable("voice_unavailable", "TTS is unavailable"))?;
        let limits = &components.config.limits;
        self.submit_routed_task_locked(
            TaskRequest::Synthesize {
                text,
                model,
                sample_rate: 16000,
                max_audio: Duration::from_millis(limits.max_generated_audio_ms),
                max_text_bytes: limits.max_context_bytes,
                timeout: Duration::from_millis(limits.inference_timeout_ms),
            },
            Some(answer.owner),
            "speech",
            None,
            Some(answer),
            Arc::new(std::sync::OnceLock::new()),
            None,
        )
        .await
    }
}
