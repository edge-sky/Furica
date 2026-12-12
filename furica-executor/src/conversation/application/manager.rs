use std::{
    collections::HashMap,
    hash::{BuildHasher, RandomState},
    path::PathBuf,
    sync::{Arc, Mutex, MutexGuard},
    time::Duration,
};

use tokio::sync::{Notify, broadcast, mpsc, watch};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use super::super::domain::TopicTags;
use super::super::domain::{Message, MessageCategory, MessageSource, MessageState};
use super::super::{
    domain::{
        AcpStatus, AgentInvocation, Answer, JournalEvent, Question, QuestionDraft, QuestionState,
        Run, RunState, now_ms,
    },
    ports::{ExecutionEvent, ExecutionInput, Executor},
};
use super::bindings::{AgentBinding, WorkspaceOption};
use super::data::JournalData;
use super::state::Memory;
use crate::text_model::ModelMessage;
use crate::{Error, Result};

#[derive(Clone, Debug)]
pub struct AgentLimits {
    /// Maximum simultaneous agent invocations, including agents closing their transport.
    pub max_agent_connections: usize,
    /// Maximum unfinished runs.
    pub max_runs: usize,
    /// Independent deadline for each pending agent question.
    pub question_timeout: Duration,
}

impl Default for AgentLimits {
    fn default() -> Self {
        Self {
            max_agent_connections: 4,
            max_runs: 32,
            question_timeout: Duration::from_secs(300),
        }
    }
}

#[derive(Clone)]
pub struct Conversation(Arc<Inner>);

type QuestionKey = (Uuid, Uuid);

struct Inner {
    data: Memory,
    delivery_id: Uuid,
    acknowledgements: Mutex<()>,
    agents: Vec<AgentBinding>,
    limits: AgentLimits,
    connections: Mutex<HashMap<Uuid, RunControl>>,
    questions: Mutex<HashMap<QuestionKey, Question>>,
    prompts: Mutex<HashMap<Uuid, PendingPrompt>>,
    prompt_hasher: RandomState,
    shutdown: CancellationToken,
    idle: Notify,
    events: broadcast::Sender<JournalEvent>,
}

mod acp;

struct PendingPrompt {
    text: String,
    saved: CancellationToken,
}

struct RunControl {
    updates: mpsc::UnboundedSender<super::super::AcpUpdate>,
    input: mpsc::UnboundedSender<ExecutionInput>,
}
impl Conversation {
    pub fn new(
        data: JournalData,
        executor: Arc<dyn Executor>,
        workspace: PathBuf,
        limits: AgentLimits,
    ) -> Result<Self> {
        Self::with_agents(
            data,
            vec![AgentBinding {
                id: executor.agent_id().to_owned(),
                description: "Default agent".into(),
                executor,
                workspaces: vec![WorkspaceOption {
                    id: "default".into(),
                    description: "Default workspace".into(),
                    path: workspace,
                }],
            }],
            limits,
        )
    }

    pub fn with_agents(
        data: JournalData,
        agents: Vec<AgentBinding>,
        limits: AgentLimits,
    ) -> Result<Self> {
        let data = Memory::new(data)?;
        let (events, _) = broadcast::channel(128);
        Ok(Self(Arc::new(Inner {
            data,
            delivery_id: Uuid::new_v4(),
            acknowledgements: Mutex::new(()),
            agents,
            limits,
            connections: Mutex::new(HashMap::new()),
            questions: Mutex::new(HashMap::new()),
            prompts: Mutex::new(HashMap::new()),
            prompt_hasher: RandomState::new(),
            shutdown: CancellationToken::new(),
            idle: Notify::new(),
            events,
        })))
    }

    /// Immutable candidates supplied by the orchestrator for model selection.
    pub fn agents(&self) -> &[AgentBinding] {
        &self.0.agents
    }

    #[cfg(test)]
    pub fn snapshot(&self) -> Result<JournalData> {
        self.0.data.snapshot()
    }

