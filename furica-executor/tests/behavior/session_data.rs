use super::{limits, setup, task_fixture::FakeExecutor, wait_run};
use furica_executor::{sessions::*, text_model::*};
use serde_json::json;
use std::sync::Arc;
use uuid::Uuid;

#[tokio::test]
async fn delivery_is_retained_ordered_and_only_acknowledged_tasks_start() {
    let (manager, fake, _dir) = setup(limits());
    let id = manager.create_session().unwrap().id;
    let first = manager.prepare_start(id, "first", "first".into()).unwrap();
    let (sequence, messages) = manager.pending_messages().unwrap().unwrap();
    assert!(matches!(&messages[0], SessionEvent::SessionChanged(_)));
    assert_eq!(manager.pending_messages().unwrap().unwrap().0, sequence);
    assert!(manager.acknowledge_messages(sequence + 1).is_err());
    assert!(fake.prompts.lock().unwrap().is_empty());
    manager.acknowledge_messages(sequence).unwrap();
    let (prepared, messages) = manager.pending_messages().unwrap().unwrap();
    assert!(
        messages
            .iter()
            .any(|e| matches!(e,SessionEvent::MessageRecorded(m) if m.id==first.input_message_id))
    );
    assert!(
        messages
            .iter()
            .any(|e| matches!(e,SessionEvent::AcpSessionChanged(a) if a.id==first.acp_session_id))
    );
    let later = manager
        .prepare_continue(id, "second", first.acp_session_id, "second".into())
        .unwrap();
    manager.acknowledge_messages(prepared).unwrap();
    wait_run(&manager, first.id).await;
    manager.acknowledge_messages(prepared).unwrap();
    assert_eq!(manager.run(later.id).unwrap().state, RunState::Prepared);
    assert_eq!(fake.prompts.lock().unwrap().len(), 1);
    super::acknowledge_all(&manager).unwrap();
    wait_run(&manager, later.id).await;
    assert_eq!(fake.prompts.lock().unwrap().len(), 2);
    manager
        .shutdown(std::time::Duration::from_secs(1))
        .await
        .unwrap();
}

#[tokio::test]
async fn context_import_interrupts_unfinished_work_without_replay() {
    let (manager, _, dir) = setup(limits());
    let id = manager.create_session().unwrap().id;
    let run = manager.prepare_start(id, "one", "work".into()).unwrap();
    let data = manager.snapshot().unwrap();
    let (executor, fake) = FakeExecutor::new();
    let imported =
        SessionManager::new(data, Arc::new(executor), dir.path().into(), limits()).unwrap();
    assert_eq!(imported.run(run.id).unwrap().state, RunState::Interrupted);
    let (_, messages) = imported.pending_messages().unwrap().unwrap();
    assert!(
        messages.iter().any(
            |e| matches!(e,SessionEvent::RunChanged{run:r,..} if r.state==RunState::Interrupted)
        )
    );
    super::acknowledge_all(&imported).unwrap();
    assert!(fake.prompts.lock().unwrap().is_empty());
}

#[tokio::test]
async fn delivery_acknowledgement_never_restarts_cancelled_or_archived_work() {
    let (manager, fake, _dir) = setup(limits());
    let id = manager.create_session().unwrap().id;
    let first = manager.prepare_start(id, "first", "first".into()).unwrap();
    manager.cancel_run(id, first.acp_session_id).unwrap();
    super::acknowledge_all(&manager).unwrap();
    let second = manager
        .prepare_start(id, "second", "second".into())
        .unwrap();
    manager.archive_session(id).unwrap();
    super::acknowledge_all(&manager).unwrap();
    assert_eq!(manager.run(first.id).unwrap().state, RunState::Cancelled);
    assert_eq!(manager.run(second.id).unwrap().state, RunState::Cancelled);
    assert!(fake.prompts.lock().unwrap().is_empty());
}

#[test]
fn pending_delivery_is_not_evicted_when_orchestrator_falls_behind() {
    let (manager, _, _dir) = setup(limits());
    let id = manager.create_session().unwrap().id;
    for i in 0..300 {
        manager.rename_session(id, format!("name-{i}")).unwrap();
    }
    for expected in 1..=301 {
        let (sequence, _) = manager.pending_messages().unwrap().unwrap();
        assert_eq!(sequence, expected);
        manager.acknowledge_messages(sequence).unwrap();
    }
    assert!(manager.pending_messages().unwrap().is_none());
    assert_eq!(manager.session(id).unwrap().name, "name-299");
}

