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
    task_id: Arc<std::sync::OnceLock<Uuid>>,
    output: Option<Arc<super::output::AnswerOutput>>,
    speech: Option<(String, u64)>,
    truncated: AtomicBool,
    speech_guard: Mutex<Option<tokio::sync::OwnedMutexGuard<()>>>,
}
#[async_trait]
impl TaskCallback for Callback {
    async fn steering_context(&self, _id: Uuid) -> furica_executor::Result<Option<Value>> {
        let Some(output) = &self.output else {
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
            TaskEvent::Model(furica_executor::text_model::ModelEvent::Finished { reason, .. }) => {
                self.truncated.store(reason == furica_executor::text_model::FinishReason::Truncated, Ordering::Release);
            }
            TaskEvent::State(furica_executor::tasks::TaskState::Running) if self.speech.is_some() => {
                let serial = orchestrator.routing.output_serial.lock().await;
                let (text, generation) = self.speech.as_ref().unwrap();
                let answer = self.output.as_ref().unwrap();
                let stopped = answer.interrupted.load(Ordering::Acquire)
                    || answer.generation.load(Ordering::Acquire) != *generation;
                {
                    let mut speeches = orchestrator.routing.speeches.lock().map_err(|_| furica_executor::Error::Closed)?;
                    if speeches.len() >= orchestrator.config().limits.channel_capacity {
                        let old = speeches.iter().find(|(_, s)| s.terminal && s.recorded_ms.is_some()).map(|(id, _)| *id);
                        if let Some(old) = old { speeches.remove(&old); }
                    }
                    speeches.insert(id, super::output::SpeechDelivery {
                        answer: answer.clone(), generation: *generation, text: text.clone(),
                        generated_samples: 0, sample_rate: 16000, played_ms: 0,
                        stopped, terminal: false, recorded_ms: None,
                    });
                }
                if stopped {
                    orchestrator.routing.scheduler.interrupt_speech(id)?;
                    orchestrator.save_unheard().await.map_err(failure)?;
                } else {
                    drop(serial);
                    let guard = orchestrator.routing.speech.clone().lock_owned().await;
                    *self.speech_guard.lock().await = Some(guard);
                    if !answer.interrupted.load(Ordering::Acquire)
                        && answer.generation.load(Ordering::Acquire) == *generation {
                        orchestrator.routing.playback.send_modify(|state| state.active = true);
                    }
                }
            }
            TaskEvent::Audio(audio) => {
                let chunks = {
                    let mut speeches = orchestrator.routing.speeches.lock().map_err(|_| furica_executor::Error::Closed)?;
                    let speech = speeches.get_mut(&id).ok_or(furica_executor::Error::Closed)?;
                    if speech.stopped { return Ok(()); }
                    let mut chunks = Vec::new();
                    for samples in audio.samples.chunks(3200) {
                        speech.generated_samples += samples.len() as u64;
                        speech.sample_rate = audio.sample_rate;
                        chunks.push(PlaybackChunk { generation: speech.generation,
                            position: furica_executor::playback::PlaybackPosition {
                                item_id: id.to_string(), content_index: 0,
                                played_ms: (speech.generated_samples * 1000 / u64::from(audio.sample_rate)) as u32,
                            }, sample_rate: audio.sample_rate, samples: samples.to_vec() });
                    }
                    chunks
                };
                let (queue, cancel) = orchestrator.delivery.lock().map_err(|_| furica_executor::Error::Closed)?
                    .as_ref().map(|(_, queue, cancel)| (queue.clone(), cancel.clone())).ok_or(furica_executor::Error::Closed)?;
                for chunk in chunks {
                    tokio::select! { biased;
                        _ = cancel.cancelled() => return Err(furica_executor::Error::Cancelled),
                        result = queue.send(chunk) => result?,
                    }
                }
            }
            TaskEvent::Record { sequence, message } => {
                let journal = message.clone();
                orchestrator.database(move |store| store.receive_task(id, sequence, &journal)).await.map_err(failure)?;
                if self.purpose != "subtask" && let (Some(manager), Some(owner)) = (&self.manager, self.owner) {
                    let already_saved = if let (Some(output), ModelMessage::User(text)) = (&self.output, &message) {
                        let mut pending = output.steered.lock().await;
                        if pending.front() == Some(text) { pending.pop_front(); true } else { false }
                    } else { false };
                    if !already_saved {
                        let source = match &message {
                            ModelMessage::Assistant(_) => MessageSource::Model { source: self.model_source.clone().unwrap_or_default() },
                            ModelMessage::User(_) => MessageSource::UserText,
                            _ => MessageSource::Tool { name: None },
                        };
                        let state = if matches!(&message, ModelMessage::Assistant(_)) && self.truncated.swap(false,Ordering::AcqRel) { MessageState::Interrupted } else { MessageState::Complete };
                        manager.append_message(owner, source, message, state)?;
                        orchestrator.receive_messages(manager).await.map_err(failure)?;
                    }
                }
                orchestrator.routing.scheduler.acknowledge(id, sequence)?;
            }
            TaskEvent::SteeringApplied => {
                if let Some(answer) = &self.output {
                    orchestrator.resume_answer(answer).await.map_err(failure)?;
                }
            }
            TaskEvent::Model(furica_executor::text_model::ModelEvent::TextDelta { text, .. }) => {
                if let Some(output) = &self.output && self.speech.is_none() {
                    let _serial = orchestrator.routing.output_serial.lock().await;
                    if !output.interrupted.load(Ordering::Acquire) {
                        orchestrator.emit(json!({"kind":"transcript","task_id":id,"generation":output.generation.load(Ordering::Acquire),"user":false,"text":text,"final_chunk":false}));
                    }
                }
            }
            TaskEvent::Result(TaskResult::Model(response)) => {
                if let Some(output) = &self.output {
                    let _serial = orchestrator.routing.output_serial.lock().await;
                    if !output.interrupted.load(Ordering::Acquire) {
                        orchestrator.emit(json!({"kind":"transcript","task_id":id,"generation":output.generation.load(Ordering::Acquire),"user":false,"text":response.message.text(),"final_chunk":response.finish_reason != furica_executor::text_model::FinishReason::Truncated}));
                        let mut recent = orchestrator.routing.recent.lock().await;
                        recent.push_back(ModelMessage::Assistant(response.message));
                        while recent.len() > 20 { recent.pop_front(); }
                    }
                }
            }
            TaskEvent::State(state) => {
                if let Some((_, generation)) = &self.speech && state.is_terminal() {
                    {
                        let mut speeches = orchestrator.routing.speeches.lock().map_err(|_| furica_executor::Error::Closed)?;
                        if let Some(speech) = speeches.get_mut(&id) { speech.terminal = true; }
                        if speeches.get(&id).is_some_and(|s| !s.stopped) { speeches.remove(&id); }
                    }
                    let guard = self.speech_guard.lock().await.take();
                    if guard.is_some() {
                        orchestrator.routing.playback.send_modify(|state| {
                            if state.generation == *generation { state.active = false; }
                        });
                    }
                    drop(guard);
                }
                orchestrator.emit(json!({"kind":"task_state","task_id":id,"state":format!("{state:?}")}));
            }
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
        messages: Vec<ModelMessage>,
        instructions: Option<String>,
        manager: Option<SessionManager>,
    ) -> Result<TaskResult> {
        let id = self
            .submit_model_task(owner, purpose, messages, instructions, manager)
            .await?;
        self.wait_routed_task(id, owner).await
    }
    pub(super) async fn submit_model_task(
        self: &Arc<Self>,
        owner: Option<Uuid>,
        purpose: &'static str,
        mut messages: Vec<ModelMessage>,
        instructions: Option<String>,
        manager: Option<SessionManager>,
    ) -> Result<Uuid> {
        let state = self.state.lock().await;
        self.usable(&state)?;
        let components = self.components.current();
        let model_purpose = match purpose {
            "event" => "route",
            "subtask" => "reply",
            purpose => purpose,
        };
        let model = components.model_for(model_purpose).ok_or_else(|| {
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
        let output = if matches!(purpose, "reply" | "clarify") {
            if self.primary_task()?.is_some() {
                return Err(Error::conflict());
            }
            Some(self.new_answer(owner.ok_or_else(Error::conflict)?).await?)
        } else {
            None
        };
        let task_id = output
            .as_ref()
            .map(|o| o.task_id.clone())
            .unwrap_or_else(|| Arc::new(std::sync::OnceLock::new()));
        let tools = manager.as_ref().map(|manager| {
            Arc::new(super::tools::Tools::new(
                Arc::downgrade(self),
                manager.clone(),
                owner.expect("business task has owner"),
                task_id.clone(),
                output.clone(),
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
            .submit_routed_task_locked(request, owner, purpose, manager, output.clone(), task_id)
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
                    task_id,
                    output,
                    speech,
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
