mod support;
use furica_executor::{
    sessions::{MessageContent, RunState},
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
            {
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
async fn router_selects_isolated_contexts_without_client_session_selection() {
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
    let a = seed_session(dir.path());
    let b = seed_session(dir.path());
    for (owner, input, reply) in [
        (a.id, "private topic A", "answer A"),
        (b.id, "private topic B", "answer B"),
    ] {
        model.script.lock().unwrap().extend([
            answer(&json!({"session_id":owner}).to_string()),
            answer(reply),
            answer("{\"update\":false}"),
        ]);
        orchestrator.input(input.into()).await.unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(3),async {loop {let data=orchestrator.query().await.unwrap();if data.messages.iter().any(|m|matches!(&m.content,MessageContent::Model(ModelMessage::Assistant(a)) if a.text()==reply)){break;}tokio::task::yield_now().await;}}).await.unwrap();
        until(|| {
            model.calls.lock().unwrap().last().is_some_and(|request| {
                request
                    .instructions
                    .as_ref()
                    .is_some_and(|p| p.starts_with("Decide whether"))
            })
        })
        .await;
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
