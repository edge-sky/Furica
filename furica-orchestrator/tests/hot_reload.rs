mod support;

use furica_orchestrator::{
    Orchestrator,
    configuration::application::OrchestratorConfig,
    infrastructure::{components, sqlite::ConfigStore},
};
use serde_json::{Value, json};
use std::{
    path::Path,
    sync::{Arc, atomic::Ordering},
    time::Duration,
};
use support::*;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    sync::{Notify, mpsc},
    task::JoinHandle,
};
use tokio_util::sync::CancellationToken;

fn minimal(directory: &Path) -> OrchestratorConfig {
    let mut config = config(directory);
    config.models = Default::default();
    config.acp = None;
    config
}

async fn start(config: OrchestratorConfig) -> Arc<Orchestrator> {
    let path = config.workspace.join("configuration.sqlite3");
    ConfigStore::open(&path, Some(&config)).unwrap();
    let resources = components::load(&config, &config.workspace).await.unwrap();
    Orchestrator::new(resources, path).await.unwrap()
}

async fn read_request(socket: &mut tokio::net::TcpStream) -> Value {
    let mut bytes = Vec::new();
    let mut buffer = [0; 4096];
    loop {
        let read = socket.read(&mut buffer).await.unwrap();
        assert_ne!(read, 0);
        bytes.extend_from_slice(&buffer[..read]);
        if let Some(end) = bytes.windows(4).position(|window| window == b"\r\n\r\n") {
            let headers = std::str::from_utf8(&bytes[..end]).unwrap();
            let length: usize = headers
                .lines()
                .find_map(|line| {
                    line.to_ascii_lowercase()
                        .strip_prefix("content-length: ")
                        .map(str::to_owned)
                })
                .unwrap()
                .parse()
                .unwrap();
            if bytes.len() >= end + 4 + length {
                return serde_json::from_slice(&bytes[end + 4..end + 4 + length]).unwrap();
            }
        }
    }
}

async fn provider() -> (
    String,
    mpsc::UnboundedReceiver<Value>,
    Arc<Notify>,
    CancellationToken,
    JoinHandle<()>,
) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}/chat", listener.local_addr().unwrap());
    let (tx, rx) = mpsc::unbounded_channel();
    let closed = Arc::new(Notify::new());
    let stopped = CancellationToken::new();
    let stop = stopped.clone();
    let disconnected = closed.clone();
    let task = tokio::spawn(async move {
        let mut connections = tokio::task::JoinSet::new();
        loop {
            let accepted = tokio::select! {
                _ = stop.cancelled() => break,
                accepted = listener.accept() => accepted.unwrap(),
            };
            let (mut socket, _) = accepted;
            let tx = tx.clone();
            let disconnected = disconnected.clone();
            connections.spawn(async move {
                let request = read_request(&mut socket).await;
                if let Some(answer) = internal_answer(&request) { write_answer(&mut socket,&answer).await; return; }
                let hold = request["messages"].as_array().unwrap().last().unwrap()["content"]
                    .as_str().is_some_and(|s| s.ends_with("\nhold"));
                tx.send(request).unwrap();
                if hold {
                    socket.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n").await.unwrap();
                    let mut buffer = [0; 32];
                    let _ = socket.read(&mut buffer).await;
                    disconnected.notify_one();
                } else {
                    let body = concat!(
                        "data: {\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"reply\"},\"finish_reason\":null}]}\n\n",
                        "data: {\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
                        "data: [DONE]\n\n"
                    );
                    socket.write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).as_bytes()).await.unwrap();
                }
            });
        }
        connections.abort_all();
        while connections.join_next().await.is_some() {}
    });
    (endpoint, rx, closed, stopped, task)
}

