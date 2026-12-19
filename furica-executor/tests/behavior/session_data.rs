use super::{OrchestratorExecution, limits, setup, task_fixture::FakeExecutor, wait_run};
use furica_executor::{conversation::*, text_model::*};
use serde_json::json;
use std::sync::Arc;
use uuid::Uuid;

#[tokio::test]
async fn delivery_is_retained_ordered_and_only_acknowledged_tasks_start() {
    let (manager, fake, _dir) = setup(limits());
    let first = manager.prepare_start("first", "first".into()).unwrap();
    let (sequence, messages) = manager.pending_messages().unwrap().unwrap();
    let prepared = sequence;
    assert!(manager.acknowledge_messages(sequence + 1).is_err());
    assert!(fake.prompts.lock().unwrap().is_empty());
    assert!(
        messages
            .iter()
            .any(|e| matches!(e,JournalEvent::RunChanged { run } if run.id==first.id && run.session_id.is_none()))
    );
    let later = manager.prepare_start("second", "second".into()).unwrap();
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
    let run = manager.prepare_start("one", "work".into()).unwrap();
    let data = manager.snapshot().unwrap();
    let (executor, fake) = FakeExecutor::new();
    let imported =
        Conversation::new(data, Arc::new(executor), dir.path().into(), limits()).unwrap();
    assert_eq!(imported.run(run.id).unwrap().state, RunState::Interrupted);
    let (_, messages) = imported.pending_messages().unwrap().unwrap();
    assert!(
        messages.iter().any(
            |e| matches!(e,JournalEvent::RunChanged{run:r,..} if r.state==RunState::Interrupted)
        )
    );
    super::acknowledge_all(&imported).unwrap();
    assert!(fake.prompts.lock().unwrap().is_empty());
}

#[tokio::test]
async fn delivery_acknowledgement_never_restarts_cancelled_or_stopped_work() {
    let (manager, fake, _dir) = setup(limits());
    let first = manager.prepare_start("first", "first".into()).unwrap();
    manager.cancel_run(first.id).unwrap();
    super::acknowledge_all(&manager).unwrap();
    let second = manager.prepare_start("second", "second".into()).unwrap();
    manager
        .shutdown(std::time::Duration::from_secs(1))
        .await
        .unwrap();
    super::acknowledge_all(&manager).unwrap();
    assert_eq!(manager.run(first.id).unwrap().state, RunState::Cancelled);
    assert_eq!(manager.run(second.id).unwrap().state, RunState::Cancelled);
    assert!(fake.prompts.lock().unwrap().is_empty());
}

#[test]
fn pending_delivery_is_not_evicted_when_orchestrator_falls_behind() {
    let (manager, _, _dir) = setup(limits());
    for i in 0..300 {
        manager
            .append_message(
                MessageSource::UserText,
                ModelMessage::User(format!("message-{i}")),
                MessageState::Complete,
            )
            .unwrap();
    }
    for expected in 1..=300 {
        let (sequence, _) = manager.pending_messages().unwrap().unwrap();
        assert_eq!(sequence, expected);
        manager.acknowledge_messages(sequence).unwrap();
    }
    assert!(manager.pending_messages().unwrap().is_none());
    assert_eq!(manager.main_history().unwrap().len(), 300);
}

#[test]
fn failed_admission_leaves_no_orphan_run_and_retry_executes_once() {
    let (manager, fake, _dir) = setup(limits());
    assert!(manager.prepare_start("retry", "task".into()).is_err()); // no Tokio runtime
    assert!(manager.pending_messages().unwrap().is_none());
    assert!(manager.recent_runs(1).unwrap().is_empty());
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            let run = manager.prepare_start("retry", "task".into()).unwrap();
            manager.acknowledge_messages(1).unwrap();
            wait_run(&manager, run.id).await;
            manager.acknowledge_messages(1).unwrap();
            assert_eq!(fake.prompts.lock().unwrap().len(), 1);
            manager
                .shutdown(std::time::Duration::from_secs(1))
                .await
                .unwrap();
        });
}

#[tokio::test]
async fn orchestrator_acp_queries_are_run_scoped_and_do_not_start_execution() {
    let (manager, fake, _dir) = setup(limits());
    let run = manager.prepare_start("first", "first".into()).unwrap();
    let status = manager.status(run.id).unwrap();
    assert_eq!(status.run.state, RunState::Prepared);
    assert!(status.pending_questions.is_empty());
    assert!(manager.status(Uuid::new_v4()).is_err());
    assert!(fake.prompts.lock().unwrap().is_empty());
}

#[test]
fn orchestrator_context_preserves_sources_continuations_order_and_tool_results() {
    let (manager, _, _dir) = setup(limits());
    manager
        .append_message(
            MessageSource::UserVoice {
                stt: Some("stt-a".into()),
            },
            ModelMessage::User("检查这个项目".into()),
            MessageState::Complete,
        )
        .unwrap();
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
            MessageSource::Model {
                source: "model-a".into(),
            },
            ModelMessage::Assistant(assistant.clone()),
            MessageState::Complete,
        )
        .unwrap();
    manager
        .append_message(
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
        manager.main_history().unwrap(),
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
                JournalEvent::MessageRecorded(m) => {
                    received_messages.insert(m.id, serde_json::to_value(m).unwrap());
                }
                JournalEvent::ToolCallRecorded(t) => {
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
    broken.messages[0].role = MessageRole::System;
    assert!(broken.validate().is_err());
    let mut broken = data.clone();
    broken.messages[1].sequence = broken.messages[0].sequence;
    assert!(broken.validate().is_err());
}

#[test]
fn a_rejected_tool_batch_leaves_no_partial_records_and_completed_ids_can_be_reused() {
    let (manager, _, _dir) = setup(limits());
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
                MessageSource::Model {
                    source: "model".into(),
                },
                message(vec![call.clone()]),
                MessageState::Complete,
            )
            .unwrap();
        manager
            .append_message(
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
    let mut workers = Vec::new();
    for _ in 0..16 {
        let manager = manager.clone();
        workers.push(tokio::spawn(async move {
            manager.prepare_start("same", "one command".into()).unwrap()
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

#[tokio::test]
async fn a_retried_acp_request_keeps_its_receipt_when_the_only_slot_is_occupied() {
    use furica_executor::tasks::{
        AcpOperation, TaskCallback, TaskEvent, TaskRequest, TaskScheduler,
    };

    struct Sink;
    #[async_trait::async_trait]
    impl TaskCallback for Sink {
        async fn event(&self, _: Uuid, _: TaskEvent) -> furica_executor::Result<()> {
            Ok(())
        }
    }
    let (manager, fake, _dir) = setup(limits());
    let scheduler = TaskScheduler::new(1).unwrap();
    let agent = &manager.agents()[0];
    let submit = |key: &str, prompt: &str| {
        scheduler.submit(
            TaskRequest::Acp {
                conversation: manager.clone(),
                operation: AcpOperation::Run {
                    request_key: key.into(),
                    agent_id: agent.id.clone(),
                    workspace_id: agent.workspaces[0].id.clone(),
                    prompt: prompt.into(),
                    tags: Default::default(),
                },
            },
            Arc::new(Sink),
        )
    };
    let id = submit("same", "one").unwrap();
    assert_eq!(submit("same", "one").unwrap(), id);
    assert!(submit("same", "different").is_err());
    assert!(submit("other", "one").is_err());
    assert_eq!(manager.recent_runs(10).unwrap().len(), 1);
    super::acknowledge_all(&manager).unwrap();
    wait_run(&manager, id).await;
    assert_eq!(fake.prompts.lock().unwrap().len(), 1);
}
