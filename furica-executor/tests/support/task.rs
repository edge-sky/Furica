use furica_executor::{
    Error, Result,
    conversation::{
        AgentInvocation, Answer, ExecutionEvent, ExecutionInput, Executor, PermissionOption,
        PermissionOptionKind, QuestionDraft, QuestionKind, RunOutcome, RunState,
    },
};
use std::sync::{Arc, Mutex};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;
#[derive(Default)]
pub(crate) struct FakeState {
    pub(crate) disconnect: CancellationToken,
    pub(crate) fail_close: std::sync::atomic::AtomicBool,
    pub(crate) cleanup_complete: CancellationToken,
    /// (session id, run id, prompt)
    pub(crate) prompts: Mutex<Vec<(Uuid, Uuid, String)>>,
    pub(crate) answers: Mutex<Vec<(Uuid, Answer)>>,
    pub(crate) pending: Mutex<Option<(Uuid, Uuid)>>,
    pub(crate) ask_on_prompt: Mutex<bool>,
    pub(crate) hold_runs: Mutex<bool>,
    pub(crate) closes: Mutex<usize>,
}

pub(crate) struct FakeExecutor {
    state: Arc<FakeState>,
}

impl FakeExecutor {
    pub(crate) fn new() -> (Self, Arc<FakeState>) {
        let state = Arc::new(FakeState::default());
        (
            Self {
                state: state.clone(),
            },
            state,
        )
    }
}

#[async_trait::async_trait]
impl Executor for FakeExecutor {
    fn agent_id(&self) -> &str {
        "fake-agent"
    }
    async fn execute_run(
        &self,
        session: AgentInvocation,
        mut inputs: mpsc::UnboundedReceiver<ExecutionInput>,
        events: mpsc::Sender<ExecutionEvent>,
        cancel: CancellationToken,
    ) -> Result<()> {
        events
            .send(ExecutionEvent::Opened {
                session_id: format!("remote-{}", session.id),
                agent_id: session.agent_id.clone(),
            })
            .await
            .map_err(|_| Error::Closed)?;
        loop {
            tokio::select! {
                _ = cancel.cancelled() => return Ok(()),
                _ = self.state.disconnect.cancelled() => return Err(Error::Protocol("connection lost".into())),
                input = inputs.recv() => match input {
                    Some(ExecutionInput::Prompt { run_id, prompt }) => {
                        self.state
                            .prompts
                            .lock()
                            .unwrap()
                            .push((session.id, run_id, prompt));
                        let ask = *self.state.ask_on_prompt.lock().unwrap();
                        let hold = *self.state.hold_runs.lock().unwrap();
                        if ask {
                            let question_id = Uuid::new_v4();
                            *self.state.pending.lock().unwrap() = Some((run_id, question_id));
                            events
                                .send(ExecutionEvent::QuestionAsked {
                                    question: QuestionDraft {
                                        source_tool_call_id:None,
                                        id: question_id,
                                        run_id,
                                        kind: QuestionKind::Permission {
                                            title: "Run tool".into(),
                                            summary: None,
                                            options: vec![PermissionOption {
                                                id: "allow".into(),
                                                name: "Allow once".into(),
                                                kind: PermissionOptionKind::AllowOnce,
                                            }],
                                        },
                                    },
                                })
                                .await
                                .map_err(|_| Error::Closed)?;
                        } else if !hold {
                            events
                                .send(ExecutionEvent::RunFinished {
                                    run_id,
                                    outcome: outcome(RunState::Completed, "done"),
                                })
                                .await
                                .map_err(|_| Error::Closed)?;
                        }
                    }
                    Some(ExecutionInput::Answer { question_id, answer }) => {
                        let state = answer.state();
                        self.state
                            .answers
                            .lock()
                            .unwrap()
                            .push((question_id, answer));
                        let pending = self.state.pending.lock().unwrap().take();
                        if let Some((run_id, expected)) = pending
                            && expected == question_id
                        {
                            events
                                .send(ExecutionEvent::QuestionResolved { question_id, state })
                                .await
                                .map_err(|_| Error::Closed)?;
                            events
                                .send(ExecutionEvent::RunFinished {
                                    run_id,
                                    outcome: outcome(RunState::Completed, "answered"),
                                })
                                .await
                                .map_err(|_| Error::Closed)?;
                        }
                    }
                    Some(ExecutionInput::CancelRun { run_id }) => {
                        events
                            .send(ExecutionEvent::RunFinished {
                                run_id,
                                outcome: outcome(RunState::Cancelled, "cancelled"),
                            })
                            .await
                            .map_err(|_| Error::Closed)?;
                    }
                    Some(ExecutionInput::Close) => {
                        *self.state.closes.lock().unwrap() += 1;
                        if self.state.fail_close.load(std::sync::atomic::Ordering::Acquire) {
                            events.send(ExecutionEvent::CloseFailed { error: "cleanup rejected".into() }).await.map_err(|_| Error::Closed)?;
                            self.state.cleanup_complete.cancelled().await;
                        }
                        return Ok(());
                    }
                    None => return Ok(()),
                },
            }
        }
    }
}

pub(crate) fn outcome(state: RunState, summary: &str) -> RunOutcome {
    RunOutcome {
        state,
        summary: summary.into(),
        stop_reason: Some("end_turn".into()),
        error: None,
    }
}
