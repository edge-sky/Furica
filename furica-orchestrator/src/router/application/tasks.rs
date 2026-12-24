use super::*;
use async_trait::async_trait;
use furica_executor::{
    conversation::{MessageCategory, MessageSource, MessageState, TopicTags},
    tasks::{TaskCallback, TaskEvent, TaskRequest, TaskResult, TaskSnapshot},
    text_model::{ModelMessage, ModelRequest},
};
use std::sync::Weak;
use tokio::sync::oneshot;

pub(in crate::router) struct Submission {
    pub id: Uuid,
    done: oneshot::Receiver<TaskSnapshot>,
}

struct Callback {
    orchestrator: Weak<Router>,
    purpose: Purpose,
    done: StdMutex<Option<oneshot::Sender<TaskSnapshot>>>,
    cancelled: CancellationToken,
    model_source: Option<String>,
    manager: Option<Conversation>,
    tags: TopicTags,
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
        let classify = self.purpose == Purpose::Route;
        let initial_main = self.purpose == Purpose::Main && steering.is_none();
        let loaded_memory = host
            .database(move |s| s.load_memory(input, classify, initial_main, &seen, limit, bytes))
            .await
            .map_err(|e| furica_executor::Error::State(e.to_string()))?;
        let target_category = loaded_memory.target_category;
        let has_long_term = loaded_memory.has_long_term;
        let deferred_pending_injections = loaded_memory.deferred_pending_injections;
        let mut records = loaded_memory.messages;
        if self.purpose == Purpose::Main
            && let Some((_, target)) = records.last_mut()
        {
            let task = *self.task_id.get().ok_or(furica_executor::Error::Closed)?;
            if !host
                .resolve_question_context(task, target)
                .map_err(|e| furica_executor::Error::State(e.to_string()))?
            {
                return if steering.is_some() {
                    Ok(Vec::new())
                } else {
                    Err(furica_executor::Error::Cancelled)
                };
            }
            if !deferred_pending_injections.is_empty() {
                host.database(move |s| s.consume_pending_injections(&deferred_pending_injections))
                    .await
                    .map_err(|e| furica_executor::Error::State(e.to_string()))?;
            }
            if target_category == MessageCategory::UserInput
                && let Some(answer) = &self.output.answer
            {
                answer.record_user_input(input, steering.is_none());
            }
        }
        let mut messages = Vec::with_capacity(records.len());
        for (id, m) in records {
            if let Some(id) = id {
                loaded.insert(id);
            }
            messages.push(m);
        }
        if steering.is_none()
            && self.purpose == Purpose::Main
            && let Some(answer) = &self.output.answer
            && let Some(unheard) = host
                .unheard_context(&answer.tags)
                .map_err(|e| furica_executor::Error::State(e.to_string()))?
        {
            let position = usize::from(has_long_term);
            messages.insert(position, ModelMessage::ExecutionContext(unheard));
        }
        Ok(messages)
    }
    fn steering_prompt(&self, text: String, created_at_ms: u64) -> furica_executor::Result<String> {
        use crate::prompts::application::{local_timezone, user_input};
        user_input(&text, created_at_ms, &local_timezone())
            .map_err(|e| furica_executor::Error::State(e.to_string()))
    }
    async fn steering_context(&self, _id: Uuid) -> furica_executor::Result<Option<Value>> {
        let Some(answer) = &self.output.answer else {
            return Ok(None);
        };
        let orchestrator = self
            .orchestrator
            .upgrade()
            .ok_or(furica_executor::Error::Closed)?;
        orchestrator
            .unheard_context(&answer.tags)
            .map_err(|e| furica_executor::Error::State(e.to_string()))
    }
    async fn event(&self, id: Uuid, event: TaskEvent) -> furica_executor::Result<()> {
        let orchestrator = self
            .orchestrator
            .upgrade()
            .ok_or(furica_executor::Error::Closed)?;
        orchestrator.executor_event(self, id, event).await
    }
    async fn tool_request(
        &self,
        id: Uuid,
        call: furica_executor::text_model::ToolCall,
        history: &[ModelMessage],
    ) -> furica_executor::Result<Value> {
        let router = self
            .orchestrator
            .upgrade()
            .ok_or(furica_executor::Error::Closed)?;
        let receipt = router
            .tool_request(id, call, history, self.output.answer.as_ref(), &self.tags)
            .await;
        Ok(receipt.unwrap_or_else(|error| json!({"error":error.message,"code":error.code})))
    }

    fn settled(&self, id: Uuid, snapshot: &TaskSnapshot) {
        if let Some(router) = self.orchestrator.upgrade() {
            router.settled(self, id, snapshot);
        }
    }
}

