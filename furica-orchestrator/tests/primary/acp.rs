use super::*;
use furica_executor::conversation::{
    AgentInvocation, Answer, ExecutionEvent, ExecutionInput, Executor, MessageRoute,
    PermissionOption, PermissionOptionKind, QuestionDraft, QuestionKind, RunOutcome, RunState,
};
use tokio::sync::Notify;

struct Agent {
    question_id: Uuid,
    permission: bool,
    ask: Notify,
    history: Notify,
    answers: Mutex<Vec<(Uuid, Answer)>>,
}

#[async_trait]
impl Executor for Agent {
    fn agent_id(&self) -> &str {
        "test-agent"
    }

    async fn load_history(
        &self,
        _: &str,
        _: &std::path::Path,
        _: &str,
    ) -> furica_executor::Result<Vec<Value>> {
        self.history.notified().await;
        Ok(vec![
            json!({"sessionUpdate":"agent_thought_chunk","content":{"text":"private trace"}}),
            json!({"sessionUpdate":"agent_message_chunk","content":{"text":"public replay"}}),
        ])
    }

    async fn execute_run(
        &self,
        session: AgentInvocation,
        mut input: mpsc::UnboundedReceiver<ExecutionInput>,
        events: mpsc::Sender<ExecutionEvent>,
        cancel: CancellationToken,
    ) -> furica_executor::Result<()> {
        let run_id = session.id;
        let send = |event| async {
            events
                .send(event)
                .await
                .map_err(|_| furica_executor::Error::Closed)
        };
        send(ExecutionEvent::Opened {
            agent_id: session.agent_id,
            session_id: "remote".into(),
        })
        .await?;
        let state = loop {
            let command = tokio::select! {
                _=cancel.cancelled()=>return Ok(()),
                command=input.recv()=>command,
                _=self.ask.notified()=>{
                    let kind=if self.permission {
                        QuestionKind::Permission{
                            title:"user only".into(),summary:Some("permission details".into()),
                            options:vec![PermissionOption{id:"once".into(),name:"Allow once".into(),kind:PermissionOptionKind::AllowOnce}]}
                    } else {
                        QuestionKind::Elicitation{message:"project code?".into(),schema:json!({"type":"object","properties":{"code":{"type":"string"}},"required":["code"]})}
                    };
                    send(ExecutionEvent::QuestionAsked{question:QuestionDraft{id:self.question_id,run_id,kind,source_tool_call_id:None}}).await?;
                    continue;
                }
            };
            match command {
                Some(ExecutionInput::Prompt { prompt, .. }) => {
                    assert_eq!(prompt, "private input");
                    send(ExecutionEvent::Update {
                        run_id,
                        update: json!({"text":"private progress"}),
                    })
                    .await?;
                }
                Some(ExecutionInput::Answer {
                    question_id,
                    answer,
                }) => {
                    self.answers.lock().unwrap().push((question_id, answer));
                    break RunState::Completed;
                }
                Some(ExecutionInput::CancelRun { .. }) => break RunState::Cancelled,
                _ => return Ok(()),
            }
        };
        send(ExecutionEvent::RunFinished {
            run_id,
            outcome: RunOutcome {
                state,
                summary: "public summary".into(),
                stop_reason: None,
                error: None,
            },
        })
        .await?;
        Ok(())
    }
}

struct Session {
    host: Arc<Orchestrator>,
    agent: Arc<Agent>,
    model: Arc<Controlled>,
    turns: mpsc::UnboundedReceiver<Turn>,
    events: broadcast::Receiver<Value>,
    run: Uuid,
}

fn receipt(turn: &Turn, call: &str) -> Value {
    turn.request
        .messages
        .iter()
        .find_map(|m| match m {
            ModelMessage::ToolResult { call_id, result } if call_id == call => Some(result.clone()),
            _ => None,
        })
        .unwrap()
}

