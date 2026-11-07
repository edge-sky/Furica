use super::*;
use async_trait::async_trait;
use furica_executor::{
    sessions::{MessageSource, MessageState},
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
    audio_samples: StdMutex<u64>,
    truncated: AtomicBool,
    speech_guard: Mutex<Option<tokio::sync::OwnedMutexGuard<()>>>,
}
#[async_trait]
impl TaskCallback for Callback {
    async fn event(&self, id: Uuid, event: TaskEvent) -> furica_executor::Result<()> {
        let orchestrator = self
            .orchestrator
            .upgrade()
            .ok_or(furica_executor::Error::Closed)?;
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
                .map_err(|e| furica_executor::Error::State(e.to_string()))?;
        }
        match event {
            TaskEvent::Model(furica_executor::text_model::ModelEvent::Finished { reason, .. }) => {
                self.truncated.store(reason == furica_executor::text_model::FinishReason::Truncated, Ordering::Release);
            },
            TaskEvent::State(furica_executor::tasks::TaskState::Running) if self.purpose == "speech" => {
                let guard = orchestrator.routing.speech.clone().lock_owned().await;
                *self.speech_guard.lock().await = Some(guard);
                orchestrator.routing.playback.send_modify(|state| state.active = true);
            },
            TaskEvent::Audio(audio) => {
                let generation = orchestrator.routing.playback.borrow().generation;
                let chunks = {
                let mut delivered = self.audio_samples.lock().map_err(|_| furica_executor::Error::Closed)?;
                let mut chunks = Vec::new();
                for samples in audio.samples.chunks(3200) {
                    *delivered += samples.len() as u64;
                    chunks.push(PlaybackChunk { generation, position: furica_executor::playback::PlaybackPosition { item_id: id.to_string(), content_index: 0, played_ms: (*delivered * 1000 / u64::from(audio.sample_rate)) as u32 }, sample_rate: audio.sample_rate, samples: samples.to_vec() });
                }
                chunks
                };
                let (sender, cancel) = orchestrator.delivery.lock().map_err(|_| furica_executor::Error::Closed)?.as_ref().map(|(_, sender, cancel)| (sender.clone(), cancel.clone())).ok_or(furica_executor::Error::Closed)?;
                for chunk in chunks { tokio::select! { biased; _ = cancel.cancelled() => return Err(furica_executor::Error::Cancelled), result = sender.send(chunk) => result.map_err(|_| furica_executor::Error::Closed)? } }
            },
            TaskEvent::Record { sequence, message } => {
                let journal = message.clone();
                orchestrator.database(move |store| store.receive_task(id, sequence, &journal)).await.map_err(|e| furica_executor::Error::State(e.to_string()))?;
                if let (Some(manager), Some(owner)) = (&self.manager, self.owner) {
                    let source = match &message {
                        ModelMessage::Assistant(_) => MessageSource::Model { source: self.model_source.clone().unwrap_or_default() },
                        ModelMessage::User(_) => MessageSource::UserText,
                        _ => MessageSource::Tool { name: None },
                    };
                    let state = if matches!(&message, ModelMessage::Assistant(_)) && self.truncated.swap(false,Ordering::AcqRel) {MessageState::Interrupted} else {MessageState::Complete};
                    manager.append_message(owner, source, message, state)?;
                    orchestrator.receive_messages(manager).await.map_err(|e| furica_executor::Error::State(e.to_string()))?;
                }
                orchestrator.routing.scheduler.acknowledge(id, sequence)?;
            },
            TaskEvent::Model(furica_executor::text_model::ModelEvent::TextDelta { text, .. }) if self.manager.is_some() => {
                orchestrator.emit(json!({"kind":"transcript","task_id":id,"user":false,"text":text,"final_chunk":false}));
            },
            TaskEvent::Result(TaskResult::Model(response)) if self.manager.is_some() => {
                orchestrator.emit(json!({"kind":"transcript","task_id":id,"user":false,"text":response.message.text(),"final_chunk":response.finish_reason != furica_executor::text_model::FinishReason::Truncated}));
            },
            TaskEvent::State(state) => { if self.purpose == "speech" && state.is_terminal() && self.speech_guard.lock().await.is_some() { orchestrator.routing.playback.send_modify(|state| state.active = false); }
            orchestrator.emit(json!({"kind":"task_state","task_id":id,"state":format!("{state:?}")})); },
            TaskEvent::Error(_) => orchestrator.emit(json!({"kind":"error","task_id":id,"code":"task_failed","message":"task execution failed"})),
            _ => (),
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
        let data = self.database(move |store| store.context(owner)).await?;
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
    pub(super) async fn model_task(
        self: &Arc<Self>,
        owner: Option<Uuid>,
        purpose: &'static str,
        mut messages: Vec<ModelMessage>,
        instructions: Option<String>,
        manager: Option<SessionManager>,
    ) -> Result<TaskResult> {
        let state = self.state.lock().await;
        self.usable(&state)?;
        let components = self.components.current();
        let model = components.model_for(purpose).ok_or_else(|| {
            Error::new(
                503,
                "model_unavailable",
                "conversation model is not configured",
            )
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
        let tools = manager.as_ref().map(|manager| {
            Arc::new(super::tools::Tools::new(
                Arc::downgrade(self),
                manager.clone(),
                owner.expect("business task has owner"),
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
            .submit_routed_task_locked(request, owner, purpose, manager)
            .await?;
        drop(state);
        self.wait_routed_task(id, owner).await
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
        self.submit_routed_task_locked(request, owner, purpose, manager)
            .await
    }

    async fn submit_routed_task_locked(
        self: &Arc<Self>,
        request: TaskRequest,
        owner: Option<Uuid>,
        purpose: &'static str,
        manager: Option<SessionManager>,
    ) -> Result<Uuid> {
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
                return Err(Error::new(
                    503,
                    "orchestrator_not_ready",
                    "request context was replaced",
                ));
            }
            self.routing
                .associations
                .lock()
                .map_err(|_| Error::conflict())?
                .retain(|id, _| self.routing.scheduler.query(*id).is_ok());
            self.routing.scheduler.submit(
                request,
                Arc::new(Callback {
                    orchestrator: Arc::downgrade(self),
                    owner,
                    purpose,
                    model_source,
                    manager,
                    audio_samples: StdMutex::new(0),
                    truncated: AtomicBool::new(false),
                    speech_guard: Mutex::new(None),
                }),
            )?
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
                        Error::new(503, "task_failed", "task did not complete successfully")
                    });
            }
            status
                .changed()
                .await
                .map_err(|_| Error::new(503, "task_failed", "task control channel closed"))?;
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
    pub fn steer_task(&self, id: Uuid, instruction: String) -> Result<()> {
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
