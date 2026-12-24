use super::*;
use furica_executor::{
    tasks::{TaskEvent, TaskResult, TaskState},
    text_model::{AssistantMessage, FinishReason, ModelContent, ModelContinuation, ModelResponse},
};
use furica_orchestrator::infrastructure::sqlite::JournalStore;
use std::time::Duration;

async fn shell(directory: &std::path::Path) -> Arc<ShellState> {
    let initial = directory.join("initial.json");
    std::fs::write(
        &initial,
        serde_json::to_vec(&json!({
            "workspace":directory.join("workspace")
        }))
        .unwrap(),
    )
    .unwrap();
    ShellState::new(
        furica_orchestrator::bootstrap::start_embedded(directory.join("data"), Some(initial))
            .await
            .unwrap(),
    )
}

#[tokio::test]
async fn configuration_errors_keep_the_field_path_across_ipc_and_preserve_saved_state() {
    let dir = tempfile::tempdir().unwrap();
    let state = shell(dir.path()).await;
    let original = state.dispatch("configuration", json!({})).await.unwrap();
    let mut candidate = original.clone();
    candidate["models"] = json!({"providers":[{
        "id":"test","name":"Test","base_url":"https://provider.example/v1",
        "protocol":"openai_compatible","api_key":"","models":[]
    }]});
    let error = state
        .dispatch("configuration_save", json!({"configuration":candidate}))
        .await
        .unwrap_err();
    assert_eq!(error["field"], "models.providers[0].api_key");
    assert_eq!(error["code"], "invalid_configuration");
    assert_eq!(
        state.dispatch("configuration", json!({})).await.unwrap(),
        original
    );
    assert_eq!(
        state
            .dispatch("configuration_active", json!({}))
            .await
            .unwrap(),
        original
    );
    state.shutdown().await.unwrap();
}

#[tokio::test]
async fn registry_and_repeated_manual_connections_survive_reload() {
    let dir = tempfile::tempdir().unwrap();
    let state = shell(dir.path()).await;
    let mut candidate = state.dispatch("configuration", json!({})).await.unwrap();
    let command = dir.path().join("acp-agents/demo/1.0.0/launch");
    let manual = || json!({"agent_id": format!("manual:{}:Demo", Uuid::new_v4().simple()), "command": command});
    candidate["acp"] = json!({"agent_id": "registry:demo", "command": command});
    candidate["acp_fallbacks"] = json!([manual(), manual()]);
    state
        .dispatch("configuration_save", json!({"configuration":candidate}))
        .await
        .unwrap();
    state
        .dispatch("configuration_reload", json!({}))
        .await
        .unwrap();
    let active = state
        .dispatch("configuration_active", json!({}))
        .await
        .unwrap();
    assert_eq!(active["acp"]["agent_id"], "registry:demo");
    assert_eq!(active["acp_fallbacks"].as_array().unwrap().len(), 2);
    for i in 0..2 {
        assert_eq!(
            active["acp_fallbacks"][i]["agent_id"],
            candidate["acp_fallbacks"][i]["agent_id"]
        );
        assert_eq!(
            active["acp_fallbacks"][i]["command"],
            candidate["acp"]["command"]
        );
    }
    state.shutdown().await.unwrap();
}

