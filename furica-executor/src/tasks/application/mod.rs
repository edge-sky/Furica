//! One worker per complete request; control state never contains business sessions.
use super::{TaskCallback, TaskEvent, TaskRequest, TaskResult, TaskSnapshot, TaskState, TaskTools};
use crate::{
    Error, Result,
    playback::PlaybackPosition,
    text_model::{self, FinishReason, ModelMessage},
};
use std::{
    collections::{HashMap, VecDeque},
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::sync::{Notify, watch};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

enum Steering {
    Message(ModelMessage),
    Input(Uuid),
}

struct Entry {
    snapshot: watch::Sender<TaskSnapshot>,
    cancel: CancellationToken,
    steering: Mutex<Option<VecDeque<Steering>>>,
    acknowledged: watch::Sender<u64>,
    produced: Mutex<u64>,
    tools: Option<Arc<dyn TaskTools>>,
    played: watch::Sender<u32>,
    delivered: Mutex<(u32, u64)>,
    control: bool,
    speech: bool,
    output_stopped: CancellationToken,
    created: std::time::Instant,
    done: Notify,
}

#[derive(Clone)]
pub struct TaskScheduler {
    entries: Arc<Mutex<HashMap<Uuid, Arc<Entry>>>>,
    capacity: usize,
    capacity_changed: watch::Sender<()>,
}
impl TaskScheduler {
    /// Bound active tasks and retained snapshots. On admission the oldest terminal snapshot may be evicted.
    pub fn new(capacity: usize) -> Result<Self> {
        if capacity == 0 {
            return Err(Error::Config("task capacity must be positive".into()));
        }
        Ok(Self {
            entries: Arc::new(Mutex::new(HashMap::new())),
            capacity,
            capacity_changed: watch::channel(()).0,
        })
    }
    pub fn submit(&self, request: TaskRequest, callback: Arc<dyn TaskCallback>) -> Result<Uuid> {
        self.admit(request, callback, false)
    }

    /// A reserved slot lets a routing decision run while ordinary workers are occupied.
    pub fn submit_control(
        &self,
        request: TaskRequest,
        callback: Arc<dyn TaskCallback>,
    ) -> Result<Uuid> {
        self.admit(request, callback, true)
    }

    fn admit(
        &self,
        request: TaskRequest,
        callback: Arc<dyn TaskCallback>,
        control: bool,
    ) -> Result<Uuid> {
        let speech = matches!(&request, TaskRequest::Synthesize { .. });
        let (timeout, tools) = match &request {
            TaskRequest::Generate {
                request,
                model,
                tools,
                max_messages,
                max_context_bytes,
                max_rounds,
                timeout,
            } => {
                if *max_rounds == 0 {
                    return Err(Error::Config("invalid task round limit".into()));
                }
                text_model::validate_request(
                    request,
                    model.continuation_source(),
                    *max_messages,
                    *max_context_bytes,
                )?;
                if !request.tools.is_empty() && tools.is_none() {
                    return Err(Error::Config("task tools have no executor".into()));
                }
                (*timeout, tools.clone())
            }
            TaskRequest::Transcribe { timeout, .. } | TaskRequest::Synthesize { timeout, .. } => {
                (*timeout, None)
            }
        };
        if timeout.is_zero() {
            return Err(Error::Config("invalid task timeout".into()));
        }
        let (snapshot, _) = watch::channel(TaskSnapshot {
            state: TaskState::Running,
            result: None,
            error: None,
        });
        let (acknowledged, _) = watch::channel(0);
        let (played, _) = watch::channel(0);
        let entry = Arc::new(Entry {
            snapshot,
            cancel: CancellationToken::new(),
            steering: Mutex::new(Some(VecDeque::new())),
            acknowledged,
            produced: Mutex::new(0),
            tools,
            played,
            delivered: Mutex::new((0, 0)),
            control,
            speech,
            output_stopped: CancellationToken::new(),
            created: std::time::Instant::now(),
            done: Notify::new(),
        });
        let id = Uuid::new_v4();
        {
            let mut entries = self.entries.lock().map_err(|_| Error::Closed)?;
            let lane = entries.iter().filter(|(_, e)| e.control == control);
            let capacity = if control { 1 } else { self.capacity };
            if lane.clone().count() >= capacity {
                let oldest = lane
                    .filter(|(_, entry)| entry.snapshot.borrow().state.is_terminal())
                    .min_by_key(|(_, entry)| entry.created)
                    .map(|(id, _)| *id);
                match oldest {
                    Some(id) => {
                        entries.remove(&id);
                    }
                    None => return Err(Error::Busy("task scheduler")),
                }
            }
            entries.insert(id, entry.clone());
        }
        let capacity_changed = self.capacity_changed.clone();
        tokio::spawn(async move {
            let result = tokio::select! { biased;
                _ = entry.cancel.cancelled() => Err(Error::Cancelled),
                result = tokio::time::timeout(timeout, execute(id, request, callback.as_ref(), &entry)) => result.unwrap_or(Err(Error::Timeout("complete request"))),
            };
            let (state, response, error) = match result {
                Ok(response) => (TaskState::Completed, Some(response), None),
                Err(Error::Cancelled) => (TaskState::Cancelled, None, None),
                Err(error) => (TaskState::Failed, None, Some(error.to_string())),
            };
            entry.cancel.cancel();
            if let Ok(mut queue) = entry.steering.lock() {
                *queue = None;
            }
            // Terminal delivery is bounded independently of request cancellation.
            let terminal = async {
                if let Some(response) = &response {
                    callback
                        .event(id, TaskEvent::Result(response.clone()))
                        .await?;
                }
                if let Some(error) = &error {
                    callback.event(id, TaskEvent::Error(error.clone())).await?;
                }
                callback.event(id, TaskEvent::State(state)).await
            };
            let delivered = tokio::time::timeout(Duration::from_secs(5), terminal).await;
            let (state, error) = if matches!(delivered, Ok(Ok(()))) {
                (state, error)
            } else {
                (TaskState::Failed, Some("terminal callback failed".into()))
            };
            entry.snapshot.send_replace(TaskSnapshot {
                state,
                result: response,
                error,
            });
            if !control {
                capacity_changed.send_replace(());
            }
            entry.done.notify_waiters();
        });
        Ok(id)
    }
    /// Subscribe before admission so a concurrent completion cannot be missed.
    pub fn capacity_changes(&self) -> watch::Receiver<()> {
        self.capacity_changed.subscribe()
    }

    fn entry(&self, id: Uuid) -> Result<Arc<Entry>> {
        self.entries
            .lock()
            .map_err(|_| Error::Closed)?
            .get(&id)
            .cloned()
            .ok_or_else(|| Error::NotFound("task".into()))
    }
    pub fn query(&self, id: Uuid) -> Result<TaskSnapshot> {
        Ok(self.entry(id)?.snapshot.borrow().clone())
    }
    pub fn subscribe(&self, id: Uuid) -> Result<watch::Receiver<TaskSnapshot>> {
        Ok(self.entry(id)?.snapshot.subscribe())
    }
    pub fn cancel(&self, id: Uuid) -> Result<()> {
        let entry = self.entry(id)?;
        if !entry.snapshot.borrow().state.is_terminal() {
            entry.cancel.cancel();
        }
        Ok(())
    }
    pub fn steer(&self, id: Uuid, instruction: String) -> Result<()> {
        if instruction.trim().is_empty() || instruction.len() > 64 * 1024 {
            return Err(Error::Config("invalid steering instruction".into()));
        }
        self.enqueue_steering(id, Steering::Message(ModelMessage::User(instruction)))
    }
    /// Orchestrator events enter as context, rather than impersonating user input.
    pub fn steer_context(&self, id: Uuid, context: serde_json::Value) -> Result<()> {
        if crate::text_model::json_size(&context) > 64 * 1024 {
            return Err(Error::Config("invalid steering context".into()));
        }
        self.enqueue_steering(
            id,
            Steering::Message(ModelMessage::ExecutionContext(context)),
        )
    }
    pub fn steer_input(&self, id: Uuid, input: Uuid) -> Result<()> {
        self.enqueue_steering(id, Steering::Input(input))
    }

    fn enqueue_steering(&self, id: Uuid, instruction: Steering) -> Result<()> {
        let entry = self.entry(id)?;
        let mut queue = entry.steering.lock().map_err(|_| Error::Closed)?;
        if entry.snapshot.borrow().state.is_terminal() || entry.cancel.is_cancelled() {
            return Err(Error::State("task has ended".into()));
        }
        let queue = queue
            .as_mut()
            .ok_or_else(|| Error::State("task has ended".into()))?;
        if queue.len() >= 32 {
            return Err(Error::Busy("task steering"));
        }
        queue.push_back(instruction);
        Ok(())
    }
    /// Stop only synthesis/output waiting. Never marks a request Cancelled or
    /// fabricates playback progress to satisfy its completion condition.
    pub fn interrupt_speech(&self, id: Uuid) -> Result<()> {
        let entry = self.entry(id)?;
        if !entry.speech {
            return Err(Error::State("task is not speech synthesis".into()));
        }
        entry.output_stopped.cancel();
        Ok(())
    }
    pub fn acknowledge(&self, id: Uuid, sequence: u64) -> Result<()> {
        let entry = self.entry(id)?;
        let produced = *entry.produced.lock().map_err(|_| Error::Closed)?;
        let previous = *entry.acknowledged.borrow();
        if sequence != produced || sequence < previous {
            return Err(Error::State("invalid task record acknowledgement".into()));
        }
        entry.acknowledged.send_replace(sequence);
        Ok(())
    }
    pub async fn playback(&self, id: Uuid, position: PlaybackPosition) -> Result<()> {
        let entry = self.entry(id)?;
        if let Some(tools) = &entry.tools {
            return tools.playback(position).await;
        }
        let (rate, samples) = *entry.delivered.lock().map_err(|_| Error::Closed)?;
        if position.item_id != id.to_string()
            || position.content_index != 0
            || rate == 0
            || u64::from(position.played_ms) > samples * 1000 / u64::from(rate)
        {
            return Err(Error::State("invalid task playback position".into()));
        }
        entry.played.send_if_modified(|played| {
            if *played < position.played_ms {
                *played = position.played_ms;
                true
            } else {
                false
            }
        });
        Ok(())
    }
    pub fn forget(&self, id: Uuid) -> Result<()> {
        let mut entries = self.entries.lock().map_err(|_| Error::Closed)?;
        if !entries
            .get(&id)
            .ok_or_else(|| Error::NotFound("task".into()))?
            .snapshot
            .borrow()
            .state
            .is_terminal()
        {
            return Err(Error::State("task is still running".into()));
        }
        entries.remove(&id);
        Ok(())
    }
    pub async fn cancel_all(&self) -> Result<()> {
        let entries: Vec<_> = self
            .entries
            .lock()
            .map_err(|_| Error::Closed)?
            .values()
            .cloned()
            .collect();
        for entry in &entries {
            entry.cancel.cancel();
        }
        for entry in entries {
            loop {
                let done = entry.done.notified();
                tokio::pin!(done);
                done.as_mut().enable();
                if entry.snapshot.borrow().state.is_terminal() {
                    break;
                }
                done.await;
            }
        }
        Ok(())
    }
}

async fn record(
    id: Uuid,
    message: ModelMessage,
    callback: &dyn TaskCallback,
    entry: &Entry,
) -> Result<()> {
    let sequence = {
        let mut produced = entry.produced.lock().map_err(|_| Error::Closed)?;
        *produced += 1;
        *produced
    };
    let mut acknowledged = entry.acknowledged.subscribe();
    callback
        .event(id, TaskEvent::Record { sequence, message })
        .await?;
    while *acknowledged.borrow_and_update() < sequence {
        acknowledged.changed().await.map_err(|_| Error::Closed)?;
    }
    Ok(())
}

async fn execute(
    id: Uuid,
    task: TaskRequest,
    callback: &dyn TaskCallback,
    entry: &Entry,
) -> Result<TaskResult> {
    callback
        .event(id, TaskEvent::State(TaskState::Running))
        .await?;
    let (mut request, model, tools, max_messages, max_context_bytes, max_rounds) = match task {
        TaskRequest::Transcribe {
            utterance,
            model,
            max_utterance,
            max_text_bytes,
            ..
        } => {
            return crate::stt::transcribe(
                model.as_ref(),
                utterance,
                max_utterance,
                max_text_bytes,
                entry.cancel.clone(),
            )
            .await
            .map(TaskResult::Transcript);
        }
        TaskRequest::Synthesize {
            text,
            model,
            sample_rate,
            max_audio,
            max_text_bytes,
            ..
        } => {
            let synthesis = async {
                crate::tts::synthesize_with_events(
                    model.as_ref(),
                    text,
                    sample_rate,
                    max_audio,
                    max_text_bytes,
                    entry.cancel.clone(),
                    |audio| {
                        if let Ok(mut delivered) = entry.delivered.lock() {
                            delivered.0 = audio.sample_rate;
                            delivered.1 += audio.samples.len() as u64;
                        }
                        callback.event(id, TaskEvent::Audio(audio))
                    },
                )
                .await?;
                let (rate, samples) = *entry.delivered.lock().map_err(|_| Error::Closed)?;
                let target = (samples * 1000 / u64::from(rate)) as u32;
                let mut played = entry.played.subscribe();
                while *played.borrow_and_update() < target {
                    played.changed().await.map_err(|_| Error::Closed)?;
                }
                Ok(TaskResult::SpeechFinished)
            };
            return tokio::select! { biased;
                _ = entry.output_stopped.cancelled() => Ok(TaskResult::SpeechInterrupted { played_ms: *entry.played.borrow() }),
                result = synthesis => result,
            };
        }
        TaskRequest::Generate {
            request,
            model,
            tools,
            max_messages,
            max_context_bytes,
            max_rounds,
            ..
        } => (
            request,
            model,
            tools,
            max_messages,
            max_context_bytes,
            max_rounds,
        ),
    };
    let source = model.continuation_source();
    let mut history = VecDeque::new();
    load_input(
        &mut request,
        &mut history,
        callback,
        None,
        source,
        max_messages,
        max_context_bytes,
    )
    .await?;
    for _ in 0..max_rounds {
        // Tool exchanges and accepted inputs take precedence over recalled history.
        let used = text_model::validate_request(&request, source, max_messages, max_context_bytes)?;
        let mut history_bytes: usize = history.iter().map(text_model::message_size).sum();
        while history.len() + request.messages.len() >= max_messages
            || history_bytes > max_context_bytes - used
        {
            let oldest = history
                .pop_front()
                .ok_or(Error::Busy("pipeline conversation context"))?;
            history_bytes -= text_model::message_size(&oldest);
        }
        let mut turn = request.clone();
        turn.messages.splice(..0, history.iter().cloned());
        let response = text_model::generate_with_events(
            model.as_ref(),
            turn,
            max_messages,
            max_context_bytes,
            entry.cancel.clone(),
            |event| callback.event(id, TaskEvent::Model(event)),
        )
        .await?;
        let assistant = ModelMessage::Assistant(response.message.clone());
        record(id, assistant.clone(), callback, entry).await?;
        request.messages.push(assistant);
        if response.finish_reason == FinishReason::ToolCalls {
            let mut tool_context: Vec<_> =
                history.iter().chain(&request.messages).cloned().collect();
            for call in response.message.tool_calls().cloned() {
                let value = tools
                    .as_ref()
                    .ok_or_else(|| Error::State("task has no tool executor".into()))?
                    .invoke_with_context(call.clone(), entry.cancel.clone(), &tool_context)
                    .await?;
                let result = ModelMessage::ToolResult {
                    call_id: call.call_id,
                    result: value,
                };
                record(id, result.clone(), callback, entry).await?;
                tool_context.push(result.clone());
                request.messages.push(result);
            }
        }
        // Steering enters only after the model call and its complete tool exchange.
        let instructions: Vec<_> = {
            let mut queue = entry.steering.lock().map_err(|_| Error::Closed)?;
            let instructions: Vec<_> = queue.as_mut().ok_or(Error::Closed)?.drain(..).collect();
            if response.finish_reason != FinishReason::ToolCalls && instructions.is_empty() {
                *queue = None;
            }
            instructions
        };
        let has_steering = !instructions.is_empty();
        for instruction in instructions {
            match instruction {
                Steering::Message(message) => {
                    record(id, message.clone(), callback, entry).await?;
                    request.messages.push(message);
                }
                Steering::Input(input) => {
                    load_input(
                        &mut request,
                        &mut history,
                        callback,
                        Some(input),
                        model.continuation_source(),
                        max_messages,
                        max_context_bytes,
                    )
                    .await?
                }
            }
        }
        if has_steering {
            callback.event(id, TaskEvent::SteeringApplied).await?;
            if let Some(context) = callback.steering_context(id).await? {
                let message = ModelMessage::ExecutionContext(context);
                record(id, message.clone(), callback, entry).await?;
                request.messages.push(message);
            }
        }
        if response.finish_reason != FinishReason::ToolCalls && !has_steering {
            return Ok(TaskResult::Model(response));
        }
    }
    Err(Error::Busy("task model rounds"))
}

/// The callback returns optional historical messages followed by the required target.
async fn load_input(
    request: &mut text_model::ModelRequest,
    history: &mut VecDeque<ModelMessage>,
    callback: &dyn TaskCallback,
    input: Option<Uuid>,
    source: &str,
    max_messages: usize,
    max_bytes: usize,
) -> Result<()> {
    let used = text_model::validate_request(request, source, max_messages, max_bytes)?;
    let available = max_messages.saturating_sub(request.messages.len() + 1);
    let mut loaded = callback
        .load_context(input, available, max_bytes - used)
        .await?;
    if let Some(target) = loaded.pop() {
        history.extend(loaded);
        request.messages.push(target);
    }
    Ok(())
}