async fn start(path: &std::path::Path, permission: bool) -> Session {
    let agent = Arc::new(Agent {
        question_id: Uuid::new_v4(),
        permission,
        ask: Notify::new(),
        history: Notify::new(),
        answers: Mutex::new(vec![]),
    });
    let (send, mut turns) = mpsc::unbounded_channel();
    let model = Arc::new(Controlled {
        calls: Mutex::new(vec![]),
        turns: send,
        background: Mutex::new(Some(json!({"tags":["test"],"retain":false}))),
    });
    let host = support::model_orchestrator(
        path,
        support::config(path),
        model.clone(),
        agent.clone(),
        false,
    )
    .await;
    let mut events = host.subscribe();
    host.input("start run".into()).await.unwrap();
    let parent = primary(&host).await;
    next(&mut turns).await.send(support::tool(
        "prepare_run",
        "start",
        json!({"prompt":"private input"}),
    ));
    let turn = next(&mut turns).await;
    let accepted = receipt(&turn, "start");
    let run: Uuid = serde_json::from_value(accepted["run_id"].clone()).unwrap();
    assert_eq!(
        accepted,
        json!({"accepted":true,"run_id":run,"task_id":run})
    );
    assert_eq!(
        event(&mut events, "task_progress").await["task_id"],
        run.to_string()
    );
    turn.answer("submitted");
    terminal(&host, parent).await;
    assert_eq!(host.task(run).unwrap().state, TaskState::Running);
    let tasks = host.task_page(0, 20).await.unwrap();
    assert!(
        tasks
            .as_array()
            .unwrap()
            .iter()
            .any(|t| t["task_id"] == run.to_string() && t["purpose"] == "acp")
    );
    let events = host.subscribe();
    Session {
        host,
        agent,
        model,
        turns,
        events,
        run,
    }
}

async fn answer_result(
    host: &Orchestrator,
    turns: &mut mpsc::UnboundedReceiver<Turn>,
    key: &str,
    expected: &str,
) {
    let turn = next(turns).await;
    let task = primary(host).await;
    let Some(ModelMessage::ExecutionContext(data)) = turn.request.messages.last() else {
        panic!("expected Main to receive the background result")
    };
    assert!(data["instruction"].is_string());
    assert_eq!(data[key]["task_tags"], json!(["test"]));
    if expected == "Cancelled" {
        assert_eq!(data[key]["state"], expected);
    } else {
        assert_eq!(data[key]["result"]["text"], expected);
    }
    turn.answer("Furica reply");
    terminal(host, task).await;
}