#[tokio::test]
async fn task_queries_reuse_orchestrator_projection_and_durable_history() {
    let dir = tempfile::tempdir().unwrap();
    let state = shell(dir.path()).await;
    let store = JournalStore::new(
        dir.path().join("data/configuration.sqlite3"),
        64 * 1024 * 1024,
    );
    let task = Uuid::new_v4();
    let result = TaskResult::Model(ModelResponse {
        message: AssistantMessage {
            content: vec![ModelContent::Text("visible reply".into())],
            continuation: Some(ModelContinuation {
                source: "provider".into(),
                data: json!({"private":"opaque"}),
            }),
        },
        finish_reason: FinishReason::Complete,
        usage: None,
    });
    for event in [
        TaskEvent::State(TaskState::Running),
        TaskEvent::Result(result),
        TaskEvent::State(TaskState::Completed),
    ] {
        store.task_event(task, "reply", &event).unwrap();
    }
    let page = state
        .dispatch("tasks", json!({"offset":0,"limit":51}))
        .await
        .unwrap();
    assert_eq!(page[0]["task_id"], task.to_string());
    assert_eq!(page[0]["purpose"], "reply");
    assert_eq!(
        state.dispatch("background_tasks", json!({})).await.unwrap(),
        json!([])
    );
    assert_eq!(
        state.dispatch("tasks", json!({"offset":1})).await.unwrap(),
        json!([])
    );
    let detail = state
        .dispatch("task", json!({"task_id":task}))
        .await
        .unwrap();
    assert_eq!(
        detail,
        json!({"task_id":task,"state":"Completed","result":{"text":"visible reply"},"error":null})
    );
    assert!(!detail.to_string().contains("opaque"));
    // Persisted history is queryable even when the task is absent from Executor's cache.
    assert!(
        state
            .dispatch("task_cancel", json!({"task_id":task}))
            .await
            .unwrap_err()
            .as_str()
            .unwrap()
            .starts_with("not_found:")
    );
    assert!(
        state
            .dispatch(
                "task_steering",
                json!({"task_id":task,"text":"additional request"})
            )
            .await
            .unwrap_err()
            .as_str()
            .unwrap()
            .starts_with("not_found:")
    );
    assert!(
        state
            .dispatch("task_forget", json!({"task_id":task}))
            .await
            .is_err()
    );
    assert_eq!(
        state
            .dispatch("task", json!({"task_id":task}))
            .await
            .unwrap(),
        detail
    );
    state.shutdown().await.unwrap();
}

#[tokio::test]
async fn queries_and_interrupt_do_not_wait_for_platform_gate_and_exit_rejects_new_calls() {
    let dir = tempfile::tempdir().unwrap();
    let state = shell(dir.path()).await;
    let gate = state.gate.lock().await;
    tokio::time::timeout(Duration::from_secs(1), async {
        assert_eq!(
            state.dispatch("health", json!({})).await.unwrap()["ready"],
            true
        );
        assert_eq!(state.dispatch("tasks", json!({})).await.unwrap(), json!([]));
        assert_eq!(
            state.dispatch("attention_items", json!({})).await.unwrap(),
            json!([])
        );
        assert_eq!(
            state.dispatch("background_tasks", json!({})).await.unwrap(),
            json!([])
        );
        assert_eq!(
            state.dispatch("interrupt", json!({})).await.unwrap(),
            Value::Null
        );
    })
    .await
    .expect("queries and interrupt must not share the platform gate");
    drop(gate);
    state.shutdown().await.unwrap();
    assert_eq!(
        state.dispatch("health", json!({})).await.unwrap_err(),
        "客户端正在退出"
    );
    assert_eq!(
        state
            .dispatch("attention_items", json!({}))
            .await
            .unwrap_err(),
        "客户端正在退出"
    );
    assert_eq!(
        state
            .dispatch("background_tasks", json!({}))
            .await
            .unwrap_err(),
        "客户端正在退出"
    );
    assert_eq!(
        state
            .dispatch("ignore_attention", json!({"id": Uuid::new_v4()}))
            .await
            .unwrap_err(),
        "客户端正在退出"
    );
}