    /// Identity of this runtime's ordered orchestrator message stream.
    pub fn delivery_id(&self) -> Uuid {
        self.0.delivery_id
    }
    /// The oldest unacknowledged group. Reading never removes it.
    pub fn pending_messages(&self) -> Result<Option<(u64, Vec<JournalEvent>)>> {
        self.0.data.pending_messages()
    }
    /// Confirm orchestrator receipt of one group. Executor does not perform storage I/O.
    /// This releases a save barrier. Only an admitted ACP task can open an agent.
    pub fn acknowledge_messages(&self, sequence: u64) -> Result<()> {
        let _serial = self
            .0
            .acknowledgements
            .lock()
            .map_err(|_| Error::State("acknowledgement lock poisoned".into()))?;
        let pending = self.0.data.pending_messages()?;
        self.0.data.acknowledge_messages(sequence)?;
        if let Some((n, events)) = pending
            && n == sequence
        {
            for event in events {
                if let JournalEvent::RunChanged { run } = event
                    && run.state == RunState::Prepared
                    && let Some(prompt) = self.lock_prompts()?.get(&run.id)
                {
                    prompt.saved.cancel();
                }
            }
        }
        Ok(())
    }
    /// A wake-up hint only. Drain pending_messages; this notification may coalesce.
    pub fn messages_available(&self) -> watch::Receiver<u64> {
        self.0.data.subscribe()
    }
    pub fn main_history(&self) -> Result<Vec<ModelMessage>> {
        self.0.data.main_history()
    }
    pub fn append_message(
        &self,
        source: MessageSource,
        message: ModelMessage,
        state: MessageState,
    ) -> Result<Message> {
        self.append_sourced_message(source, message, state, None, TopicTags::default())
    }
    /// Preserve the producer's identifier so live output can join its stored message.
    pub fn append_sourced_message(
        &self,
        source: MessageSource,
        message: ModelMessage,
        state: MessageState,
        source_id: Option<String>,
        tags: TopicTags,
    ) -> Result<Message> {
        self.0.data.append_model(
            source,
            message,
            state,
            source_id,
            tags,
            MessageCategory::Record,
        )
    }
    /// Publish the category with the first record so a pending decision cannot appear as a reply.
    pub fn append_input(
        &self,
        source: MessageSource,
        message: ModelMessage,
        category: MessageCategory,
    ) -> Result<Message> {
        self.0.data.append_model(
            source,
            message,
            MessageState::Complete,
            None,
            TopicTags::default(),
            category,
        )
    }
    pub fn annotate_message(
        &self,
        id: Uuid,
        category: MessageCategory,
        tags: std::collections::BTreeSet<String>,
    ) -> Result<()> {
        self.0.data.annotate_message(id, category, tags)
    }
    pub fn route_message(
        &self,
        id: Uuid,
        category: MessageCategory,
        tags: TopicTags,
        route: super::super::domain::MessageRoute,
    ) -> Result<()> {
        self.0.data.label_message(id, category, tags, Some(route))
    }
    pub fn subscribe(&self) -> broadcast::Receiver<JournalEvent> {
        self.0.events.subscribe()
    }

    pub fn run(&self, id: Uuid) -> Result<Run> {
        self.0.data.get_run(id)
    }

    pub fn question(&self, id: Uuid) -> Result<Question> {
        let pending = self.lock_questions()?;
        let mut matches = pending.values().filter(|q| q.id == id);
        let question = matches
            .next()
            .ok_or_else(|| Error::NotFound(id.to_string()))?;
        if matches.next().is_some() {
            return Err(Error::State(
                "question id is ambiguous without run id".into(),
            ));
        }
        Ok(question.clone())
    }

    pub fn recent_runs(&self, limit: usize) -> Result<Vec<Run>> {
        self.0.data.recent_runs(limit)
    }

    pub async fn agent_history(&self, id: Uuid) -> Result<Vec<serde_json::Value>> {
        let run = self.run(id)?;
        if !run.state.is_terminal() {
            return Err(Error::State("agent run is still active".into()));
        }
        let session_id = run
            .session_id
            .as_deref()
            .ok_or_else(|| Error::State("agent did not return a sessionId".into()))?;
        let agent = self
            .agents()
            .iter()
            .find(|agent| {
                (agent.id == run.agent_id || agent.executor.has_fallback(&run.agent_id))
                    && agent
                        .workspaces
                        .iter()
                        .any(|workspace| workspace.path == run.workspace)
            })
            .ok_or_else(|| Error::Config("original agent or workspace is unavailable".into()))?;
        agent
            .executor
            .load_history(&run.agent_id, &run.workspace, session_id)
            .await
    }

