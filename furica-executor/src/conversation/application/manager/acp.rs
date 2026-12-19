//! One ACP invocation, owned and polled by the executor task.
use super::*;
use crate::conversation::{AcpUpdate, RunOutcome};

impl Conversation {
    /// Acknowledge the invocation index before starting the agent. The prompt stays in memory.
    pub(crate) fn prepare_selected(
        &self,
        call_id: &str,
        agent_id: &str,
        workspace_id: &str,
        prompt: String,
        tags: &TopicTags,
        slot_available: bool,
    ) -> Result<(Uuid, bool)> {
        let agent = self
            .0
            .agents
            .iter()
            .find(|a| a.id == agent_id)
            .ok_or_else(|| Error::Config("unknown agent id".into()))?;
        let workspace = agent
            .workspaces
            .iter()
            .find(|w| w.id == workspace_id)
            .ok_or_else(|| Error::Config("workspace is not available for this agent".into()))?;
        self.validate_request(call_id, &prompt)?;
        if self.0.shutdown.is_cancelled() {
            return Err(Error::Closed);
        }
        let connections = self.lock_connections()?;
        if self.0.shutdown.is_cancelled() {
            return Err(Error::Closed);
        }

        let mut prompts = self.lock_prompts()?;
        let prompt_hash = self.0.prompt_hasher.hash_one(&prompt);
        if let Some(run) = self.0.data.find_run_by_request(call_id)? {
            if run.prompt_hash != Some(prompt_hash)
                || run.tags != *tags
                || run.workspace != workspace.path
                || (run.agent_id != agent.id && !agent.executor.has_fallback(&run.agent_id))
            {
                return Err(Error::State(
                    "request key reused for different content".into(),
                ));
            }
            return Ok((run.id, false));
        }
        if !slot_available {
            return Err(Error::Busy("task scheduler"));
        }
        let run = self.0.data.change(|d, events| {
            let prepared = d
                .runs
                .iter()
                .filter(|r| r.state == RunState::Prepared)
                .count();
            if connections.len() + prepared >= self.0.limits.max_agent_connections {
                return Err(Error::Busy("agent connections"));
            }
            if d.runs.iter().filter(|r| !r.state.is_terminal()).count() >= self.0.limits.max_runs {
                return Err(Error::Busy("agent runs"));
            }
            let now = now_ms();
            let run = Run {
                id: Uuid::new_v4(),
                tags: tags.clone(),
                agent_id: agent.id.clone(),
                workspace: workspace.path.clone(),
                session_id: None,
                request_key: call_id.to_owned(),
                prompt_hash: Some(prompt_hash),
                state: RunState::Prepared,
                error: None,
                stop_reason: None,
                created_at_ms: now,
                updated_at_ms: now,
                started_at_ms: None,
                finished_at_ms: None,
            };
            prompts.insert(
                run.id,
                PendingPrompt {
                    text: prompt,
                    saved: CancellationToken::new(),
                },
            );
            events.push(JournalEvent::RunChanged { run: run.clone() });
            d.runs.push(run.clone());
            Ok(run)
        })?;
        self.emit(JournalEvent::RunChanged { run: run.clone() });
        Ok((run.id, true))
    }

