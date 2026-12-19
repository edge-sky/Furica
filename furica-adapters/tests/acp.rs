#![cfg(feature = "acp")]
//! End-to-end ACP executor test against a line-delimited scripted agent.

use std::{sync::Arc, time::Duration};

use furica_executor::conversation::{
    Answer, Conversation, JournalData, JournalEvent, QuestionKind, QuestionState, RunState,
};
use serde_json::json;
use uuid::Uuid;

use furica_adapters::acp::{AcpConfig, AcpExecutor};
#[path = "../../furica-executor/tests/support/execution.rs"]
mod orchestrator_fixture;
use orchestrator_fixture::*;

#[tokio::test(flavor = "multi_thread")]
async fn acp_agent_round_trip_answers_permission_and_elicitation() {
    let script =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/scripted_agent.py");
    assert!(script.is_file(), "scripted agent is missing");

    let mut config = AcpConfig::new("python3");
    config.args = vec![script.to_string_lossy().into_owned()];
    config.handshake_timeout = Duration::from_secs(5);
    config.run_timeout = Duration::from_secs(5);
    config.cancel_timeout = Duration::from_secs(2);
    config.idle_timeout = Duration::from_secs(10);
    let executor = Arc::new(AcpExecutor::new(config).unwrap());

    let directory = tempfile::tempdir().unwrap();
    let manager = Conversation::new(
        JournalData::default(),
        executor,
        directory.path().to_path_buf(),
        limits(),
    )
    .unwrap();
    let mut events = manager.subscribe();
    let mut model = ExecutionDriver::new(manager.clone());

    let started = model.start("acp-1", "first".into()).await.unwrap();
    let permission = next_matching(&mut events, |event| {
        matches!(
            event,
            JournalEvent::QuestionAsked { question, .. }
                if matches!(question.kind, QuestionKind::Permission { .. })
        )
    })
    .await;
    let permission_id = match permission {
        JournalEvent::QuestionAsked { question, .. } => question.id,
        _ => unreachable!(),
    };
    let answered = model
        .answer(
            permission_id,
            Answer::Submit {
                content: json!({"option_id": "allow"}),
            },
        )
        .await
        .unwrap();
    assert_eq!(answered.state, QuestionState::Answered);
    let first = wait_run(&manager, started.id).await;
    assert_eq!(first.state, RunState::Completed);
    assert_eq!(first.session_id.as_deref(), Some("sess-1"));

    let second = model.start("acp-2", "second".into()).await.unwrap();
    let elicitation = next_matching(&mut events, |event| {
        matches!(
            event,
            JournalEvent::QuestionAsked { question, .. }
                if matches!(question.kind, QuestionKind::Elicitation { .. })
        )
    })
    .await;
    let elicitation_id = match elicitation {
        JournalEvent::QuestionAsked { question, .. } => question.id,
        _ => unreachable!(),
    };
    model
        .answer(
            elicitation_id,
            Answer::Submit {
                content: json!({"name": "Ada"}),
            },
        )
        .await
        .unwrap();
    let second = wait_run(&manager, second.id).await;
    assert_eq!(second.state, RunState::Completed);
    assert_eq!(second.session_id.as_deref(), Some("sess-1"));

    let third = model.start("acp-3", "third".into()).await.unwrap();
    wait_until(|| manager.run(third.id).unwrap().state == RunState::Running).await;
    model.cancel(third.id).await.unwrap();
    assert_eq!(
        wait_run(&manager, third.id).await.state,
        RunState::Cancelled
    );

    let fourth = model.start("acp-4", "fourth".into()).await.unwrap();
    assert_eq!(
        wait_run(&manager, fourth.id).await.state,
        RunState::Completed
    );

    manager.shutdown(Duration::from_secs(3)).await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn question_wait_does_not_consume_the_run_budget() {
    let script =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/scripted_agent.py");
    let mut config = AcpConfig::new("python3");
    config.args = vec![script.to_string_lossy().into_owned()];
    config.handshake_timeout = Duration::from_secs(5);
    config.run_timeout = Duration::from_millis(250);
    config.cancel_timeout = Duration::from_secs(1);
    config.idle_timeout = Duration::from_secs(10);
    let executor = Arc::new(AcpExecutor::new(config).unwrap());

    let directory = tempfile::tempdir().unwrap();
    let manager = Conversation::new(
        JournalData::default(),
        executor,
        directory.path().to_path_buf(),
        limits(),
    )
    .unwrap();
    let mut events = manager.subscribe();
    let mut model = ExecutionDriver::new(manager.clone());
    let started = model.start("pause-1", "ask".into()).await.unwrap();
    let permission = next_matching(&mut events, |event| {
        matches!(
            event,
            JournalEvent::QuestionAsked { question, .. }
                if matches!(question.kind, QuestionKind::Permission { .. })
        )
    })
    .await;
    let question_id = match permission {
        JournalEvent::QuestionAsked { question, .. } => question.id,
        _ => unreachable!(),
    };

    // Longer than run_timeout, but shorter than question_timeout. The run budget
    // must be paused while the question is pending.
    tokio::time::sleep(Duration::from_millis(600)).await;
    model
        .answer(
            question_id,
            Answer::Submit {
                content: json!({"option_id": "allow"}),
            },
        )
        .await
        .unwrap();
    let run = wait_run(&manager, started.id).await;
    assert_eq!(run.state, RunState::Completed);

    manager.shutdown(Duration::from_secs(3)).await.unwrap();
}

// Exercise the executor directly: the transcript catches wire violations even
// when best-effort cleanup deliberately ignores a remote error.
async fn v1_case(
    scenario: &str,
    supports_close: bool,
    action: &str,
    auth_method: Option<&str>,
) -> (
    furica_executor::Result<()>,
    Vec<serde_json::Value>,
    Vec<furica_executor::conversation::ExecutionEvent>,
) {
    use furica_executor::conversation::{
        AgentInvocation, ExecutionEvent, ExecutionInput, Executor,
    };
    use tokio::sync::mpsc;
    use tokio_util::sync::CancellationToken;

    let directory = tempfile::tempdir().unwrap();
    let transcript = directory.path().join("transcript.jsonl");
    let mut config = AcpConfig::new("python3");
    config.args = vec![
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/v1_agent.py")
            .to_string_lossy()
            .into_owned(),
        scenario.into(),
        transcript.to_string_lossy().into_owned(),
    ];
    if supports_close {
        config.args.push("--close".into());
    }
    config.auth_method = auth_method.map(str::to_owned);
    config.handshake_timeout = Duration::from_secs(2);
    if scenario.starts_with("stall-") {
        config.handshake_timeout = Duration::from_millis(200);
    }
    config.run_timeout = if action == "timeout" {
        Duration::from_millis(200)
    } else {
        Duration::from_secs(5)
    };
    config.cancel_timeout = Duration::from_millis(500);
    config.idle_timeout = if action == "idle" {
        Duration::from_millis(100)
    } else {
        Duration::from_secs(5)
    };
    let executor = AcpExecutor::new(config).unwrap();
    let session = AgentInvocation {
        id: Uuid::new_v4(),
        workspace: directory.path().to_path_buf(),
        agent_id: "test-agent".into(),
    };
    let (sender, inputs) = mpsc::unbounded_channel();
    let (events, mut receiver) = mpsc::channel(64);
    let cancel = CancellationToken::new();
    let worker_cancel = cancel.clone();
    let mut worker = tokio::spawn(async move {
        executor
            .execute_run(session, inputs, events, worker_cancel)
            .await
    });
    let run_id = Uuid::new_v4();
    let mut observed = Vec::new();
    let mut action_sent = false;
    let mut sender = Some(sender);
    let result = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            tokio::select! {
                result = &mut worker => break result.unwrap(),
                Some(event) = receiver.recv() => {
                    match &event {
                        ExecutionEvent::Opened { .. } => match action {
                            "close" => sender.as_ref().unwrap().send(ExecutionInput::Close).unwrap(),
                            "shutdown" => cancel.cancel(),
                            "drop-input" => { sender.take(); },
                            "idle" => {},
                            _ => sender.as_ref().unwrap().send(ExecutionInput::Prompt {
                                run_id,
                                prompt: match action {
                                    "cancel" | "close-active" | "shutdown-active" | "timeout" => "hold",
                                    other => other,
                                }.into(),
                            }).unwrap(),
                        },
                        ExecutionEvent::Update { .. } if !action_sent => {
                            action_sent = true;
                            match action {
                                "cancel" | "ignore-cancel" | "cancel-end-turn" => {
                                    sender.as_ref().unwrap().send(ExecutionInput::CancelRun { run_id }).unwrap();
                                },
                                "close-active" => sender.as_ref().unwrap().send(ExecutionInput::Close).unwrap(),
                                "shutdown-active" => cancel.cancel(),
                                _ => {},
                            }
                        },
                        ExecutionEvent::QuestionAsked { question } => {
                            let input = if action == "cancel-permission" {
                                ExecutionInput::CancelRun { run_id }
                            } else {
                                ExecutionInput::Answer { question_id: question.id, answer: Answer::Submit { content: json!("allow") } }
                            };
                            sender.as_ref().unwrap().send(input).unwrap();
                        },
                        _ => {},
                    }
                    observed.push(event);
                }
            }
        }
    }).await;
    if result.is_err() {
        worker.abort();
    }
    let result = result.unwrap_or_else(|_| panic!("V1 case timed out: {scenario}/{action}"));
    while let Ok(event) = receiver.try_recv() {
        observed.push(event);
    }
    let messages = std::fs::read_to_string(transcript)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    (result, messages, observed)
}