#[tokio::test]
async fn permission_belongs_only_to_user_and_the_original_agent_task() {
    let dir = tempfile::tempdir().unwrap();
    let Session {
        host,
        agent,
        model,
        mut turns,
        mut events,
        run,
    } = start(dir.path(), true).await;
    agent.ask.notify_one();
    event(&mut events, "questions_changed").await;
    let pending = host.pending_questions().await.unwrap();
    assert_eq!(pending[0]["kind"]["kind"], "permission");
    let q = agent.question_id;
    assert!(
        host.answer_question(Uuid::new_v4(), q, Answer::Cancel)
            .await
            .is_err()
    );
    assert!(
        host.answer_question(run, Uuid::new_v4(), Answer::Cancel)
            .await
            .is_err()
    );
    assert!(
        host.answer_question(
            run,
            q,
            Answer::Submit {
                content: json!("never-advertised")
            }
        )
        .await
        .is_err()
    );
    assert!(turns.try_recv().is_err());
    host.input("check state".into()).await.unwrap();
    let main = primary(&host).await;
    next(&mut turns).await.send(support::tool(
        "answer_question",
        "guess",
        json!({"run_id":run,"question_id":q,"content":"once"}),
    ));
    let denied = next(&mut turns).await;
    assert!(receipt(&denied, "guess").get("error").is_some());
    assert!(agent.answers.lock().unwrap().is_empty());
    denied.answer("waiting");
    terminal(&host, main).await;
    host.answer_question(
        run,
        q,
        Answer::Submit {
            content: json!("once"),
        },
    )
    .await
    .unwrap();
    assert!(host.answer_question(run, q, Answer::Cancel).await.is_err());
    answer_result(&host, &mut turns, "acp_completed", "public summary").await;
    while let Ok(e) = events.try_recv() {
        if e["kind"] == "transcript" {
            assert_ne!(e["text"], "public summary");
        }
    }
    assert_eq!(agent.answers.lock().unwrap().len(), 1);
    assert!(
        host.pending_questions()
            .await
            .unwrap()
            .as_array()
            .unwrap()
            .is_empty()
    );
    assert!(
        matches!(host.task(run).unwrap().result,Some(TaskResult::Acp{run_id,state:RunState::Completed,..}) if run_id==run)
    );
    let journal = host.query().await.unwrap();
    let json = serde_json::to_string(&journal).unwrap();
    assert_eq!(
        journal
            .messages
            .iter()
            .filter(
                |m| m.category == furica_executor::conversation::MessageCategory::Event
                    && m.route == Some(MessageRoute::Direct)
            )
            .count(),
        1
    );
    for private in [
        "user only",
        "permission details",
        "private input",
        "private progress",
    ] {
        assert!(!json.contains(private));
    }
    assert!(model.calls.lock().unwrap().iter().all(|request| {
        !serde_json::to_string(&request.messages)
            .unwrap()
            .contains("user only")
    }));
    host.shutdown().await.unwrap();
}

#[tokio::test]
async fn ordinary_question_reaches_main_first_and_escalates_only_if_unanswered() {
    for mode in ["answer_question", "ask_user", "unanswered"] {
        let dir = tempfile::tempdir().unwrap();
        let Session {
            host,
            agent,
            mut turns,
            mut events,
            run,
            ..
        } = start(dir.path(), false).await;
        agent.ask.notify_one();
        let turn = next(&mut turns).await;
        let main = primary(&host).await;
        let q = agent.question_id;
        assert!(
            matches!(turn.request.messages.last(),Some(ModelMessage::ExecutionContext(v)) if v["acp_question"]["request"]["message"]=="project code?")
        );
        assert_eq!(host.pending_questions().await.unwrap(), json!([]));
        assert!(host.answer_question(run, q, Answer::Cancel).await.is_err());
        if mode == "unanswered" {
            turn.answer("more information needed");
        } else {
            let mut args = json!({"run_id":run,"question_id":q});
            if mode == "answer_question" {
                args["content"] = json!({"code":"known"});
            }
            turn.send(support::tool(mode, "response", args));
            let resumed = next(&mut turns).await;
            assert_eq!(
                receipt(&resumed, "response"),
                json!({"accepted":true,"task_id":run})
            );
            resumed.answer("received");
        }
        if mode != "answer_question" {
            terminal(&host, main).await;
            event(&mut events, "questions_changed").await;
            assert_eq!(
                host.pending_questions().await.unwrap()[0]["id"],
                q.to_string()
            );
            host.answer_question(
                run,
                q,
                Answer::Submit {
                    content: json!({"code":"user"}),
                },
            )
            .await
            .unwrap();
        }
        answer_result(&host, &mut turns, "acp_completed", "public summary").await;
        terminal(&host, main).await;
        terminal(&host, run).await;
        let answers = agent.answers.lock().unwrap().clone();
        assert_eq!(answers.len(), 1);
        assert_eq!(answers[0].0, q);
        assert!(
            matches!(&answers[0].1,Answer::Submit{content} if content["code"]==if mode=="answer_question" {"known"} else {"user"})
        );
        let json = serde_json::to_string(&host.query().await.unwrap()).unwrap();
        assert!(!json.contains("project code?"));
        assert!(!json.contains("known"));
        host.shutdown().await.unwrap();
    }
}