    pub fn status(&self, id: Uuid) -> Result<AcpStatus> {
        Ok(AcpStatus {
            run: self.run(id)?,
            pending_questions: self
                .lock_questions()?
                .values()
                .filter(|q| q.run_id == id)
                .cloned()
                .collect(),
        })
    }
    pub fn answer(&self, question_id: Uuid, answer: Answer) -> Result<Question> {
        self.answer_run(self.question(question_id)?.run_id, question_id, answer)
    }
    pub(crate) fn answer_run(
        &self,
        run_id: Uuid,
        question_id: Uuid,
        answer: Answer,
    ) -> Result<Question> {
        if self.0.shutdown.is_cancelled() {
            return Err(Error::Closed);
        }
        let mut questions = self.lock_questions()?;
        let key = (run_id, question_id);
        let entry = questions
            .get(&key)
            .cloned()
            .ok_or_else(|| Error::State("question is not pending for this run".into()))?;
        if entry.expires_at_ms <= now_ms() {
            drop(questions);
            self.expire_question(key);
            return Err(Error::State("question has expired".into()));
        }
        let mut question = entry.clone();
        question.validate_answer(&answer)?;
        let state = answer.state();
        if let Err(error) = self.send_input(
            entry.run_id,
            ExecutionInput::Answer {
                question_id,
                answer: answer.clone(),
            },
        ) {
            if matches!(error, Error::Closed) {
                questions.remove(&key);
                drop(questions);
                self.emit(JournalEvent::QuestionResolved {
                    run_id: entry.run_id,
                    question_id,
                    state: QuestionState::Cancelled,
                });
            }
            return Err(error);
        }
        questions.remove(&key);
        question.resolve(state, Some(answer));
        drop(questions);
        self.emit(JournalEvent::QuestionResolved {
            run_id: entry.run_id,
            question_id,
            state,
        });
        Ok(question)
    }

    pub fn cancel_run(&self, id: Uuid) -> Result<Run> {
        let active = self.lock_connections()?;
        let run = self.run(id)?;
        if matches!(run.state, RunState::Prepared | RunState::Queued) {
            let run = self.0.data.update_run(id, |r| {
                r.cancel_before_start("cancelled before prompt");
            })?;
            if let Some(prompt) = self.lock_prompts()?.remove(&id) {
                prompt.saved.cancel();
            }
            if let Some(control) = active.get(&id) {
                let _ = control.input.send(ExecutionInput::Close);
            }
            return Ok(run);
        }
        if run.state == RunState::Running {
            active
                .get(&id)
                .ok_or(Error::Closed)?
                .input
                .send(ExecutionInput::CancelRun { run_id: id })
                .map_err(|_| Error::Closed)?;
        }
        Ok(run)
    }
    pub async fn shutdown(&self, timeout: Duration) -> Result<()> {
        self.0.shutdown.cancel();
        self.lock_prompts()?.clear();
        self.0.data.change(|d, events| {
            for run in &mut d.runs {
                if run.cancel_before_start("runtime stopped") {
                    events.push(JournalEvent::RunChanged { run: run.clone() });
                }
            }
            Ok(())
        })?;
        tokio::time::timeout(timeout, async {
            loop {
                let notified = self.0.idle.notified();
                tokio::pin!(notified);
                // Register before inspecting the condition to avoid lost wakes.
                notified.as_mut().enable();
                if self.lock_connections()?.is_empty() {
                    return Ok(());
                }
                notified.await;
            }
        })
        .await
        .map_err(|_| Error::Timeout("execution shutdown"))?
    }

    fn register_question(&self, draft: QuestionDraft) -> Result<()> {
        if self.run(draft.run_id)?.state != RunState::Running {
            return self.send_input(
                draft.run_id,
                ExecutionInput::Answer {
                    question_id: draft.id,
                    answer: Answer::Cancel,
                },
            );
        }
        let now = now_ms();
        let expires_at_ms = now.saturating_add(self.question_timeout_ms());
        let question = Question {
            id: draft.id,
            tool_call_id: None,
            updated_at_ms: now,
            run_id: draft.run_id,
            kind: draft.kind,
            state: QuestionState::Pending,
            answer: None,
            created_at_ms: now,
            expires_at_ms,
            resolved_at_ms: None,
        };
        let key = (question.run_id, question.id);
        {
            let mut questions = self.lock_questions()?;
            if questions.contains_key(&key) {
                return Err(Error::Protocol("duplicate pending question".into()));
            }
            questions.insert(key, question.clone());
        }
        self.emit(JournalEvent::QuestionAsked {
            question: question.clone(),
        });
        self.schedule_expiry(key, expires_at_ms);
        Ok(())
    }