#[test]
fn failed_scheduling_retains_the_group_for_acknowledgement_retry() {
    let (manager, fake, _dir) = setup(limits());
    let id = manager.create_session().unwrap().id;
    let run = manager.prepare_start(id, "retry", "task".into()).unwrap();
    manager.acknowledge_messages(1).unwrap();
    assert!(manager.acknowledge_messages(2).is_err()); // no Tokio runtime
    assert_eq!(manager.pending_messages().unwrap().unwrap().0, 2);
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            manager.acknowledge_messages(2).unwrap();
            wait_run(&manager, run.id).await;
            manager.acknowledge_messages(2).unwrap();
            assert_eq!(fake.prompts.lock().unwrap().len(), 1);
            manager
                .shutdown(std::time::Duration::from_secs(1))
                .await
                .unwrap();
        });
}

#[test]
fn orchestrator_acp_queries_are_scoped_and_do_not_start_execution() {
    let (manager, fake, _dir) = setup(limits());
    let first = manager.create_session().unwrap().id;
    let second = manager.create_session().unwrap().id;
    let run = manager
        .prepare_start(first, "first", "first".into())
        .unwrap();
    manager
        .prepare_start(second, "second", "second".into())
        .unwrap();
    let contexts = manager.acp_sessions(first).unwrap();
    assert_eq!(contexts.len(), 1);
    assert_eq!(contexts[0].id, run.acp_session_id);
    let status = manager.status(first, run.acp_session_id).unwrap();
    assert_eq!(status.runs[0].state, RunState::Prepared);
    assert!(status.pending_questions.is_empty());
    assert!(manager.status(second, run.acp_session_id).is_err());
    assert!(manager.acp_sessions(Uuid::new_v4()).is_err());
    assert!(fake.prompts.lock().unwrap().is_empty());
}

#[test]
fn orchestrator_context_preserves_sources_continuations_order_and_tool_results() {
    let (manager, _, _dir) = setup(limits());
    let id = manager.create_session().unwrap().id;
    manager
        .append_message(
            id,
            MessageSource::UserVoice {
                stt: Some("stt-a".into()),
            },
            ModelMessage::User("检查这个项目".into()),
            MessageState::Complete,
        )
        .unwrap();
    assert_eq!(manager.session(id).unwrap().name, "检查这个项目");
    manager.rename_session(id, "指定名称".into()).unwrap();
    let assistant = AssistantMessage {
        content: vec![ModelContent::ToolCall(
            furica_executor::text_model::ToolCall {
                call_id: "call-a".into(),
                name: "read".into(),
                arguments: json!({"path":"file"}),
            },
        )],
        continuation: Some(ModelContinuation {
            source: "model-a".into(),
            data: json!({"opaque":"signed"}),
        }),
    };
    manager
        .append_message(
            id,
            MessageSource::Model {
                source: "model-a".into(),
            },
            ModelMessage::Assistant(assistant.clone()),
            MessageState::Complete,
        )
        .unwrap();
    manager
        .append_message(
            id,
            MessageSource::Tool {
                name: Some("read".into()),
            },
            ModelMessage::ToolResult {
                call_id: "call-a".into(),
                result: json!({"text":"contents"}),
            },
            MessageState::Complete,
        )
        .unwrap();
    assert_eq!(
        manager.main_history(id).unwrap(),
        vec![
            ModelMessage::User("检查这个项目".into()),
            ModelMessage::Assistant(assistant),
            ModelMessage::ToolResult {
                call_id: "call-a".into(),
                result: json!({"text":"contents"})
            }
        ]
    );
    let data = manager.snapshot().unwrap();
    data.validate().unwrap();
    assert_eq!(data.tool_calls.len(), 1);
    assert_eq!(data.tool_calls[0].state, ToolCallState::Completed);
    // Complete output records must reproduce the runtime data, including opaque continuation.
    let mut received_messages = std::collections::HashMap::new();
    let mut received_tools = std::collections::HashMap::new();
    while let Some((sequence, events)) = manager.pending_messages().unwrap() {
        for event in events {
            match event {
                SessionEvent::MessageRecorded(m) => {
                    received_messages.insert(m.id, serde_json::to_value(m).unwrap());
                }
                SessionEvent::ToolCallRecorded(t) => {
                    received_tools.insert(t.id, serde_json::to_value(t).unwrap());
                }
                _ => (),
            }
        }
        manager.acknowledge_messages(sequence).unwrap();
    }
    for message in &data.messages {
        assert_eq!(
            received_messages[&message.id],
            serde_json::to_value(message).unwrap()
        );
    }
    for tool in &data.tool_calls {
        assert_eq!(
            received_tools[&tool.id],
            serde_json::to_value(tool).unwrap()
        );
    }
    assert!(
        data.messages
            .windows(2)
            .all(|m| m[0].sequence < m[1].sequence)
    );
    let mut broken = data.clone();
    broken.messages[0].session_id = Uuid::new_v4();
    assert!(broken.validate().is_err());
    let mut broken = data.clone();
    broken.messages[1].sequence = broken.messages[0].sequence;
    assert!(broken.validate().is_err());
    manager.archive_session(id).unwrap();
    assert!(
        manager
            .prepare_start(id, "archived", "work".into())
            .is_err()
    );
    assert!(
        manager
            .append_message(
                id,
                MessageSource::UserText,
                ModelMessage::User("next".into()),
                MessageState::Complete
            )
            .is_err()
    );
}

