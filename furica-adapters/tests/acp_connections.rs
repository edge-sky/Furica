#![cfg(feature = "acp")]
//! Process-level acceptance tests for executor-owned reusable ACP connections.
use furica_adapters::acp::{AcpConfig, AcpExecutor};
use furica_executor::sessions::{
    AcpSession, AcpSessionState, Answer, ExecutionEvent, ExecutionInput, Executor, RunState,
};
use serde_json::{Value, json};
use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use tokio::{sync::mpsc, task::JoinHandle};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

struct Running {
    inputs: mpsc::UnboundedSender<ExecutionInput>,
    events: mpsc::Receiver<ExecutionEvent>,
    task: JoinHandle<furica_executor::Result<()>>,
    remote: String,
    agent: String,
}
fn executor(dir: &Path, mode: &str) -> Arc<AcpExecutor> {
    let mut config = AcpConfig::new("python3");
    config.args = vec![
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/shared_agent.py")
            .to_string_lossy()
            .into(),
        dir.join("wire.jsonl").to_string_lossy().into(),
        mode.into(),
    ];
    config.handshake_timeout = Duration::from_secs(3);
    config.cancel_timeout = Duration::from_millis(300);
    config.idle_timeout = Duration::from_millis(80);
    Arc::new(AcpExecutor::new(config).unwrap())
}
fn wire(dir: &Path) -> Vec<Value> {
    std::fs::read_to_string(dir.join("wire.jsonl"))
        .unwrap_or_default()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect()
}
fn count(dir: &Path, method: &str) -> usize {
    wire(dir).iter().filter(|v| v["method"] == method).count()
}
fn process_alive(pid: &Value) -> bool {
    std::process::Command::new("kill")
        .args(["-0", &pid.to_string()])
        .output()
        .unwrap()
        .status
        .success()
}
async fn event(run: &mut Running) -> ExecutionEvent {
    tokio::time::timeout(Duration::from_secs(5), run.events.recv())
        .await
        .unwrap()
        .expect("execution event")
}
fn session(path: PathBuf) -> AcpSession {
    AcpSession {
        id: Uuid::new_v4(),
        session_id: Uuid::new_v4(),
        remote_session_id: None,
        state: AcpSessionState::Opening,
        workspace: path,
        agent_id: "test".into(),
        updated_at_ms: 0,
        created_at_ms: 0,
        last_activity_ms: 0,
        error: None,
    }
}
async fn open(executor: Arc<AcpExecutor>, path: PathBuf) -> Running {
    let session = session(path);
    let (inputs, receiver) = mpsc::unbounded_channel();
    let (events, output) = mpsc::channel(64);
    let task = tokio::spawn(async move {
        executor
            .run_session(session, receiver, events, CancellationToken::new())
            .await
    });
    let mut run = Running {
        inputs,
        events: output,
        task,
        remote: String::new(),
        agent: String::new(),
    };
    let first = tokio::time::timeout(Duration::from_secs(5), run.events.recv())
        .await
        .unwrap();
    let Some(first) = first else {
        panic!("exited before opening: {:?}", run.task.await);
    };
    match first {
        ExecutionEvent::Opened {
            remote_session_id,
            agent_id,
        } => {
            run.remote = remote_session_id;
            run.agent = agent_id;
        }
        e => panic!("{e:?}"),
    }
    run
}
fn prompt(run: &Running, text: &str) -> Uuid {
    let id = Uuid::new_v4();
    run.inputs
        .send(ExecutionInput::Prompt {
            run_id: id,
            prompt: text.into(),
        })
        .unwrap();
    id
}
async fn finish(run: &mut Running, id: Uuid) -> String {
    loop {
        if let ExecutionEvent::RunFinished { run_id, outcome } = event(run).await {
            assert_eq!(run_id, id);
            assert_eq!(outcome.state, RunState::Completed);
            return outcome.summary;
        }
    }
}
async fn joined(run: Running) -> furica_executor::Result<()> {
    tokio::time::timeout(Duration::from_secs(5), run.task)
        .await
        .unwrap()
        .unwrap()
}
async fn close(run: Running) {
    run.inputs.send(ExecutionInput::Close).unwrap();
    joined(run).await.unwrap();
}
#[tokio::test(flavor = "multi_thread")]
async fn simultaneous_sessions_share_initialization_and_route_workspaces_and_rounds() {
    let dir = tempfile::tempdir().unwrap();
    let executor = executor(dir.path(), "shared");
    let (mut a, mut b) = tokio::join!(
        open(executor.clone(), dir.path().join("a")),
        open(executor.clone(), dir.path().join("b"))
    );
    assert_ne!(a.remote, b.remote);
    assert_eq!(count(dir.path(), "process/start"), 1);
    assert_eq!(count(dir.path(), "initialize"), 1);
    let a_id = prompt(&a, "one");
    let b_id = prompt(&b, "two");
    assert_eq!(
        finish(&mut a, a_id).await,
        format!("{}:one", dir.path().join("a").display())
    );
    assert_eq!(
        finish(&mut b, b_id).await,
        format!("{}:two", dir.path().join("b").display())
    );
    // Open sessions survive far longer than the connection idle deadline.
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(!a.task.is_finished());
    assert!(!b.task.is_finished());
    close(a).await;
    let id = prompt(&b, "three");
    finish(&mut b, id).await;
    assert_eq!(count(dir.path(), "process/start"), 1);
    close(b).await;
    executor.shutdown().await.unwrap();
    assert_eq!(count(dir.path(), "session/close"), 2);
}
#[tokio::test(flavor = "multi_thread")]
async fn missing_close_capability_uses_and_reaps_exclusive_processes() {
    let dir = tempfile::tempdir().unwrap();
    let executor = executor(dir.path(), "exclusive");
    let (a, mut b) = tokio::join!(
        open(executor.clone(), dir.path().into()),
        open(executor.clone(), dir.path().into())
    );
    assert_eq!(count(dir.path(), "process/start"), 2);
    close(a).await;
    let id = prompt(&b, "still-alive");
    finish(&mut b, id).await;
    close(b).await;
    executor.shutdown().await.unwrap();
    assert_eq!(count(dir.path(), "session/close"), 0);
    assert!(
        wire(dir.path())
            .iter()
            .filter(|v| v["method"] == "process/start")
            .all(|v| !process_alive(&v["pid"]))
    );
}
#[tokio::test(flavor = "multi_thread")]
async fn pending_question_prevents_idle_reaping_and_answer_uses_original_request() {
    let dir = tempfile::tempdir().unwrap();
    let executor = executor(dir.path(), "shared");
    let mut a = open(executor.clone(), dir.path().into()).await;
    let id = prompt(&a, "question");
    let question = loop {
        if let ExecutionEvent::QuestionAsked { question } = event(&mut a).await {
            break question;
        }
    };
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(!a.task.is_finished());
    a.inputs
        .send(ExecutionInput::Answer {
            question_id: question.id,
            answer: Answer::Submit {
                content: json!("allow"),
            },
        })
        .unwrap();
    finish(&mut a, id).await;
    close(a).await;
    executor.shutdown().await.unwrap();
    let requests = wire(dir.path());
    let request = requests
        .iter()
        .find(|v| v.get("result").is_some_and(|r| r.get("outcome").is_some()))
        .unwrap();
    assert_eq!(request["id"], 1001);
}
#[tokio::test(flavor = "multi_thread")]
async fn close_failure_drains_only_its_connection_and_does_not_claim_cleanup_early() {
    let dir = tempfile::tempdir().unwrap();
    let executor = executor(dir.path(), "fail-close");
    let mut a = open(executor.clone(), dir.path().into()).await;
    let mut b = open(executor.clone(), dir.path().into()).await;
    a.inputs.send(ExecutionInput::Close).unwrap();
    assert!(matches!(
        event(&mut a).await,
        ExecutionEvent::CloseFailed { .. }
    ));
    assert!(!a.task.is_finished());
    let id = prompt(&b, "survives");
    finish(&mut b, id).await;
    let c = open(executor.clone(), dir.path().into()).await;
    assert_eq!(count(dir.path(), "process/start"), 2);
    close(b).await;
    joined(a).await.unwrap();
    close(c).await; // This process's first close fails too; process exit confirms cleanup.
    executor.shutdown().await.unwrap();
}
#[tokio::test(flavor = "multi_thread")]
async fn disconnect_reaches_idle_and_active_sessions_without_replaying_prompt() {
    let dir = tempfile::tempdir().unwrap();
    let executor = executor(dir.path(), "shared");
    let a = open(executor.clone(), dir.path().into()).await;
    let mut b = open(executor.clone(), dir.path().into()).await;
    prompt(&b, "crash");
    assert!(joined(a).await.is_err());
    let mut output = false;
    while let Some(event) = b.events.recv().await {
        if matches!(event, ExecutionEvent::Message { .. }) {
            output = true;
        }
    }
    assert!(output);
    assert!(joined(b).await.is_err());
    assert_eq!(count(dir.path(), "session/prompt"), 1);
    assert_eq!(count(dir.path(), "process/start"), 1);
    // Recovery is an explicit new session; failed commands are never replayed.
    let c = open(executor.clone(), dir.path().into()).await;
    close(c).await;
    executor.shutdown().await.unwrap();
}
#[tokio::test(flavor = "multi_thread")]
async fn idle_reaping_and_new_admission_never_assign_an_exiting_connection() {
    let dir = tempfile::tempdir().unwrap();
    let executor = executor(dir.path(), "shared");
    close(open(executor.clone(), dir.path().into()).await).await;
    tokio::time::sleep(Duration::from_millis(250)).await;
    assert!(!process_alive(&wire(dir.path())[0]["pid"]));
    for delay in [0, 75, 85, 80, 0] {
        tokio::time::sleep(Duration::from_millis(delay)).await;
        let starts = count(dir.path(), "process/start");
        let (mut a, mut b) = tokio::join!(
            open(executor.clone(), dir.path().into()),
            open(executor.clone(), dir.path().into())
        );
        let id = prompt(&a, "a");
        finish(&mut a, id).await;
        let id = prompt(&b, "b");
        finish(&mut b, id).await;
        assert!(count(dir.path(), "process/start") <= starts + 1);
        close(a).await;
        close(b).await;
    }
    executor.shutdown().await.unwrap();
}
#[tokio::test(flavor = "multi_thread")]
async fn dropping_one_session_cleans_it_without_stopping_its_peer() {
    let dir = tempfile::tempdir().unwrap();
    let executor = executor(dir.path(), "shared");
    let a = open(executor.clone(), dir.path().into()).await;
    let mut b = open(executor.clone(), dir.path().into()).await;
    a.task.abort();
    let _ = a.task.await;
    let id = prompt(&b, "alive");
    finish(&mut b, id).await;
    tokio::time::timeout(Duration::from_secs(3), async {
        while count(dir.path(), "session/close") < 1 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    close(b).await;
    executor.shutdown().await.unwrap();
    assert_eq!(count(dir.path(), "process/start"), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn waiting_prompt_can_be_cancelled_without_sending_it_or_cancelling_a_peer() {
    let dir = tempfile::tempdir().unwrap();
    let executor = executor(dir.path(), "shared");
    let mut a = open(executor.clone(), dir.path().into()).await;
    let mut b = open(executor.clone(), dir.path().into()).await;
    prompt(&a, "hold");
    loop {
        if matches!(event(&mut a).await, ExecutionEvent::Update { .. }) {
            break;
        }
    }
    let id = prompt(&b, "never sent");
    b.inputs
        .send(ExecutionInput::CancelRun { run_id: id })
        .unwrap();
    loop {
        if let ExecutionEvent::RunFinished { run_id, outcome } = event(&mut b).await {
            assert_eq!(run_id, id);
            assert_eq!(outcome.state, RunState::Cancelled);
            break;
        }
    }
    assert_eq!(count(dir.path(), "session/prompt"), 1);
    assert_eq!(count(dir.path(), "session/cancel"), 0);
    close(a).await;
    let id = prompt(&b, "now sent");
    finish(&mut b, id).await;
    close(b).await;
    executor.shutdown().await.unwrap();
}

#[allow(dead_code)]
#[path = "../../furica-executor/tests/support/execution.rs"]
mod execution_fixture;
#[tokio::test(flavor = "multi_thread")]
async fn manager_shutdown_releases_only_owned_sessions_then_executor_shutdown_reaps_process() {
    use execution_fixture::{ExecutionDriver, wait_run};
    use furica_executor::sessions::{SessionData, SessionLimits, SessionManager};
    let dir = tempfile::tempdir().unwrap();
    let executor = executor(dir.path(), "shared");
    let a = SessionManager::new(
        SessionData::default(),
        executor.clone(),
        dir.path().join("a"),
        SessionLimits::default(),
    )
    .unwrap();
    let b = SessionManager::new(
        SessionData::default(),
        executor.clone(),
        dir.path().join("b"),
        SessionLimits::default(),
    )
    .unwrap();
    let owner_a = a.create_session().unwrap().id;
    let owner_b = b.create_session().unwrap().id;
    let mut model_a = ExecutionDriver::connect(a.clone(), owner_a).await.unwrap();
    let mut model_b = ExecutionDriver::connect(b.clone(), owner_b).await.unwrap();
    let first = model_a.start(owner_a, "first", "a".into()).await.unwrap();
    wait_run(&a, first.id).await;
    let second = model_b.start(owner_b, "second", "b".into()).await.unwrap();
    wait_run(&b, second.id).await;
    a.shutdown(Duration::from_secs(3)).await.unwrap();
    assert_eq!(
        a.acp_session(first.acp_session_id).unwrap().state,
        AcpSessionState::Closed
    );
    assert_eq!(
        b.acp_session(second.acp_session_id).unwrap().state,
        AcpSessionState::Ready
    );
    let third = model_b
        .continue_task(owner_b, "third", second.acp_session_id, "still live".into())
        .await
        .unwrap();
    assert_eq!(wait_run(&b, third.id).await.state, RunState::Completed);
    assert_eq!(count(dir.path(), "process/start"), 1);
    b.shutdown(Duration::from_secs(3)).await.unwrap();
    executor.shutdown().await.unwrap();
    assert!(!process_alive(&wire(dir.path())[0]["pid"]));
}

fn profile(root: &Path, id: &str, mode: &str) -> AcpConfig {
    let mut config = AcpConfig::new("/usr/bin/python3");
    config.agent_id = id.into();
    config.args = vec![
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/shared_agent.py")
            .display()
            .to_string(),
        root.join(format!("{id}.jsonl")).display().to_string(),
        mode.into(),
    ];
    config.handshake_timeout = Duration::from_secs(3);
    config
}

#[tokio::test(flavor = "multi_thread")]
async fn unavailable_default_uses_configured_backup_and_both_working_directories_match() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = dir.path().join("workspace with spaces");
    std::fs::create_dir(&workspace).unwrap();
    let mut missing = profile(dir.path(), "default", "shared");
    missing.command = dir.path().join("missing");
    let backup = profile(dir.path(), "backup", "shared");
    let executor =
        Arc::new(AcpExecutor::in_workspace(missing, vec![backup], workspace.clone()).unwrap());
    let mut run = open(executor.clone(), workspace.clone()).await;
    assert_eq!(run.agent, "backup");
    let id = prompt(&run, "once");
    assert_eq!(
        finish(&mut run, id).await,
        format!("{}:once", workspace.display())
    );
    close(run).await;
    let transcript = std::fs::read_to_string(dir.path().join("backup.jsonl")).unwrap();
    let start: Value = serde_json::from_str(transcript.lines().next().unwrap()).unwrap();
    assert_eq!(
        Path::new(start["cwd"].as_str().unwrap())
            .canonicalize()
            .unwrap(),
        workspace.canonicalize().unwrap()
    );
    assert_eq!(transcript.matches("session/prompt").count(), 1);
    let (_tx, rx) = mpsc::unbounded_channel();
    let (events, _) = mpsc::channel(1);
    assert!(
        executor
            .run_session(
                session(dir.path().into()),
                rx,
                events,
                CancellationToken::new()
            )
            .await
            .is_err()
    );
    executor.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn reachable_agent_errors_do_not_try_the_backup() {
    for mode in ["reject-init", "reject-new"] {
        let dir = tempfile::tempdir().unwrap();
        let executor = AcpExecutor::in_workspace(
            profile(dir.path(), "primary", mode),
            vec![profile(dir.path(), "backup", "shared")],
            dir.path().into(),
        )
        .unwrap();
        let (_input, rx) = mpsc::unbounded_channel();
        let (events, _rx) = mpsc::channel(8);
        let error = executor
            .run_session(
                session(dir.path().into()),
                rx,
                events,
                CancellationToken::new(),
            )
            .await
            .unwrap_err();
        assert!(
            matches!(error, furica_executor::Error::Protocol(_)),
            "{error:?}"
        );
        assert!(!dir.path().join("backup.jsonl").exists());
        let _ = executor.shutdown().await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn lost_transport_switches_next_session_without_replaying() {
    let dir = tempfile::tempdir().unwrap();
    let executor = Arc::new(
        AcpExecutor::in_workspace(
            profile(dir.path(), "primary", "shared"),
            vec![profile(dir.path(), "backup", "shared")],
            dir.path().into(),
        )
        .unwrap(),
    );
    let run = open(executor.clone(), dir.path().into()).await;
    assert_eq!(run.agent, "primary");
    prompt(&run, "crash");
    let mut run = run;
    while run.events.recv().await.is_some() {}
    let outcome = joined(run).await;
    assert!(
        outcome.is_err(),
        "{outcome:?} {}",
        std::fs::read_to_string(dir.path().join("primary.jsonl")).unwrap()
    );
    assert!(!dir.path().join("backup.jsonl").exists());
    let run = open(executor.clone(), dir.path().into()).await;
    assert_eq!(run.agent, "backup");
    close(run).await;
    assert!(
        !std::fs::read_to_string(dir.path().join("backup.jsonl"))
            .unwrap()
            .contains("session/prompt")
    );
    let _ = executor.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn internal_prompt_failure_keeps_the_default_for_the_next_session() {
    let dir = tempfile::tempdir().unwrap();
    let executor = Arc::new(
        AcpExecutor::in_workspace(
            profile(dir.path(), "primary", "reject-prompt"),
            vec![profile(dir.path(), "backup", "shared")],
            dir.path().into(),
        )
        .unwrap(),
    );
    let mut run = open(executor.clone(), dir.path().into()).await;
    prompt(&run, "work");
    while run.events.recv().await.is_some() {}
    let error = joined(run).await.unwrap_err();
    assert!(
        matches!(error, furica_executor::Error::Protocol(_)),
        "{error}"
    );
    let run = open(executor.clone(), dir.path().into()).await;
    assert_eq!(run.agent, "primary");
    close(run).await;
    assert!(!dir.path().join("backup.jsonl").exists());
    executor.shutdown().await.unwrap();
}