    pub(crate) async fn execute_prepared(
        &self,
        run_id: Uuid,
        updates: mpsc::UnboundedSender<AcpUpdate>,
    ) -> Result<RunOutcome> {
        let saved = self
            .lock_prompts()?
            .get(&run_id)
            .map(|prompt| prompt.saved.clone())
            .ok_or(Error::Cancelled)?;
        tokio::select! {biased;
            _ = self.0.shutdown.cancelled() => return Err(Error::Cancelled),
            _ = saved.cancelled() => (),
        }
        let (input, inputs) = mpsc::unbounded_channel();
        let (event_tx, mut event_rx) = mpsc::channel(64);
        let (session, executor) = {
            let mut active = self.lock_connections()?;
            let run = self.run(run_id)?;
            if self.0.shutdown.is_cancelled()
                || run.state != RunState::Prepared
                || active.contains_key(&run_id)
            {
                return Err(Error::Cancelled);
            }
            let agent = self
                .agents()
                .iter()
                .find(|a| a.id == run.agent_id)
                .ok_or(Error::Closed)?;
            let session = AgentInvocation {
                id: run_id,
                agent_id: run.agent_id,
                workspace: run.workspace,
            };
            self.0
                .data
                .update_run(run_id, |r| r.state = RunState::Queued)?;
            active.insert(run_id, RunControl { input, updates });
            (session, agent.executor.clone())
        };
        let cancel = self.0.shutdown.child_token();
        let mut summary = String::new();
        let mut future = Box::pin(executor.execute_run(session, inputs, event_tx, cancel));
        let mut record_failed = false;
        let mut result = loop {
            tokio::select! {
                result = &mut future => break result,
                event = event_rx.recv() => match event {
                    Some(event) => {
                        if let Err(error) = self.handle_event(run_id, event, &mut summary) {
                            record_failed=true;
                            break Err(error);
                        }
                    }
                    None => break (&mut future).await,
                },
            }
        };
        drop(future);
        if !record_failed {
            while let Ok(event) = event_rx.try_recv() {
                if let Err(error) = self.handle_event(run_id, event, &mut summary) {
                    result = Err(error);
                    break;
                }
            }
        }

        let failed = result.err().map(|e| e.to_string());
        if let Ok(run) = self.run(run_id)
            && !run.state.is_terminal()
        {
            let message = failed
                .clone()
                .unwrap_or_else(|| "agent exited before completion".into());
            let _ = self.0.data.update_run(run_id, |r| {
                r.interrupt(message);
            });
        }
        if let Some(message) = failed {
            self.emit(JournalEvent::Error {
                run_id: Some(run_id),
                message,
            });
        }
        self.finish_invocation(run_id);
        let run = self.run(run_id)?;
        Ok(RunOutcome {
            state: run.state,
            summary,
            stop_reason: run.stop_reason,
            error: run.error,
        })
    }

    // The scheduler may drop the invocation at shutdown, on timeout, or before the first poll.
    pub(crate) fn abort_invocation(&self, run_id: Uuid) {
        if let Ok(run) = self.run(run_id)
            && !run.state.is_terminal()
        {
            let _ = self.0.data.update_run(run_id, |r| {
                if !r.cancel_before_start("task stopped") {
                    r.interrupt("agent task stopped".into());
                }
            });
        }
        self.finish_invocation(run_id);
    }

    fn finish_invocation(&self, run_id: Uuid) {
        if let Ok(mut prompts) = self.lock_prompts() {
            prompts.remove(&run_id);
        }
        self.cancel_questions_for_run(run_id, QuestionState::Cancelled, false);
        if let Ok(mut active) = self.lock_connections() {
            active.remove(&run_id);
        }
        self.0.idle.notify_waiters();
    }

    fn handle_event(&self, id: Uuid, event: ExecutionEvent, summary: &mut String) -> Result<()> {
        let check_run = |other| {
            if id == other {
                self.run(id)
            } else {
                Err(Error::Protocol("event belongs to another run".into()))
            }
        };
        match event {
            ExecutionEvent::CloseFailed { error } => self.emit(JournalEvent::Error {
                run_id: Some(id),
                message: error,
            }),
            ExecutionEvent::Opened {
                agent_id,
                session_id,
            } => {
                let active = self.lock_connections()?;
                let control = active.get(&id).ok_or(Error::Closed)?;
                if self.run(id)?.state != RunState::Queued {
                    return Ok(());
                }
                if session_id.trim().is_empty() {
                    return Err(Error::Protocol("agent returned an empty sessionId".into()));
                }
                let prompt = self.lock_prompts()?.remove(&id).ok_or(Error::Closed)?.text;
                self.0.data.update_run(id, |r| {
                    r.agent_id = agent_id;
                    r.session_id = Some(session_id);
                    r.mark_running();
                })?;
                control
                    .input
                    .send(ExecutionInput::Prompt { run_id: id, prompt })
                    .map_err(|_| Error::Closed)?;
            }
            ExecutionEvent::Update { run_id, update } => {
                check_run(run_id)?;
                self.emit(JournalEvent::Progress { run_id, update });
            }
            ExecutionEvent::RunFinished { run_id, outcome } => {
                if check_run(run_id)?.state != RunState::Running {
                    return Ok(());
                }
                *summary = outcome.summary.chars().take(8192).collect();
                let run = self.0.data.update_run(run_id, |r| {
                    r.finish(outcome);
                })?;
                self.emit(JournalEvent::RunChanged { run });
                self.cancel_questions_for_run(run_id, QuestionState::Cancelled, true);
                let _ = self.send_input(id, ExecutionInput::Close);
            }
            ExecutionEvent::QuestionAsked { question } => {
                check_run(question.run_id)?;
                self.register_question(question)?;
            }
            ExecutionEvent::QuestionResolved { question_id, state } => {
                self.resolve_question((id, question_id), state, false);
            }
        }
        Ok(())
    }
}