    fn resolve_question(
        &self,
        key: QuestionKey,
        state: QuestionState,
        notify_agent: bool,
    ) -> Option<Question> {
        let mut question = self.lock_questions().ok()?.remove(&key)?;
        let question_id = question.id;
        question.resolve(state, None);
        if notify_agent {
            let _ = self.send_input(
                question.run_id,
                ExecutionInput::Answer {
                    question_id,
                    answer: Answer::Cancel,
                },
            );
        }
        self.emit(JournalEvent::QuestionResolved {
            run_id: question.run_id,
            question_id,
            state,
        });
        Some(question)
    }

    fn expire_question(&self, key: QuestionKey) {
        let expired = self
            .lock_questions()
            .ok()
            .and_then(|questions| {
                questions
                    .get(&key)
                    .map(|entry| entry.expires_at_ms <= now_ms())
            })
            .unwrap_or(false);
        if expired {
            self.resolve_question(key, QuestionState::Expired, true);
        }
    }

    fn schedule_expiry(&self, key: QuestionKey, expires_at_ms: u64) {
        if tokio::runtime::Handle::try_current().is_err() {
            return;
        }
        let weak = Arc::downgrade(&self.0);
        let delay = expires_at_ms.saturating_sub(now_ms());
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(delay)).await;
            if let Some(inner) = weak.upgrade() {
                Conversation(inner).expire_question(key);
            }
        });
    }

    fn cancel_questions_for_run(&self, run_id: Uuid, state: QuestionState, notify_agent: bool) {
        let ids: Vec<QuestionKey> = self
            .lock_questions()
            .map(|questions| {
                questions
                    .iter()
                    .filter(|(_, entry)| entry.run_id == run_id)
                    .map(|(id, _)| *id)
                    .collect()
            })
            .unwrap_or_default();
        for id in ids {
            self.resolve_question(id, state, notify_agent);
        }
    }

    fn send_input(&self, run_id: Uuid, input: ExecutionInput) -> Result<()> {
        let active = self.lock_connections()?;
        let control = active
            .get(&run_id)
            .ok_or_else(|| Error::State("agent run is not connected".into()))?;
        control.input.send(input).map_err(|_| Error::Closed)
    }

    fn validate_request(&self, call_id: &str, prompt: &str) -> Result<()> {
        // Model call IDs allow 256 bytes plus an optional task UUID and separator.
        if call_id.trim().is_empty() || call_id.len() > 256 + 37 {
            return Err(Error::Config("invalid task call id".into()));
        }
        if prompt.trim().is_empty() || prompt.len() > 64 * 1024 {
            return Err(Error::Config("invalid task prompt".into()));
        }
        Ok(())
    }

    fn question_timeout_ms(&self) -> u64 {
        u64::try_from(self.0.limits.question_timeout.as_millis()).unwrap_or(u64::MAX)
    }

    fn lock_connections(&self) -> Result<MutexGuard<'_, HashMap<Uuid, RunControl>>> {
        self.0
            .connections
            .lock()
            .map_err(|_| Error::State("ACP connections lock poisoned".into()))
    }

    fn lock_prompts(&self) -> Result<MutexGuard<'_, HashMap<Uuid, PendingPrompt>>> {
        self.0
            .prompts
            .lock()
            .map_err(|_| Error::State("prompt lock poisoned".into()))
    }
    fn lock_questions(&self) -> Result<MutexGuard<'_, HashMap<QuestionKey, Question>>> {
        self.0
            .questions
            .lock()
            .map_err(|_| Error::State("pending questions lock poisoned".into()))
    }

    fn emit(&self, event: JournalEvent) {
        use super::super::AcpUpdate;
        let task_event = match &event {
            JournalEvent::Progress { run_id, .. } => Some((*run_id, AcpUpdate::Progress)),
            JournalEvent::QuestionAsked { question } => Some((
                question.run_id,
                AcpUpdate::Question(Box::new(question.clone())),
            )),
            JournalEvent::QuestionResolved {
                run_id,
                question_id,
                ..
            } => Some((
                *run_id,
                AcpUpdate::Resolved {
                    question_id: *question_id,
                },
            )),
            _ => None,
        };
        if let Some((run_id, update)) = task_event
            && let Ok(active) = self.lock_connections()
            && let Some(control) = active.get(&run_id)
        {
            let _ = control.updates.send(update);
        }
        let _ = self.0.events.send(event);
    }
}
