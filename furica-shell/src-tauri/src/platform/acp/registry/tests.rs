use super::*;

#[test]
fn platform_fallback_and_versioned_configuration() {
    let agent: Entry = serde_json::from_value(json!({
        "id":"demo","name":"Demo","version":"1.2.3","description":"test",
        "distribution":{"binary":{"windows-x86_64":{"cmd":"./demo.exe"}},
            "npx":{"package":"demo@1.2.3","args":["--acp"]}}
    }))
    .unwrap();
    assert_eq!(agent.listing()["source"], "npx");
    let mut other = agent;
    other.distribution.npx = None;
    assert!(other.listing()["source"].is_null());
    let tmp = tempfile::tempdir().unwrap();
    other.id = "../bad".into();
    assert!(install::prepare(&client().unwrap(), tmp.path(), &other).is_err());
}

#[test]
#[ignore = "downloads the current official Codex package into a temporary directory"]
fn live_registry_codex() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let list = list()?;
    let codex = list
        .as_array()
        .unwrap()
        .iter()
        .find(|v| v["id"] == "codex-acp")
        .unwrap();
    println!(
        "Registry entries: {}. {codex}",
        list.as_array().unwrap().len()
    );
    let version = codex["version"].as_str().unwrap();
    let config = connect(directory.path(), "codex-acp", version)?;
    let output = std::process::Command::new(config["command"].as_str().unwrap())
        .args(
            config["args"]
                .as_array()
                .unwrap()
                .iter()
                .map(|a| a.as_str().unwrap()),
        )
        .arg("--version")
        .output()?;
    assert!(output.status.success(), "{output:?}");
    assert!(String::from_utf8_lossy(&output.stdout).contains(version));
    if std::env::var_os("FURICA_TEST_CODEX_PROMPT").is_some() {
        tokio::runtime::Runtime::new()?.block_on(prompt(directory.path(), config))?;
    }
    Ok(())
}

async fn prompt(root: &Path, mut agent: Value) -> Result<()> {
    use furica_executor::conversation::{AgentInvocation, ExecutionEvent, ExecutionInput};
    use furica_orchestrator::infrastructure::components;
    use tokio::sync::mpsc;
    use uuid::Uuid;
    let workspace = root.join("Test Workspace");
    std::fs::create_dir(&workspace)?;
    agent["args"]
        .as_array_mut()
        .unwrap()
        .insert(0, json!("INITIAL_AGENT_MODE=read-only"));
    let cfg = serde_json::from_value(json!({"workspace":workspace, "acp":agent}))?;
    let components = components::assemble(&cfg, String::new()).await?;
    let binding = &components.agents()[0];
    let (input, rx) = mpsc::unbounded_channel();
    let (tx, mut events) = mpsc::channel(64);
    let id = Uuid::new_v4();
    let session = AgentInvocation {
        id,
        workspace,
        agent_id: binding.id.clone(),
    };
    let executor = binding.executor.clone();
    let task = tokio::spawn(async move {
        executor
            .execute_run(session, rx, tx, Default::default())
            .await
    });
    let mut reply = None;
    while let Some(event) = tokio::time::timeout(Duration::from_secs(60), events.recv()).await? {
        match event {
            ExecutionEvent::Opened { session_id, .. } => {
                println!("Opened {session_id}");
                input.send(ExecutionInput::Prompt {
                    run_id: id,
                    prompt: "Connectivity test. Use no tools. Reply with exactly ACP_OK.".into(),
                })?;
            }
            ExecutionEvent::RunFinished { outcome, .. } => {
                println!("Response: {outcome:?}");
                reply = Some(outcome.summary);
                break;
            }
            _ => (),
        }
    }
    task.await??;
    binding.executor.shutdown().await?;
    assert_eq!(reply.as_deref().map(str::trim), Some("ACP_OK"));
    Ok(())
}