impl Router {
    async fn executor_event(
        self: &Arc<Self>,
        task: &Callback,
        id: Uuid,
        event: TaskEvent,
    ) -> furica_executor::Result<()> {
        let failure = |e: Error| furica_executor::Error::State(e.to_string());
        if matches!(
            &event,
            TaskEvent::State(furica_executor::tasks::TaskState::Running)
        ) {
            let _ = task.task_id.set(id);
        }
        // Never persist raw coprocessing model output into task_runs before domain filtering.
        let persist_task_event = match &event {
            TaskEvent::State(_) | TaskEvent::Error(_) => true,
            TaskEvent::Result(_) => !task.purpose.is_coprocessing(),
            _ => false,
        };
        if persist_task_event {
            let persisted = event.clone();

            let purpose = task.purpose.name();
            self.database(move |store| store.task_event(id, purpose, &persisted))
                .await
                .map_err(failure)?;
        }
        match event {
            TaskEvent::Acp(update) => {
                let manager = task
                    .manager
                    .as_ref()
                    .ok_or(furica_executor::Error::Closed)?;
                self.acp_update(id, manager, &task.tags, update)
                    .map_err(failure)?;
            }
            TaskEvent::Model(furica_executor::text_model::ModelEvent::Finished {
                reason, ..
            }) => {
                task.truncated.store(
                    reason == furica_executor::text_model::FinishReason::Truncated,
                    Ordering::Release,
                );
            }
            TaskEvent::Record { sequence, message } => {
                // Keep scheduler acknowledgement without writing raw coprocessing output into task_records.
                if !task.purpose.is_coprocessing() {
                    let message = super::tools::journal_message(message);
                    let journal = message.clone();
                    self.database(move |store| store.receive_task(id, sequence, &journal))
                        .await
                        .map_err(failure)?;
                    if task.purpose == Purpose::Main
                        && let Some(manager) = &task.manager
                    {
                        let source = match &message {
                            ModelMessage::Assistant(_) => MessageSource::Model {
                                source: task.model_source.clone().unwrap_or_default(),
                            },
                            ModelMessage::User(_) => MessageSource::UserText,
                            _ => MessageSource::Tool { name: None },
                        };
                        let state = if matches!(&message, ModelMessage::Assistant(_))
                            && task.truncated.swap(false, Ordering::AcqRel)
                        {
                            MessageState::Interrupted
                        } else {
                            MessageState::Complete
                        };
                        let stream_id = (task.purpose == Purpose::Main
                            && matches!(&message, ModelMessage::Assistant(_)))
                        .then(|| task.output.recorded_reply_id(id));
                        let record = manager.append_sourced_message(
                            source,
                            message,
                            state,
                            stream_id,
                            task.output
                                .answer
                                .as_ref()
                                .map(|a| a.tags.clone())
                                .unwrap_or_default(),
                        )?;
                        task.loaded.lock().await.insert(record.id);
                        if record.role == furica_executor::conversation::MessageRole::Assistant {
                            *task
                                .last_assistant
                                .lock()
                                .map_err(|_| furica_executor::Error::Closed)? = Some(record.id);
                        }
                        self.receive_messages(manager).await.map_err(failure)?;
                    }
                }
                self.routing.scheduler.acknowledge(id, sequence)?;
            }
            TaskEvent::Result(TaskResult::Model(response)) if task.purpose == Purpose::Main => {
                let output = task
                    .output
                    .answer
                    .as_ref()
                    .ok_or(furica_executor::Error::Closed)?;
                let input = task
                    .last_assistant
                    .lock()
                    .map_err(|_| furica_executor::Error::Closed)?
                    .ok_or(furica_executor::Error::Closed)?;
                let manager = task
                    .manager
                    .as_ref()
                    .ok_or(furica_executor::Error::Closed)?;
                manager.annotate_message(
                    input,
                    MessageCategory::ExecutionResult,
                    output.tags.clone(),
                )?;
                self.receive_messages(manager).await.map_err(failure)?;
                let _ = output.result_message.set(input);
                output.completed_reply.store(
                    response.finish_reason == furica_executor::text_model::FinishReason::Complete
                        && !output.interrupted.load(Ordering::Acquire),
                    Ordering::Release,
                );
                task.output
                    .receive(self, id, TaskEvent::Result(TaskResult::Model(response)))
                    .await?;
            }
            TaskEvent::Error(_)
                if matches!(
                    task.purpose,
                    Purpose::Subtask { .. } | Purpose::Acp { .. } | Purpose::Query { .. }
                ) => {}
            _ if task.purpose.is_coprocessing() => {}
            output => task.output.receive(self, id, output).await?,
        }
        Ok(())
    }
}
impl Router {
    pub(in crate::router) async fn main_context(&self) -> Result<Conversation> {
        let mut main = self.routing.main.lock().await;
        if let Some(context) = main.as_ref() {
            return Ok(context.manager.clone());
        }
        let data = self.database(|store| store.runtime_context()).await?;
        let components = self.components.current();
        let manager = Conversation::with_agents(
            data,
            components.agents.clone(),
            components.config.agent_limits(),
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
                let saved = super::delivery::receive(&copy, store.clone(), serial.clone()).await;
                let _ = Self::storage_change(&healthy, &events, saved);
            }
        });
        *main = Some(MainContext {
            manager: manager.clone(),
            cancel,
            receiver: worker,
        });
        Ok(manager)
    }
    pub(super) async fn submit_model_task(
        self: &Arc<Self>,
        purpose: Purpose,
        messages: Vec<ModelMessage>,
        instructions: Option<String>,
        conversation: Option<(Conversation, TopicTags)>,
        input: Option<Uuid>,
    ) -> Result<Submission> {
        self.submit_model_task_with_title(purpose, messages, instructions, conversation, input, None)
            .await
    }

    pub(super) async fn submit_model_task_with_title(
        self: &Arc<Self>,
        purpose: Purpose,
        mut messages: Vec<ModelMessage>,
        instructions: Option<String>,
        conversation: Option<(Conversation, TopicTags)>,
        input: Option<Uuid>,
        title: Option<String>,
    ) -> Result<Submission> {
        let state = self.state.lock().await;
        self.usable(&state)?;
        let components = self.components.current();
        let model_purpose = match purpose {
            Purpose::Route => "route",
            Purpose::Main
            | Purpose::Subtask { .. }
            | Purpose::MemoryReview
            | Purpose::AttentionMaintenance => "reply",
            _ => return Err(Error::conflict()),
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
        let output = if purpose == Purpose::Main {
            if self.primary_task()?.is_some() {
                return Err(Error::conflict());
            }
            let (_, tags) = conversation.as_ref().ok_or_else(Error::conflict)?;
            Some(self.new_answer(tags.clone()).await?)
        } else {
            None
        };
        let task_id = output
            .as_ref()
            .map(|o| o.task_id.clone())
            .unwrap_or_else(|| Arc::new(std::sync::OnceLock::new()));
        let definitions = conversation
            .as_ref()
            .map(|(manager, _)| self.tool_definitions(manager, output.is_some()))
            .unwrap_or_default();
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
            max_messages: limits.max_history_messages,
            max_context_bytes: limits.max_context_bytes,
            max_rounds: if purpose.is_coprocessing() {
                1
            } else {
                32
            },
            timeout: Duration::from_millis(limits.inference_timeout_ms),
        };
        let task = self
            .submit_routed_task_locked(
                request,
                purpose,
                conversation,
                output.clone(),
                task_id,
                input,
                title,
            )
            .await?;
        if let Some(output) = output {
            let _ = output.task_id.set(task.id);
            *self.routing.primary.lock().map_err(|_| Error::conflict())? = Some(output);
        }
        Ok(task)
    }
    pub(in crate::router) async fn submit_routed_task(
        self: &Arc<Self>,
        request: TaskRequest,
        purpose: Purpose,
    ) -> Result<Submission> {
        self.submit_routed_task_with_title(request, purpose, None)
            .await
    }

    pub(in crate::router) async fn submit_routed_task_with_title(
        self: &Arc<Self>,
        request: TaskRequest,
        purpose: Purpose,
        title: Option<String>,
    ) -> Result<Submission> {
        let state = self.state.lock().await;
        self.usable(&state)?;
        let context = match &request {
            TaskRequest::Acp {
                conversation,
                operation,
            } => {
                let tags = match operation {
                    furica_executor::tasks::AcpOperation::Run { tags, .. } => tags.clone(),
                    _ => TopicTags::default(),
                };
                Some((conversation.clone(), tags))
            }
            _ => None,
        };
        self.submit_routed_task_locked(
            request,
            purpose,
            context,
            None,
            Arc::new(std::sync::OnceLock::new()),
            None,
            title,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) async fn submit_routed_task_locked(
        self: &Arc<Self>,
        request: TaskRequest,
        purpose: Purpose,
        conversation: Option<(Conversation, TopicTags)>,
        output: Option<Arc<super::output::AnswerOutput>>,
        task_id: Arc<std::sync::OnceLock<Uuid>>,
        input: Option<Uuid>,
        title: Option<String>,
    ) -> Result<Submission> {
        let background_title = purpose.is_background().then(|| {
            let fallback = match (purpose, &request) {
                (Purpose::Subtask { .. }, _) => "后台子任务",
                (Purpose::Acp { .. }, _) => "Agent 执行任务",
                (
                    Purpose::Query { .. },
                    TaskRequest::Acp {
                        operation: furica_executor::tasks::AcpOperation::Status { .. },
                        ..
                    },
                ) => "查询 Agent 执行状态",
                (
                    Purpose::Query { .. },
                    TaskRequest::Acp {
                        operation: furica_executor::tasks::AcpOperation::PublicHistory { .. },
                        ..
                    },
                ) => "获取 Agent 执行结果",
                (Purpose::Query { .. }, _) => "查询 Agent 任务",
                (Purpose::MemoryReview, _) => "整理长期记忆",
                (Purpose::AttentionMaintenance, _) => "整理关注事项",
                _ => "后台任务",
            };
            let secrets = crate::configuration::application::items::secret_values(
                &self.components.current().config,
            );
            background_task_title(title.as_deref(), &secrets, fallback)
        });
        let (manager, tags) = conversation.unzip();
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
        let (sender, done) = oneshot::channel();
        let id = {
            if let Some(manager) = &manager
                && !self
                    .routing
                    .main
                    .lock()
                    .await
                    .as_ref()
                    .is_some_and(|active| active.manager.delivery_id() == manager.delivery_id())
            {
                return Err(Error::retryable(
                    "orchestrator_not_ready",
                    "request context was replaced",
                ));
            }
            let callback = Arc::new(Callback {
                orchestrator: Arc::downgrade(self),
                done: StdMutex::new(Some(sender)),
                cancelled: self.components.current().cancelled.clone(),
                purpose,
                model_source,
                tags: tags.unwrap_or_default(),
                manager,
                task_id,
                output: super::output::TaskOutput::new(output, speech),
                input,
                loaded: Mutex::new(Default::default()),
                last_assistant: StdMutex::new(None),
                truncated: AtomicBool::new(false),
            });
            if purpose == Purpose::Route {
                self.routing.scheduler.submit_control(request, callback)
            } else {
                self.routing.scheduler.submit(request, callback)
            }
            .map_err(|error| match error {
                furica_executor::Error::Busy("task scheduler") if purpose == Purpose::Main => {
                    Error::retryable("scheduler_full", "task scheduler is full")
                }
                other => other.into(),
            })?
        };
        let mut associations = self
            .routing
            .associations
            .lock()
            .map_err(|_| Error::conflict())?;
        associations.retain(|id, _| self.routing.scheduler.subscribe(*id).is_ok());
        associations.insert(id, purpose);
        drop(associations);
        if let Some(title) = background_title {
            let changed = {
                let mut tasks = self
                    .routing
                    .background_tasks
                    .lock()
                    .map_err(|_| Error::conflict())?;
                let before = tasks.len();
                tasks.retain(|task_id, _| {
                    self.routing
                        .scheduler
                        .query(*task_id)
                        .is_ok_and(|snapshot| !snapshot.state.is_terminal())
                });
                let pruned = tasks.len() != before;
                let inserted = if self
                    .routing
                    .scheduler
                    .query(id)
                    .is_ok_and(|snapshot| !snapshot.state.is_terminal())
                    && !tasks.contains_key(&id)
                {
                    let order = self
                        .routing
                        .background_task_order
                        .fetch_add(1, Ordering::Relaxed);
                    tasks.insert(id, BackgroundTaskRecord { order, title });
                    true
                } else {
                    false
                };
                pruned || inserted
            };
            if changed {
                self.emit(json!({"kind": "background_tasks_changed"}));
            }
        }
        Ok(Submission { id, done })
    }

    // Only the scheduler's committed terminal state may advance a conversation.
    fn settled(self: &Arc<Self>, task: &Callback, id: Uuid, snapshot: &TaskSnapshot) {
        if task.purpose.is_background() {
            if let Ok(mut tasks) = self.routing.background_tasks.lock() {
                tasks.remove(&id);
            }
            self.emit(json!({"kind": "background_tasks_changed"}));
        }
        let cancelled = task.cancelled.clone();
        let router = self.clone();
        match task.purpose {
            Purpose::Route
            | Purpose::MemoryReview
            | Purpose::AttentionMaintenance
            | Purpose::Recognition
            | Purpose::History => {
                if let Ok(mut sender) = task.done.lock()
                    && let Some(sender) = sender.take()
                {
                    let _ = sender.send(snapshot.clone());
                }
            }
            Purpose::Main => {
                self.forward_unanswered(id);
                let (Some(output), Some(manager)) =
                    (task.output.answer.clone(), task.manager.clone())
                else {
                    return;
                };
                let completed = snapshot.state == furica_executor::tasks::TaskState::Completed;
                tokio::spawn(async move {
                    if router.accepting().is_ok() {
                        let review_cancel = cancelled.clone();
                        cancelled
                            .run_until_cancelled(router.finish_main(
                                id,
                                output,
                                manager,
                                completed,
                                review_cancel,
                            ))
                            .await;
                    }
                });
            }
            purpose @ (Purpose::Subtask { .. } | Purpose::Acp { .. } | Purpose::Query { .. }) => {
                if matches!(purpose, Purpose::Acp { .. }) {
                    self.close_questions(id);
                }
                let snapshot = snapshot.clone();
                let task_tags = match purpose {
                    Purpose::Query { run_id, .. } => task
                        .manager
                        .as_ref()
                        .and_then(|manager| manager.run(run_id).ok())
                        .map(|run| run.tags)
                        .unwrap_or_default(),
                    _ => task.tags.clone(),
                };
                tokio::spawn(async move {
                    if router.accepting().is_ok()
                        && let Some(Err(error)) = cancelled
                            .run_until_cancelled(
                                router.background_completed(purpose, id, snapshot, task_tags),
                            )
                            .await
                        && !cancelled.is_cancelled()
                    {
                        router.emit(json!({"kind":"error","code":error.code,"task_id":id}));
                    }
                });
            }
            Purpose::Speech => (),
        }
    }

    pub(in crate::router) async fn wait_routed_task(&self, task: Submission) -> Result<TaskResult> {
        let snapshot = task
            .done
            .await
            .map_err(|_| Error::retryable("task_failed", "task control channel closed"))?;
        let _ = self.routing.scheduler.forget(task.id);
        self.routing
            .associations
            .lock()
            .map_err(|_| Error::conflict())?
            .remove(&task.id);
        snapshot
            .result
            .filter(|_| snapshot.state == furica_executor::tasks::TaskState::Completed)
            .ok_or_else(|| Error::retryable("task_failed", "task did not complete successfully"))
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
    pub(crate) fn background_tasks(&self) -> Result<Vec<BackgroundTask>> {
        let mut tasks = self
            .routing
            .background_tasks
            .lock()
            .map_err(|_| Error::conflict())?;
        tasks.retain(|id, _| {
            self.routing
                .scheduler
                .query(*id)
                .is_ok_and(|snapshot| !snapshot.state.is_terminal())
        });
        let mut active: Vec<(u64, String)> = tasks
            .values()
            .map(|record| (record.order, record.title.clone()))
            .collect();
        active.sort_by_key(|(order, _)| *order);
        Ok(active
            .into_iter()
            .map(|(_, title)| BackgroundTask { title })
            .collect())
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
            .copied();
        match purpose {
            Some(Purpose::Subtask { .. }) => (),
            None => return Err(Error::new("not_found", "task does not exist")),
            _ => return Err(Error::conflict()),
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
    pub(in crate::router) async fn stop_routed_tasks(&self) -> Result<()> {
        self.cancel_idle_timer();
        self.routing.scheduler.cancel_all().await?;
        self.routing
            .questions
            .lock()
            .map_err(|_| Error::conflict())?
            .clear();
        *self.routing.primary.lock().map_err(|_| Error::conflict())? = None;
        *self.routing.output.lock().map_err(|_| Error::conflict())? = None;
        self.routing
            .speeches
            .lock()
            .map_err(|_| Error::conflict())?
            .clear();
        let had_background = {
            let mut tasks = self
                .routing
                .background_tasks
                .lock()
                .map_err(|_| Error::conflict())?;
            let had = !tasks.is_empty();
            tasks.clear();
            had
        };
        if had_background {
            self.emit(json!({"kind": "background_tasks_changed"}));
        }
        let main = self.routing.main.lock().await.take();
        if let Some(MainContext {
            manager,
            cancel,
            receiver,
        }) = main
        {
            cancel.cancel();
            let _ = receiver.await;
            manager.shutdown(Duration::from_secs(10)).await?;
            self.receive_messages(&manager).await?;
            let stream = manager.delivery_id();
            self.database(move |store| store.finish_delivery(stream))
                .await?;
        }
        Ok(())
    }
}

impl Router {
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
            Purpose::Speech,
            None,
            Some(answer),
            Arc::new(std::sync::OnceLock::new()),
            None,
            None,
        )
        .await
        .map(|task| task.id)
    }
}