#[tokio::test]
async fn queries_return_receipts_before_results_and_history_is_projected() {
    let dir = tempfile::tempdir().unwrap();
    let Session {
        host,
        agent,
        mut turns,
        run,
        ..
    } = start(dir.path(), false).await;
    host.input("status".into()).await.unwrap();
    let main = primary(&host).await;
    next(&mut turns).await.send(support::tool(
        "get_execution_status",
        "status",
        json!({"run_id":run}),
    ));
    let turn = next(&mut turns).await;
    let status = receipt(&turn, "status");
    assert_eq!(status, json!({"accepted":true,"task_id":status["task_id"]}));
    turn.answer("requested");
    answer_result(
        &host,
        &mut turns,
        "acp_query_completed",
        "Agent 任务状态为运行中。",
    )
    .await;
    terminal(&host, main).await;
    host.cancel_task(run).unwrap();
    answer_result(&host, &mut turns, "acp_completed", "Cancelled").await;
    assert_eq!(host.task(run).unwrap().state, TaskState::Cancelled);
    host.input("read history".into()).await.unwrap();
    let main = primary(&host).await;
    next(&mut turns).await.send(support::tool(
        "get_agent_history",
        "history",
        json!({"run_id":run}),
    ));
    let turn = next(&mut turns).await;
    let history = receipt(&turn, "history");
    assert_eq!(
        history,
        json!({"accepted":true,"task_id":history["task_id"]})
    );
    let id = serde_json::from_value(history["task_id"].clone()).unwrap();
    assert_eq!(host.task(id).unwrap().state, TaskState::Running);
    turn.answer("requested");
    terminal(&host, main).await;
    agent.history.notify_one();
    answer_result(&host, &mut turns, "acp_query_completed", "public replay").await;
    for cached in [true, false] {
        if !cached {
            host.forget_task(id).unwrap();
        }
        assert!(
            matches!(host.task(id).unwrap().result, Some(TaskResult::AgentReply {run_id, text})
            if run_id == run && text == "public replay")
        );
    }
    // Only a separate, explicit client request may retrieve the original Agent updates.
    agent.history.notify_one();
    let updates = host.agent_history(run).await.unwrap();
    assert_eq!(updates[0]["content"]["text"], "private trace");
    let json = serde_json::to_string(&host.query().await.unwrap()).unwrap();
    assert!(!json.contains("private trace"));
    assert!(!json.contains("private input"));
    host.shutdown().await.unwrap();
}

#[tokio::test]
async fn withdrawn_question_does_not_abort_or_restart_an_active_main() {
    let dir = tempfile::tempdir().unwrap();
    let Session {
        host,
        agent,
        mut turns,
        mut events,
        run,
        ..
    } = start(dir.path(), false).await;
    host.input("continue".into()).await.unwrap();
    let main = primary(&host).await;
    let turn = next(&mut turns).await;
    agent.ask.notify_one();
    let routed = event(&mut events, "event_routed").await;
    assert_eq!(routed["primary_task_id"], main.to_string());
    host.cancel_task(run).unwrap();
    let routed = event(&mut events, "event_routed").await;
    assert_eq!(routed["primary_task_id"], main.to_string());
    assert!(
        host.answer_question(run, agent.question_id, Answer::Cancel)
            .await
            .is_err()
    );
    turn.answer("unrelated answer");
    answer_result(&host, &mut turns, "acp_completed", "Cancelled").await;
    terminal(&host, main).await;
    assert_eq!(host.task(main).unwrap().state, TaskState::Completed);
    assert!(turns.try_recv().is_err());
    assert_eq!(host.pending_questions().await.unwrap(), json!([]));
    host.shutdown().await.unwrap();
}