#[tokio::test(flavor = "multi_thread")]
async fn v1_close_is_gated_on_capabilities_for_every_shutdown_path() {
    for supports_close in [false, true] {
        for action in [
            "close",
            "shutdown",
            "drop-input",
            "close-active",
            "shutdown-active",
        ] {
            let (result, messages, _) = v1_case("basic", supports_close, action, None).await;
            result.unwrap_or_else(|error| panic!("{supports_close}/{action}: {error}"));
            assert_eq!(
                messages
                    .iter()
                    .filter(|m| m["method"] == "session/close")
                    .count(),
                usize::from(supports_close),
                "{supports_close}/{action}: {messages:?}"
            );
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn v1_negotiation_rejects_unsupported_versions_and_authentication_before_opening() {
    for (scenario, method, expected) in [
        ("v2", None, "unsupported ACP protocol version"),
        ("basic", Some("missing"), "not advertised"),
        (
            "terminal-auth",
            Some("login"),
            "unsupported terminal authentication",
        ),
        ("stall-init", None, "initialization timed out"),
    ] {
        let (result, messages, _) = v1_case(scenario, false, "close", method).await;
        assert!(
            result.unwrap_err().to_string().contains(expected),
            "{scenario}"
        );
        assert!(
            !messages
                .iter()
                .any(|m| m["method"] == "session/new" || m["method"] == "authenticate"),
            "{scenario}: {messages:?}"
        );
    }
    let (result, messages, _) = v1_case("auth", false, "close", Some("login")).await;
    result.unwrap();
    let methods: Vec<_> = messages
        .iter()
        .filter_map(|m| m["method"].as_str())
        .collect();
    assert_eq!(methods, ["initialize", "authenticate", "session/new"]);
    for (scenario, expected) in [
        ("stall-new", "session creation timed out"),
        ("auth-required", "Authentication required"),
    ] {
        let (result, messages, observed) = v1_case(scenario, false, "close", None).await;
        assert!(
            result.unwrap_err().to_string().contains(expected),
            "{scenario}"
        );
        assert!(!messages.iter().any(|m| m["method"] == "session/prompt"));
        assert!(observed.is_empty());
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn v1_prompt_results_permissions_and_cancellation_follow_the_wire_contract() {
    use furica_executor::conversation::ExecutionEvent;
    for (action, state, reason) in [
        ("normal", RunState::Completed, "end_turn"),
        ("permission", RunState::Completed, "end_turn"),
        ("foreign-permission", RunState::Completed, "end_turn"),
        ("unsupported", RunState::Completed, "end_turn"),
        ("cancel-permission", RunState::Cancelled, "cancelled"),
        ("cancel", RunState::Cancelled, "cancelled"),
        ("cancel-end-turn", RunState::Completed, "end_turn"),
        ("timeout", RunState::Failed, "cancelled"),
        ("ignore-cancel", RunState::Interrupted, ""),
        ("stop:refusal", RunState::Failed, "refusal"),
        ("stop:max_tokens", RunState::Failed, "max_tokens"),
        (
            "stop:max_turn_requests",
            RunState::Failed,
            "max_turn_requests",
        ),
    ] {
        let (result, messages, observed) = v1_case("basic", false, action, None).await;
        if action == "ignore-cancel" {
            assert!(result.is_err());
        } else {
            result.unwrap();
        }
        let outcome = observed
            .iter()
            .find_map(|e| match e {
                ExecutionEvent::RunFinished { outcome, .. } => Some(outcome),
                _ => None,
            })
            .unwrap_or_else(|| panic!("missing outcome: {action}"));
        assert_eq!(outcome.state, state, "{action}");
        assert_eq!(
            outcome.stop_reason.as_deref().unwrap_or(""),
            reason,
            "{action}"
        );
        if action == "normal" {
            assert_eq!(outcome.summary, "ready final");
        }
        if action == "foreign-permission" {
            assert!(
                !observed
                    .iter()
                    .any(|e| matches!(e, ExecutionEvent::QuestionAsked { .. }))
            );
        }
        if action == "cancel-permission" {
            assert!(
                messages
                    .iter()
                    .any(|m| m["id"] == 100 && m["result"]["outcome"]["outcome"] == "cancelled")
            );
        }
    }
    let (result, _, _) = v1_case("basic", false, "exit", None).await;
    assert!(result.is_err(), "agent crash must not succeed");
}

/// Opt-in interoperability check through the production executor. It creates a
/// session and releases the subprocess without submitting a model prompt.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires FURICA_ACP_COMMAND and optional FURICA_ACP_ARGS (JSON array)"]
async fn external_v1_agent_opens_and_closes() {
    use furica_executor::conversation::{
        AgentInvocation, ExecutionEvent, ExecutionInput, Executor,
    };
    use tokio::sync::mpsc;
    use tokio_util::sync::CancellationToken;

    let mut config =
        AcpConfig::new(std::env::var("FURICA_ACP_COMMAND").expect("set FURICA_ACP_COMMAND"));
    config.args =
        serde_json::from_str(&std::env::var("FURICA_ACP_ARGS").unwrap_or_else(|_| "[]".into()))
            .expect("FURICA_ACP_ARGS must be a JSON string array");
    config.auth_method = std::env::var("FURICA_ACP_AUTH_METHOD").ok();
    let directory = tempfile::tempdir().unwrap();
    let session = AgentInvocation {
        id: Uuid::new_v4(),
        workspace: directory.path().to_path_buf(),
        agent_id: "test-agent".into(),
    };
    let executor =
        AcpExecutor::in_workspace(config, Vec::new(), directory.path().to_owned()).unwrap();
    let (sender, inputs) = mpsc::unbounded_channel();
    let (events, mut receiver) = mpsc::channel(64);
    let cancel = CancellationToken::new();
    let execution = executor.execute_run(session, inputs, events, cancel);
    tokio::pin!(execution);
    tokio::time::timeout(Duration::from_secs(30), async {
        tokio::select! {
            result = &mut execution => panic!("agent exited before opening: {result:?}"),
            event = receiver.recv() => match event {
                Some(ExecutionEvent::Opened { agent_id, .. }) => assert!(!agent_id.is_empty()),
                event => panic!("expected session open: {event:?}"),
            }
        }
        sender.send(ExecutionInput::Close).unwrap();
        execution.await.unwrap();
    })
    .await
    .expect("external ACP agent timed out");
}

#[tokio::test(flavor = "multi_thread")]
async fn agent_details_are_only_read_through_session_load() {
    let directory = tempfile::tempdir().unwrap();
    let mut config = AcpConfig::new("python3");
    config.agent_id = "test-profile".into();
    config.args = vec![
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/v1_agent.py")
            .to_string_lossy()
            .into_owned(),
        "records".into(),
        directory
            .path()
            .join("wire.jsonl")
            .to_string_lossy()
            .into_owned(),
        "--close".into(),
    ];
    let manager = Conversation::new(
        JournalData::default(),
        Arc::new(AcpExecutor::new(config.clone()).unwrap()),
        directory.path().to_path_buf(),
        limits(),
    )
    .unwrap();
    let mut model = ExecutionDriver::new(manager.clone());
    let run = model.prepare("records", "records".into()).await.unwrap();
    let mut data = JournalData::default();
    receive_records(&manager, &mut data);
    assert_eq!(wait_run(&manager, run.id).await.state, RunState::Completed);
    let status = manager.status(run.id).unwrap();
    assert_eq!(status.run.state, RunState::Completed);
    assert!(status.pending_questions.is_empty());
    receive_records(&manager, &mut data);
    data.validate().unwrap();
    assert!(data.messages.is_empty() && data.tool_calls.is_empty());
    assert_eq!(data.runs[0].session_id.as_deref(), Some("v1-session"));
    manager.shutdown(Duration::from_secs(3)).await.unwrap();
    drop(model);
    drop(manager);
    let stored = serde_json::to_vec(&data).unwrap();
    let manager = Conversation::new(
        serde_json::from_slice(&stored).unwrap(),
        Arc::new(AcpExecutor::new(config).unwrap()),
        directory.path().to_path_buf(),
        limits(),
    )
    .unwrap();
    receive_records(&manager, &mut data);
    let history = manager.agent_history(run.id).await.unwrap();
    assert_eq!(history.len(), 2);
    assert_eq!(history[0]["content"]["text"], "remote only");
    assert_eq!(history[1]["toolCallId"], "read-1");
    assert!(manager.pending_messages().unwrap().is_none());
    let wire = std::fs::read_to_string(directory.path().join("wire.jsonl")).unwrap();
    assert_eq!(wire.matches("session/load").count(), 1);
    assert_eq!(wire.matches("session/prompt").count(), 1);
    assert_eq!(wire.matches("session/new").count(), 1);
    assert_eq!(data.runs[0].agent_id, "test-profile");
    assert!(manager.main_history().unwrap().is_empty());
    manager.shutdown(Duration::from_secs(3)).await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn large_agent_output_does_not_accumulate_in_the_journal() {
    let dir = tempfile::tempdir().unwrap();
    let mut config = AcpConfig::new("python3");
    config.args = vec![
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/v1_agent.py")
            .to_string_lossy()
            .into_owned(),
        "overflow".into(),
        dir.path().join("wire.jsonl").to_string_lossy().into_owned(),
    ];
    let manager = Conversation::new(
        JournalData::default(),
        Arc::new(AcpExecutor::new(config).unwrap()),
        dir.path().to_path_buf(),
        limits(),
    )
    .unwrap();
    let mut model = ExecutionDriver::new(manager.clone());
    let run = model.prepare("overflow", "overflow".into()).await.unwrap();
    let mut data = JournalData::default();
    receive_records(&manager, &mut data);
    // The agent streams more than 4 MiB across separate updates.
    let outcome = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let run = manager.run(run.id).unwrap();
            if run.state.is_terminal() {
                break run;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(outcome.state, RunState::Completed);
    receive_records(&manager, &mut data);
    data.validate().unwrap();
    assert!(data.messages.is_empty() && data.tool_calls.is_empty());
    assert!(manager.agent_history(run.id).await.is_err());
    let wire = std::fs::read_to_string(dir.path().join("wire.jsonl")).unwrap();
    assert!(!wire.contains("session/load"));
    manager.shutdown(Duration::from_secs(3)).await.unwrap();
}

// A orchestrator-side projection reconstructed only from acknowledged public messages.
fn receive_records(manager: &Conversation, data: &mut JournalData) {
    macro_rules! put {
        ($records:expr, $record:expr) => {{
            let record = $record;
            if let Some(old) = $records.iter_mut().find(|v| v.id == record.id) {
                *old = record;
            } else {
                $records.push(record);
            }
        }};
    }
    while let Some((sequence, events)) = manager.pending_messages().unwrap() {
        for event in events {
            match event {
                JournalEvent::MessageRecorded(v) => put!(data.messages, v),
                JournalEvent::RunChanged { run, .. } => put!(data.runs, run),
                JournalEvent::ToolCallRecorded(v) => put!(data.tool_calls, v),
                other => panic!("unexpected transient delivery: {other:?}"),
            }
        }
        data.validate().unwrap();
        manager.acknowledge_messages(sequence).unwrap();
    }
}
