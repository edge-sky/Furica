mod support;
use furica_executor::{
    conversation::{MessageContent, MessageRoute, RunState},
    text_model::ModelMessage,
};
use serde_json::json;
use std::sync::{Arc, atomic::Ordering};
use support::*;

#[tokio::test]
async fn text_runs_model_tools_after_message_delivery_is_durable() {
    let dir = tempfile::tempdir().unwrap();
    let model = Arc::new(Model::default());
    model.script.lock().unwrap().extend([
        tool("prepare_run", "task-1", json!({"prompt":"implement task"})),
        answer("task accepted"),
    ]);
    let execution = Arc::new(Execution::new(dir.path().join("configuration.sqlite3")));
    let orchestrator = model_orchestrator(
        dir.path(),
        config(dir.path()),
        model.clone(),
        execution.clone(),
        false,
    )
    .await;
    orchestrator.input("please execute".into()).await.unwrap();
    until(|| execution.prompts.load(Ordering::Acquire) == 1).await;
    assert!(execution.saved_prepared.load(Ordering::Acquire));
    tokio::time::timeout(std::time::Duration::from_secs(3), async {
        loop {
            let data = orchestrator.query().await.unwrap();
            if data
                .runs
                .first()
                .is_some_and(|run| run.state == RunState::Completed)
                && let Some(event) = data.messages.iter().find(|m| {
                    matches!(&m.content,
                    MessageContent::Model(ModelMessage::ExecutionContext(v))
                        if v.get("acp_completed").is_some())
                        && m.route.is_some()
                })
            {
                assert_eq!(event.route, Some(MessageRoute::Direct));
                let MessageContent::Model(ModelMessage::ExecutionContext(v)) = &event.content
                else {
                    unreachable!()
                };
                assert_eq!(v["acp_completed"]["run_id"], data.runs[0].id.to_string());
                assert_eq!(v["acp_completed"]["result"]["text"], "task completed");
                let page = orchestrator
                    .page(None, "messages".into(), 0, 50)
                    .await
                    .unwrap();
                assert!(
                    !page["items"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .any(|m| m["id"] == event.id.to_string())
                );
                assert!(data.runs[0].tags.contains("fixture"));
                let run = &data.runs[0];
                let remote = format!("remote-{}", run.id);
                assert_eq!(run.session_id.as_deref(), Some(remote.as_str()));
                let page = orchestrator
                    .page(Some("fixture".into()), "runs".into(), 0, 1)
                    .await
                    .unwrap();
                assert_eq!(page["total"], 1);
                assert_eq!(page["items"][0]["sessionId"], remote);
                assert_eq!(page["items"][0]["agent_reply"], "task completed");
                assert_eq!(
                    orchestrator
                        .page(Some("other".into()), "runs".into(), 0, 1)
                        .await
                        .unwrap()["total"],
                    0
                );
                let replay = orchestrator.agent_history(run.id).await.unwrap();
                assert_eq!(replay[0]["sessionId"], remote);
                assert_eq!(replay[0]["text"], "only from history");
                let journal = serde_json::to_string(&orchestrator.query().await.unwrap()).unwrap();
                assert!(!journal.contains("only from history"));
                assert!(!journal.contains("implement task"));
                // Only the public terminal summary can be routed, never the prompt or raw history.
                assert!(!journal.contains("agent_history"));
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert!(
        model
            .calls
            .lock()
            .unwrap()
            .iter()
            .all(|r| r.tools.iter().all(|t| t.name != "speak"))
    );
    orchestrator.shutdown().await.unwrap();
}

#[tokio::test]
async fn react_memory_excludes_messages_without_matching_tags() {
    let dir = tempfile::tempdir().unwrap();
    let model = Arc::new(Model::default());
    let execution = Arc::new(Execution::new(dir.path().join("configuration.sqlite3")));
    let orchestrator = model_orchestrator(
        dir.path(),
        config(dir.path()),
        model.clone(),
        execution,
        false,
    )
    .await;
    for (tag, input, reply) in [
        ("A", "private topic A", "answer A"),
        ("B", "private topic B", "answer B"),
    ] {
        model.script.lock().unwrap().extend([
            answer(&json!({"tags":[tag]}).to_string()),
            answer(reply),
            answer(&json!({"tags":[tag]}).to_string()),
        ]);
        orchestrator.input(input.into()).await.unwrap();
        until(|| model.calls.lock().unwrap().len() >= if tag == "A" { 3 } else { 6 }).await;
    }
    {
        let calls = model.calls.lock().unwrap();
        let b_request = calls
            .iter()
            .find(|request| {
                request.instructions.as_deref() == Some("business")
                    && request
                        .messages
                        .iter()
                        .any(|m| matches!(m,ModelMessage::User(t) if t=="private topic B"))
            })
            .unwrap();
        assert!(
            !b_request
                .messages
                .iter()
                .any(|m| matches!(m,ModelMessage::User(t) if t.contains("topic A")))
        );
    }
    orchestrator.shutdown().await.unwrap();
}