#[test]
fn a_rejected_tool_batch_leaves_no_partial_records_and_completed_ids_can_be_reused() {
    let (manager, _, _dir) = setup(limits());
    let id = manager.create_session().unwrap().id;
    let call = furica_executor::text_model::ToolCall {
        call_id: "call-1".into(),
        name: "read".into(),
        arguments: json!({}),
    };
    let message = |calls: Vec<furica_executor::text_model::ToolCall>| {
        ModelMessage::Assistant(AssistantMessage {
            content: calls.into_iter().map(ModelContent::ToolCall).collect(),
            continuation: None,
        })
    };
    assert!(
        manager
            .append_message(
                id,
                MessageSource::Model {
                    source: "model".into()
                },
                message(vec![call.clone(), call.clone()]),
                MessageState::Complete
            )
            .is_err()
    );
    let data = manager.snapshot().unwrap();
    assert!(data.messages.is_empty() && data.tool_calls.is_empty());
    for value in ["first", "second"] {
        manager
            .append_message(
                id,
                MessageSource::Model {
                    source: "model".into(),
                },
                message(vec![call.clone()]),
                MessageState::Complete,
            )
            .unwrap();
        manager
            .append_message(
                id,
                MessageSource::Tool {
                    name: Some("read".into()),
                },
                ModelMessage::ToolResult {
                    call_id: "call-1".into(),
                    result: json!(value),
                },
                MessageState::Complete,
            )
            .unwrap();
    }
    let data = manager.snapshot().unwrap();
    data.validate().unwrap();
    assert_eq!(data.tool_calls.len(), 2);
    assert_eq!(data.tool_calls[0].output, Some(json!("first")));
    assert_eq!(data.tool_calls[1].output, Some(json!("second")));
}

#[tokio::test(flavor = "multi_thread")]
async fn concurrent_preparation_and_message_acknowledgements_execute_once() {
    let (manager, fake, _dir) = setup(limits());
    let id = manager.create_session().unwrap().id;
    let mut workers = Vec::new();
    for _ in 0..16 {
        let manager = manager.clone();
        workers.push(tokio::spawn(async move {
            manager
                .prepare_start(id, "same", "one command".into())
                .unwrap()
        }));
    }
    let mut ids = std::collections::HashSet::new();
    for w in workers {
        ids.insert(w.await.unwrap().id);
    }
    assert_eq!(ids.len(), 1);
    let run_id = *ids.iter().next().unwrap();
    let mut workers = Vec::new();
    for _ in 0..16 {
        let manager = manager.clone();
        workers.push(tokio::spawn(async move {
            super::acknowledge_all(&manager).unwrap()
        }));
    }
    for w in workers {
        w.await.unwrap();
    }
    wait_run(&manager, run_id).await;
    assert_eq!(fake.prompts.lock().unwrap().len(), 1);
    manager.snapshot().unwrap().validate().unwrap();
    manager
        .shutdown(std::time::Duration::from_secs(1))
        .await
        .unwrap();
}