#[tokio::test]
async fn concurrent_runs_with_the_same_question_id_are_answered_independently() {
    let dir = tempfile::tempdir().unwrap();
    let Session {
        host,
        agent,
        mut turns,
        mut events,
        run,
        ..
    } = start(dir.path(), true).await;
    host.input("second run".into()).await.unwrap();
    let parent = primary(&host).await;
    next(&mut turns).await.send(support::tool(
        "prepare_run",
        "again",
        json!({"prompt":"private input"}),
    ));
    let turn = next(&mut turns).await;
    let second: Uuid = serde_json::from_value(receipt(&turn, "again")["run_id"].clone()).unwrap();
    assert_ne!(second, run);
    assert_eq!(
        event(&mut events, "task_progress").await["task_id"],
        second.to_string()
    );
    turn.answer("second submitted");
    terminal(&host, parent).await;

    agent.ask.notify_waiters();
    event(&mut events, "questions_changed").await;
    event(&mut events, "questions_changed").await;
    assert_eq!(
        host.pending_questions()
            .await
            .unwrap()
            .as_array()
            .unwrap()
            .len(),
        2
    );
    let question = agent.question_id;
    host.answer_question(
        second,
        question,
        Answer::Submit {
            content: json!("once"),
        },
    )
    .await
    .unwrap();
    terminal(&host, second).await;
    assert!(
        host.answer_question(second, question, Answer::Cancel)
            .await
            .is_err()
    );
    assert_eq!(host.task(run).unwrap().state, TaskState::Running);
    let remaining = host.pending_questions().await.unwrap();
    assert_eq!(remaining.as_array().unwrap().len(), 1);
    assert_eq!(remaining[0]["run_id"], run.to_string());
    host.answer_question(run, question, Answer::Cancel)
        .await
        .unwrap();
    terminal(&host, run).await;
    assert_eq!(host.pending_questions().await.unwrap(), json!([]));
    assert_eq!(agent.answers.lock().unwrap().len(), 2);
    host.shutdown().await.unwrap();
}

#[tokio::test]
async fn acp_runs_appear_in_background_tasks_with_safe_titles_and_clear_on_completion() {
    let dir = tempfile::tempdir().unwrap();
    let Session {
        host,
        agent,
        mut turns,
        mut events,
        run,
        ..
    } = start(dir.path(), true).await;

    // The initial run omitted `title`, so it uses the clean fallback rather than the raw prompt.
    let initial = host.background_tasks().await.unwrap();
    assert_eq!(initial, json!([{"title": "Agent 执行任务"}]));
    assert!(!initial.to_string().contains("private input"));
    assert!(!initial.to_string().contains(&run.to_string()));

    // A second ACP run with an explicit title displays that title without leaking its prompt or ID.
    host.input("second titled run".into()).await.unwrap();
    let parent = primary(&host).await;
    next(&mut turns).await.send(support::tool(
        "prepare_run",
        "titled",
        json!({
            "prompt": "private input",
            "title": "检查语音输入的测试日志"
        }),
    ));
    let turn = next(&mut turns).await;
    let second: Uuid = serde_json::from_value(receipt(&turn, "titled")["run_id"].clone()).unwrap();
    turn.answer("已提交第二个 Agent 任务");
    terminal(&host, parent).await;

    let both = host.background_tasks().await.unwrap();
    assert_eq!(
        both,
        json!([
            {"title": "Agent 执行任务"},
            {"title": "检查语音输入的测试日志"}
        ])
    );
    assert!(!both.to_string().contains("private input"));
    assert!(!both.to_string().contains(&second.to_string()));

    // Complete both runs and confirm background_tasks empties and notifies listeners.
    agent.ask.notify_waiters();
    event(&mut events, "questions_changed").await;
    event(&mut events, "questions_changed").await;
    for target in [run, second] {
        host.answer_question(target, agent.question_id, Answer::Cancel)
            .await
            .unwrap();
        terminal(&host, target).await;
    }
    event(&mut events, "background_tasks_changed").await;
    assert_eq!(host.background_tasks().await.unwrap(), json!([]));
    host.shutdown().await.unwrap();
}