#[tokio::test]
async fn ipc_validates_task_identity_and_pagination_and_uses_unbound_input() {
    let dir = tempfile::tempdir().unwrap();
    let state = shell(dir.path()).await;
    for args in [
        json!({"offset":-1}),
        json!({"offset":"0"}),
        json!({"limit":0}),
        json!({"limit":201}),
    ] {
        assert!(state.dispatch("tasks", args).await.is_err());
    }
    for operation in ["task", "task_cancel", "task_steering", "task_forget"] {
        assert!(
            state
                .dispatch(operation, json!({"task_id":"bad-id"}))
                .await
                .is_err()
        );
    }
    assert!(
        state
            .dispatch("input", json!({"text":"hello"}))
            .await
            .unwrap_err()
            .as_str()
            .unwrap()
            .starts_with("model_unavailable:")
    );
    assert_eq!(
        state.dispatch("messages", json!({})).await.unwrap()["items"],
        json!([])
    );
    assert!(
        state
            .dispatch("messages", json!({"session_id":"invalid"}))
            .await
            .is_err()
    );
    assert!(state.dispatch("sessions", json!({})).await.is_err());
    assert_eq!(
        state
            .dispatch("messages", json!({"tag":"话题"}))
            .await
            .unwrap()["total"],
        0
    );
    assert!(state.dispatch("text", json!({"text":"old"})).await.is_err());
    state.shutdown().await.unwrap();
}

#[tokio::test]
async fn question_ipc_requires_both_identifiers_and_a_pending_request() {
    let dir = tempfile::tempdir().unwrap();
    let state = shell(dir.path()).await;
    assert_eq!(
        state
            .dispatch("pending_questions", json!({}))
            .await
            .unwrap(),
        json!([])
    );
    let mut request = json!({"answer":{"action":"cancel"}});
    assert!(
        state
            .dispatch("answer_question", request.clone())
            .await
            .is_err()
    );
    request["run_id"] = json!(Uuid::new_v4());
    assert!(
        state
            .dispatch("answer_question", request.clone())
            .await
            .is_err()
    );
    request["question_id"] = json!(Uuid::new_v4());
    assert!(
        state
            .dispatch("answer_question", request)
            .await
            .unwrap_err()
            .as_str()
            .unwrap()
            .starts_with("interaction_conflict:")
    );
    state.orchestrator.shutdown().await.unwrap();
}

#[tokio::test]
async fn attention_ipc_lists_items_validates_id_and_propagates_errors() {
    let dir = tempfile::tempdir().unwrap();
    let state = shell(dir.path()).await;
    assert_eq!(
        state.dispatch("attention_items", json!({})).await.unwrap(),
        json!([])
    );
    assert_eq!(
        state
            .dispatch("ignore_attention", json!({}))
            .await
            .unwrap_err(),
        "缺少 id"
    );
    assert_eq!(
        state
            .dispatch("ignore_attention", json!({"id": 123}))
            .await
            .unwrap_err(),
        "缺少 id"
    );
    assert_eq!(
        state
            .dispatch("ignore_attention", json!({"id": "bad-id"}))
            .await
            .unwrap_err(),
        "无效的 id"
    );
    match state
        .dispatch("ignore_attention", json!({"id": Uuid::new_v4()}))
        .await
    {
        Ok(value) => assert_eq!(value, Value::Null),
        Err(error) => assert!(
            error.as_str().is_some_and(|message| message.contains(": ")),
            "unexpected error shape: {error:?}"
        ),
    }

    // Stop Orchestrator directly and break storage access without setting Shell's exit flag
    // so both attention operations exercise Orchestrator error propagation.
    state.orchestrator.shutdown().await.unwrap();
    let database = dir.path().join("data/configuration.sqlite3");
    let _ = std::fs::remove_file(&database);
    let _ = std::fs::create_dir(&database);
    for (operation, args) in [
        ("attention_items", json!({})),
        ("ignore_attention", json!({"id": Uuid::new_v4()})),
    ] {
        let error = state.dispatch(operation, args).await.unwrap_err();
        let message = error.as_str().unwrap();
        assert_ne!(message, "客户端正在退出");
        assert!(
            message.contains(": "),
            "expected orchestrator_error format for {operation}, got: {message}"
        );
    }
}