async fn completed(orchestrator: &Orchestrator, count: usize) {
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let page = orchestrator
                .page(None, "messages".into(), 0, 200)
                .await
                .unwrap();
            if page["items"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|m| m["category"] == "execution_result")
                .count()
                >= count
            {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn update_rebuilds_model_and_reload_applies_sql_and_same_config_prompt_edits() {
    let directory = tempfile::tempdir().unwrap();
    let (endpoint_a, mut requests_a, _, stop_a, task_a) = provider().await;
    let (endpoint_b, mut requests_b, _, stop_b, task_b) = provider().await;
    let mut initial = config(directory.path());
    initial.acp = None;
    let mut value = serde_json::to_value(initial).unwrap();
    value["models"]["providers"][0]["base_url"] =
        json!(endpoint_a.trim_end_matches("/chat/completions"));
    let initial: OrchestratorConfig = serde_json::from_value(value).unwrap();
    std::fs::write(
        directory.path().join("system-prompt.toml"),
        "system = 'initial'",
    )
    .unwrap();
    let orchestrator = start(initial).await;
    orchestrator.input("first".into()).await.unwrap();
    let request = requests_a.recv().await.unwrap();
    assert_eq!(request["model"], "test");
    assert_eq!(request["messages"][0]["content"], "initial");
    completed(&orchestrator, 1).await;

    let mut changed = serde_json::to_value(orchestrator.config()).unwrap();
    let workspace = directory.path().join("新工作区");
    std::fs::create_dir(&workspace).unwrap();
    changed["workspace"] = json!(workspace);
    changed["models"]["providers"][0]["base_url"] =
        json!(endpoint_b.trim_end_matches("/chat/completions"));
    changed["models"]["providers"][0]["models"][0]["id"] = json!("second");
    changed["models"]["default"]["model"] = json!("second");
    changed["limits"]["max_output_tokens"] = json!(91);
    std::fs::write(
        directory.path().join("system-prompt.toml"),
        "system = 'updated {{language}} {{workspace}}'",
    )
    .unwrap();
    orchestrator
        .update_configuration(serde_json::from_value(changed).unwrap())
        .await
        .unwrap();
    orchestrator.input("second".into()).await.unwrap();
    let request = requests_b.recv().await.unwrap();
    assert_eq!(request["model"], "second");
    assert_eq!(request["max_tokens"], 91);
    assert_eq!(
        request["messages"][0]["content"],
        format!("updated 简体中文 {}", workspace.display())
    );
    completed(&orchestrator, 2).await;

    let (store, _) =
        ConfigStore::open(directory.path().join("configuration.sqlite3"), None).unwrap();
    let mut pending = store.read().unwrap();
    pending.limits.max_output_tokens = 92;
    store.save(&pending).unwrap();
    assert_eq!(
        orchestrator
            .saved_configuration()
            .await
            .unwrap()
            .limits
            .max_output_tokens,
        92
    );
    assert_eq!(orchestrator.config().limits.max_output_tokens, 91);
    orchestrator.reload_configuration().await.unwrap();
    assert_eq!(orchestrator.config().limits.max_output_tokens, 92);
    // No config change: reload must still reread and render the prompt file.
    std::fs::write(
        directory.path().join("system-prompt.toml"),
        "system = 'same config new prompt'",
    )
    .unwrap();
    orchestrator.reload_configuration().await.unwrap();
    orchestrator.input("third".into()).await.unwrap();
    let request = requests_b.recv().await.unwrap();
    assert_eq!(request["max_tokens"], 92);
    assert_eq!(request["messages"][0]["content"], "same config new prompt");
    completed(&orchestrator, 3).await;
    assert!(requests_a.try_recv().is_err());
    orchestrator.shutdown().await.unwrap();
    stop_a.cancel();
    stop_b.cancel();
    task_a.await.unwrap();
    task_b.await.unwrap();
}

#[tokio::test]
async fn failed_candidate_keeps_inflight_request_and_old_configuration() {
    let directory = tempfile::tempdir().unwrap();
    let (endpoint, mut requests, closed, stop, task) = provider().await;
    let mut value = serde_json::to_value(config(directory.path())).unwrap();
    value["acp"] = Value::Null;
    value["models"]["providers"][0]["base_url"] =
        json!(endpoint.trim_end_matches("/chat/completions"));
    std::fs::write(
        directory.path().join("system-prompt.toml"),
        "system = 'initial'",
    )
    .unwrap();
    let orchestrator = start(serde_json::from_value(value).unwrap()).await;
    orchestrator.input("hold".into()).await.unwrap();
    requests.recv().await.unwrap();
    std::fs::write(directory.path().join("system-prompt.toml"), "bad = true").unwrap();
    let mut next = orchestrator.config();
    next.limits.max_output_tokens = 93;
    assert_eq!(
        orchestrator
            .update_configuration(next)
            .await
            .unwrap_err()
            .code,
        "invalid_system_prompt"
    );
    assert_eq!(orchestrator.config().limits.max_output_tokens, 4096);
    assert_eq!(
        orchestrator
            .saved_configuration()
            .await
            .unwrap()
            .limits
            .max_output_tokens,
        4096
    );
    assert!(
        tokio::time::timeout(Duration::from_millis(50), closed.notified())
            .await
            .is_err()
    );
    // Removing the model cancels the active stream without replaying its input.
    let mut removed = orchestrator.config();
    removed.models = Default::default();
    removed.limits.max_output_tokens = 94;
    orchestrator.update_configuration(removed).await.unwrap();
    tokio::time::timeout(Duration::from_secs(2), closed.notified())
        .await
        .unwrap();
    assert_eq!(orchestrator.health().await["text_available"], false);
    assert_eq!(
        orchestrator
            .input("no model".into())
            .await
            .unwrap_err()
            .code,
        "model_unavailable"
    );
    assert!(requests.try_recv().is_err());
    orchestrator.shutdown().await.unwrap();
    stop.cancel();
    task.await.unwrap();
}

#[tokio::test]
async fn update_interrupts_acp_questions_and_voice_and_keeps_history() {
    let directory = tempfile::tempdir().unwrap();
    let model = Arc::new(Model::default());
    model.script.lock().unwrap().push_back(tool(
        "prepare_run",
        "run",
        json!({"prompt":"long task"}),
    ));
    let executor = Arc::new(Execution::new(
        directory.path().join("configuration.sqlite3"),
    ));
    executor.hold.store(true, Ordering::Release);
    executor.ask.store(true, Ordering::Release);
    let orchestrator = model_orchestrator(
        directory.path(),
        config(directory.path()),
        model,
        executor.clone(),
        true,
    )
    .await;
    orchestrator.input("run".into()).await.unwrap();
    until(|| executor.prompts.load(Ordering::Acquire) == 1).await;
    let pending = tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            let pending = orchestrator.pending_questions().await.unwrap();
            if !pending.as_array().unwrap().is_empty() {
                break pending;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    let lease = orchestrator.open_voice_input("shell".into()).await.unwrap();
    let mut removed = orchestrator.config();
    removed.models = Default::default();
    removed.acp = None;
    tokio::time::timeout(
        Duration::from_secs(3),
        orchestrator.update_configuration(removed),
    )
    .await
    .unwrap()
    .unwrap();
    let data = orchestrator.query().await.unwrap();
    assert!(!data.messages.is_empty());
    assert_eq!(orchestrator.pending_questions().await.unwrap(), json!([]));
    assert!(
        orchestrator
            .answer_question(
                data.runs[0].id,
                serde_json::from_value(pending[0]["id"].clone()).unwrap(),
                furica_executor::conversation::Answer::Cancel,
            )
            .await
            .is_err()
    );
    assert!(data.runs[0].state.is_terminal());
    assert_eq!(orchestrator.health().await["acp_available"], false);
    assert!(
        orchestrator
            .close_voice(
                serde_json::from_value(lease["channel_id"].clone()).unwrap(),
                lease["voice_token"].as_str().unwrap()
            )
            .await
            .is_err()
    );
    assert_eq!(executor.prompts.load(Ordering::Acquire), 1);
    orchestrator.reload_configuration().await.unwrap();
    orchestrator.shutdown().await.unwrap();
}

#[tokio::test]
async fn startup_changes_are_rejected_without_partial_save_or_task_disruption() {
    let directory = tempfile::tempdir().unwrap();
    let initial = minimal(directory.path());
    let orchestrator = start(initial.clone()).await;
    for (field, value) in [
        ("limits.channel_capacity", json!(64)),
        ("limits.context_max_bytes", json!(1024)),
    ] {
        let mut changed = serde_json::to_value(&initial).unwrap();
        if let Some((parent, child)) = field.split_once('.') {
            changed[parent][child] = value;
        } else {
            changed[field] = value;
        }
        changed["limits"]["inference_timeout_ms"] = json!(42_000);
        let error = orchestrator
            .update_configuration(serde_json::from_value(changed).unwrap())
            .await
            .unwrap_err();
        assert_eq!(error.code, "restart_required");
        assert_eq!(error.field.as_deref(), Some(field));
        assert_eq!(
            orchestrator
                .saved_configuration()
                .await
                .unwrap()
                .limits
                .inference_timeout_ms,
            60_000
        );
        assert_eq!(orchestrator.config().limits.inference_timeout_ms, 60_000);
        assert_eq!(orchestrator.health().await["ready"], true);
    }
    // SQL changes are retained on a rejected explicit reload.
    let (store, _) =
        ConfigStore::open(directory.path().join("configuration.sqlite3"), None).unwrap();
    let mut external = initial.clone();
    external.limits.channel_capacity = 64;
    store.save(&external).unwrap();
    assert_eq!(
        orchestrator.reload_configuration().await.unwrap_err().code,
        "restart_required"
    );
    assert_eq!(store.read().unwrap().limits.channel_capacity, 64);
    assert_eq!(
        orchestrator.config().limits.channel_capacity,
        initial.limits.channel_capacity
    );
    orchestrator.shutdown().await.unwrap();
}

#[tokio::test]
async fn workspace_changes_apply_on_save_and_reload_and_reject_unavailable_folders() {
    let directory = tempfile::tempdir().unwrap();
    let initial = minimal(directory.path());
    let orchestrator = start(initial.clone()).await;
    let db_path = directory.path().join("configuration.sqlite3");
    for path in [directory.path().join("missing"), db_path.clone()] {
        let mut next = initial.clone();
        next.workspace = path;
        let error = orchestrator.update_configuration(next).await.unwrap_err();
        assert_eq!(error.field.as_deref(), Some("workspace"));
        assert_eq!(orchestrator.config().workspace, initial.workspace);
        assert_eq!(
            orchestrator.saved_configuration().await.unwrap().workspace,
            initial.workspace
        );
        assert_eq!(orchestrator.health().await["ready"], true);
    }

    let mut next = initial;
    next.workspace = directory.path().join("second workspace");
    std::fs::create_dir(&next.workspace).unwrap();
    orchestrator
        .update_configuration(next.clone())
        .await
        .unwrap();
    assert_eq!(orchestrator.config().workspace, next.workspace);
    assert_eq!(
        orchestrator.saved_configuration().await.unwrap().workspace,
        next.workspace
    );
    assert!(!next.workspace.join("configuration.sqlite3").exists());
    assert_eq!(orchestrator.health().await["ready"], true);

    let (store, _) = ConfigStore::open(db_path, None).unwrap();
    next.workspace = directory.path().to_owned();
    store.save(&next).unwrap();
    orchestrator.reload_configuration().await.unwrap();
    assert_eq!(orchestrator.config().workspace, next.workspace);
    assert_eq!(orchestrator.health().await["ready"], true);
    orchestrator.shutdown().await.unwrap();
}

#[tokio::test]
async fn save_failure_leaves_orchestrator_unready_and_reload_can_recover() {
    let directory = tempfile::tempdir().unwrap();
    let orchestrator = start(minimal(directory.path())).await;
    let db = rusqlite::Connection::open(directory.path().join("configuration.sqlite3")).unwrap();
    db.execute_batch("CREATE TRIGGER fail_save BEFORE INSERT ON host_configuration BEGIN SELECT RAISE(ABORT,'injected'); END;").unwrap();
    let mut changed = orchestrator.config();
    changed.limits.inference_timeout_ms = 42_000;
    assert_eq!(
        orchestrator
            .update_configuration(changed.clone())
            .await
            .unwrap_err()
            .code,
        "storage_failed"
    );
    assert_eq!(orchestrator.config().limits.inference_timeout_ms, 60_000);
    assert_eq!(
        orchestrator
            .saved_configuration()
            .await
            .unwrap()
            .limits
            .inference_timeout_ms,
        60_000
    );
    assert_eq!(orchestrator.health().await["ready"], false);
    assert_eq!(
        orchestrator.input("unready".into()).await.unwrap_err().code,
        "orchestrator_not_ready"
    );
    db.execute_batch("DROP TRIGGER fail_save;").unwrap();
    orchestrator.reload_configuration().await.unwrap();
    assert_eq!(orchestrator.health().await["ready"], true);
    orchestrator.update_configuration(changed).await.unwrap();
    assert_eq!(orchestrator.config().limits.inference_timeout_ms, 42_000);
    orchestrator.shutdown().await.unwrap();
}

#[tokio::test]
async fn concurrent_updates_and_reloads_keep_sql_and_active_configuration_consistent() {
    let directory = tempfile::tempdir().unwrap();
    let orchestrator = start(minimal(directory.path())).await;
    let mut jobs = tokio::task::JoinSet::new();
    for index in 0..8 {
        let orchestrator = orchestrator.clone();
        jobs.spawn(async move {
            if index % 2 == 0 {
                orchestrator.reload_configuration().await
            } else {
                let mut next = orchestrator.config();
                next.limits.inference_timeout_ms = 40_000 + index;
                orchestrator.update_configuration(next).await
            }
        });
    }
    while let Some(result) = jobs.join_next().await {
        result.unwrap().unwrap();
    }
    assert_eq!(
        orchestrator.config().limits.inference_timeout_ms,
        orchestrator
            .saved_configuration()
            .await
            .unwrap()
            .limits
            .inference_timeout_ms
    );
    assert_eq!(orchestrator.health().await["ready"], true);
    orchestrator.shutdown().await.unwrap();
}

// A controllable cleanup boundary exercises cancellation and retries without real processes.
struct GatedExecutor {
    entered: Notify,
    release: Notify,
    calls: std::sync::atomic::AtomicUsize,
    fail: std::sync::atomic::AtomicBool,
}

#[async_trait::async_trait]
impl furica_executor::conversation::Executor for GatedExecutor {
    fn agent_id(&self) -> &str {
        "test-agent"
    }

    async fn execute_run(
        &self,
        _: furica_executor::conversation::AgentInvocation,
        _: mpsc::UnboundedReceiver<furica_executor::conversation::ExecutionInput>,
        _: mpsc::Sender<furica_executor::conversation::ExecutionEvent>,
        cancelled: CancellationToken,
    ) -> furica_executor::Result<()> {
        cancelled.cancelled().await;
        Ok(())
    }

    async fn shutdown(&self) -> furica_executor::Result<()> {
        if self.calls.fetch_add(1, Ordering::AcqRel) == 0 {
            self.entered.notify_one();
            self.release.notified().await;
        }
        if self.fail.load(Ordering::Acquire) {
            Err(furica_executor::Error::Timeout("injected cleanup"))
        } else {
            Ok(())
        }
    }
}

async fn gated_orchestrator(
    directory: &Path,
    fail: bool,
) -> (Arc<Orchestrator>, Arc<GatedExecutor>) {
    let mut initial = minimal(directory);
    initial.acp = config(directory).acp;
    let path = directory.join("configuration.sqlite3");
    ConfigStore::open(&path, Some(&initial)).unwrap();
    let executor = Arc::new(GatedExecutor {
        entered: Notify::new(),
        release: Notify::new(),
        calls: std::sync::atomic::AtomicUsize::new(0),
        fail: std::sync::atomic::AtomicBool::new(fail),
    });
    let resources = furica_orchestrator::Components::new(
        initial,
        None,
        None,
        None,
        None,
        vec![furica_executor::conversation::AgentBinding {
            id: "test-agent".into(),
            description: "gated executor".into(),
            executor: executor.clone(),
            workspaces: vec![furica_executor::conversation::WorkspaceOption {
                id: "default".into(),
                description: "workspace".into(),
                path: directory.into(),
            }],
        }],
    );
    (Orchestrator::new(resources, path).await.unwrap(), executor)
}

#[tokio::test]
async fn disconnected_update_caller_does_not_abandon_switch_and_admission_is_closed() {
    let directory = tempfile::tempdir().unwrap();
    let (orchestrator, executor) = gated_orchestrator(directory.path(), false).await;
    let mut next = orchestrator.config();
    next.acp = None;
    next.limits.inference_timeout_ms = 41_000;
    let caller = tokio::spawn({
        let orchestrator = orchestrator.clone();
        async move { orchestrator.update_configuration(next).await }
    });
    tokio::time::timeout(Duration::from_secs(2), executor.entered.notified())
        .await
        .unwrap();
    caller.abort();
    assert!(caller.await.unwrap_err().is_cancelled());
    let health = tokio::time::timeout(Duration::from_millis(100), orchestrator.health())
        .await
        .unwrap();
    assert_eq!(health["updating"], true);
    assert_eq!(health["ready"], false);
    assert_eq!(
        tokio::time::timeout(
            Duration::from_millis(100),
            orchestrator.input("during reload".into())
        )
        .await
        .unwrap()
        .unwrap_err()
        .code,
        "orchestrator_not_ready"
    );
    executor.release.notify_one();
    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            if orchestrator.health().await["ready"] == true {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert_eq!(orchestrator.config().limits.inference_timeout_ms, 41_000);
    assert_eq!(
        orchestrator
            .saved_configuration()
            .await
            .unwrap()
            .limits
            .inference_timeout_ms,
        41_000
    );
    orchestrator.shutdown().await.unwrap();
}

#[tokio::test]
async fn unconfirmed_cleanup_prevents_publication_and_allows_explicit_retry() {
    let directory = tempfile::tempdir().unwrap();
    let (orchestrator, executor) = gated_orchestrator(directory.path(), true).await;
    let mut next = orchestrator.config();
    next.acp = None;
    next.limits.inference_timeout_ms = 43_000;
    executor.release.notify_one();
    assert!(
        orchestrator
            .update_configuration(next.clone())
            .await
            .is_err()
    );
    assert_eq!(orchestrator.health().await["ready"], false);
    assert_eq!(orchestrator.config().limits.inference_timeout_ms, 60_000);
    assert_eq!(
        orchestrator
            .saved_configuration()
            .await
            .unwrap()
            .limits
            .inference_timeout_ms,
        60_000
    );
    executor.fail.store(false, Ordering::Release);
    orchestrator.update_configuration(next).await.unwrap();
    assert_eq!(orchestrator.health().await["ready"], true);
    assert_eq!(orchestrator.health().await["acp_available"], false);
    assert_eq!(orchestrator.config().limits.inference_timeout_ms, 43_000);
    orchestrator.shutdown().await.unwrap();
}

#[tokio::test]
async fn model_selection_keeps_old_task_and_its_source_while_new_tasks_use_new_model() {
    use furica_executor::conversation::MessageSource;
    let directory = tempfile::tempdir().unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base_url = format!("http://{}", listener.local_addr().unwrap());
    let (tx, mut requests) = mpsc::unbounded_channel::<(Value, tokio::sync::oneshot::Sender<()>)>();
    let stopped = CancellationToken::new();
    let stop = stopped.clone();
    let server = tokio::spawn(async move {
        let mut connections = tokio::task::JoinSet::new();
        loop {
            let (mut socket, _) = tokio::select! {
                _ = stop.cancelled() => break,
                accepted = listener.accept() => accepted.unwrap(),
            };
            let tx = tx.clone();
            connections.spawn(async move {
                let request = read_request(&mut socket).await;
                if let Some(answer) = internal_answer(&request) {
                    write_answer(&mut socket, &answer).await;
                    return;
                }
                let (release, wait) = tokio::sync::oneshot::channel();
                tx.send((request, release)).unwrap();
                let mut eof = [0];
                tokio::select! {
                    result = wait => if result.is_ok() { write_answer(&mut socket, "reply").await; },
                    _ = socket.read(&mut eof) => (),
                }
            });
        }
        connections.abort_all();
        while connections.join_next().await.is_some() {}
    });
    let mut initial = config(directory.path());
    initial.acp = None;
    initial.models.providers[0].base_url = base_url;
    let mut fast = initial.models.providers[0].models[0].clone();
    fast.id = "fast".into();
    initial.models.providers[0].models.push(fast);
    std::fs::write(
        directory.path().join("system-prompt.toml"),
        "system = 'test'",
    )
    .unwrap();
    let orchestrator = start(initial).await;
    orchestrator.input("first".into()).await.unwrap();
    let (old, finish_old) = tokio::time::timeout(Duration::from_secs(3), requests.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(old["model"], "test");
    // Saving an unchanged form must not turn a harmless save into a full reload.
    orchestrator
        .update_configuration(orchestrator.config())
        .await
        .unwrap();
    assert!(!finish_old.is_closed());
    let mut next = orchestrator.config();
    let original = next.models.default.clone().unwrap();
    next.models.default.as_mut().unwrap().model = "fast".into();
    next.models.overrides.insert("route".into(), original);
    orchestrator.update_configuration(next).await.unwrap();
    assert!(
        !finish_old.is_closed(),
        "the running model request was cancelled"
    );
    assert_eq!(
        orchestrator
            .saved_configuration()
            .await
            .unwrap()
            .models
            .default
            .unwrap()
            .model,
        "fast"
    );
    assert_eq!(orchestrator.health().await["ready"], true);
    finish_old.send(()).unwrap();
    completed(&orchestrator, 1).await;
    orchestrator.input("second".into()).await.unwrap();
    let (new, finish_new) = tokio::time::timeout(Duration::from_secs(3), requests.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(new["model"], "fast");
    finish_new.send(()).unwrap();
    let store = furica_orchestrator::infrastructure::sqlite::JournalStore::new(
        directory.path().join("configuration.sqlite3"),
        64 * 1024 * 1024,
    );
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            let sources: Vec<_> = store
                .context()
                .unwrap()
                .messages
                .into_iter()
                .filter_map(|m| match m.source {
                    MessageSource::Model { source } => {
                        Some(serde_json::from_str::<Value>(&source).unwrap()[2].clone())
                    }
                    _ => None,
                })
                .collect();
            if sources.len() == 2 {
                assert_eq!(sources, vec![json!("test"), json!("fast")]);
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    orchestrator.shutdown().await.unwrap();
    stopped.cancel();
    server.await.unwrap();
}

#[tokio::test]
async fn failed_model_selection_preserves_saved_selection_and_ready_runtime() {
    let directory = tempfile::tempdir().unwrap();
    std::fs::write(
        directory.path().join("system-prompt.toml"),
        "system = 'test'",
    )
    .unwrap();
    let mut initial = config(directory.path());
    initial.acp = None;
    let mut second = initial.models.providers[0].models[0].clone();
    second.id = "second".into();
    initial.models.providers[0].models.push(second);
    let orchestrator = start(initial).await;
    let mut next = orchestrator.config();
    next.models.default.as_mut().unwrap().model = "second".into();
    let db = rusqlite::Connection::open(directory.path().join("configuration.sqlite3")).unwrap();
    db.execute_batch("CREATE TRIGGER fail_selection BEFORE INSERT ON host_configuration BEGIN SELECT RAISE(ABORT,'injected'); END;").unwrap();
    assert_eq!(
        orchestrator
            .update_configuration(next)
            .await
            .unwrap_err()
            .code,
        "storage_failed"
    );
    assert_eq!(orchestrator.config().models.default.unwrap().model, "test");
    assert_eq!(
        orchestrator
            .saved_configuration()
            .await
            .unwrap()
            .models
            .default
            .unwrap()
            .model,
        "test"
    );
    assert_eq!(orchestrator.health().await["ready"], true);
    orchestrator.shutdown().await.unwrap();
}
