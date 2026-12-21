mod support;

use furica_orchestrator::bootstrap::start_embedded;
use serde_json::{Value, json};
use std::time::Duration;
use support::{config, internal_answer, write_answer};
use tokio::io::AsyncReadExt;

#[tokio::test]
async fn embedded_bootstrap_loads_adapter_and_restores_history_after_shutdown() {
    let dir = tempfile::tempdir().unwrap();
    let provider = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}/chat", provider.local_addr().unwrap());
    let provider_task = tokio::spawn(async move {
        for expected in ["Initial system", "Edited system"] {
            let (mut socket, request) = loop {
                let (mut socket, _) = provider.accept().await.unwrap();
                let mut bytes = Vec::new();
                let mut buffer = [0; 4096];
                let request = loop {
                    let read = socket.read(&mut buffer).await.unwrap();
                    assert!(read > 0);
                    bytes.extend_from_slice(&buffer[..read]);
                    if let Some(end) = bytes.windows(4).position(|w| w == b"\r\n\r\n") {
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
                            break serde_json::from_slice::<Value>(
                                &bytes[end + 4..end + 4 + length],
                            )
                            .unwrap();
                        }
                    }
                };
                if let Some(answer) = internal_answer(&request) {
                    write_answer(&mut socket, &answer).await;
                    continue;
                }
                break (socket, request);
            };
            assert!(
                request["tools"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .all(|t| t["function"]["name"] != "speak")
            );
            assert_eq!(request["messages"][0]["role"], "system");
            let instructions = request["messages"][0]["content"].as_str().unwrap();
            assert!(instructions.starts_with(expected));
            assert!(instructions.contains("简体中文"));
            let input = request["messages"].as_array().unwrap().last().unwrap()["content"]
                .as_str()
                .unwrap();
            let (local, _) = support::timed_input(input);
            let system = jiff::tz::TimeZone::try_system().unwrap_or(jiff::tz::TimeZone::UTC);
            assert_eq!(local.offset(), system.to_offset(local.timestamp()));
            if let Some(name) = system.iana_name() {
                assert!(instructions.contains(name));
                assert_eq!(local.time_zone().iana_name(), Some(name));
            }
            assert!(!instructions.contains("{{"));
            write_answer(&mut socket, "hello from adapter").await;
        }
    });
    let mut config = serde_json::to_value(config(dir.path())).unwrap();
    config["models"]["providers"][0]["base_url"] =
        json!(endpoint.trim_end_matches("/chat/completions"));
    config["acp"] = Value::Null;
    let initial = dir.path().join("initial.json");
    std::fs::write(&initial, serde_json::to_vec(&config).unwrap()).unwrap();
    let data = dir.path().join("data");
    std::fs::create_dir(&data).unwrap();
    let prompt_file = data.join("system-prompt.toml");
    std::fs::write(
        &prompt_file,
        "system = 'Initial system {{language}} {{timezone}} {{workspace}}'",
    )
    .unwrap();
    let orchestrator = start_embedded(data.clone(), Some(initial)).await.unwrap();
    orchestrator.input("hello".into()).await.unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let messages = orchestrator
                .page(None, "messages".into(), 0, 50)
                .await
                .unwrap();
            if messages.to_string().contains("hello from adapter") {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    orchestrator.shutdown().await.unwrap();
    drop(orchestrator);
    std::fs::write(
        &prompt_file,
        "system = 'Edited system {{language}} {{timezone}} {{workspace}}'",
    )
    .unwrap();
    let restarted = start_embedded(data.clone(), None).await.unwrap();
    let messages = restarted
        .page(None, "messages".into(), 0, 50)
        .await
        .unwrap();
    assert!(messages.to_string().contains("hello from adapter"));
    restarted.input("hello again".into()).await.unwrap();
    tokio::time::timeout(Duration::from_secs(5), provider_task)
        .await
        .unwrap()
        .unwrap();
    restarted.shutdown().await.unwrap();
    let context = furica_orchestrator::infrastructure::sqlite::JournalStore::new(
        data.join("configuration.sqlite3"),
        64 * 1024 * 1024,
    )
    .context()
    .unwrap();
    context.validate().unwrap();
    assert!(context.messages.len() >= 2);
}

#[tokio::test]
async fn embedded_bootstrap_skips_the_prompt_without_a_model() {
    let dir = tempfile::tempdir().unwrap();
    let initial = dir.path().join("initial.json");
    std::fs::write(
        &initial,
        serde_json::to_vec(&json!({
            "workspace": dir.path().join("workspace")
        }))
        .unwrap(),
    )
    .unwrap();
    let data = dir.path().join("data");
    // An unused model must not make its prompt file a startup dependency.
    std::fs::create_dir(&data).unwrap();
    std::fs::write(
        data.join("system-prompt.toml"),
        "invalid prompt configuration",
    )
    .unwrap();
    let orchestrator = start_embedded(data, Some(initial)).await.unwrap();
    let health = orchestrator.health().await;
    assert_eq!(health["ready"], true);
    for capability in ["text_available", "acp_available", "voice_available"] {
        assert_eq!(health[capability], false);
    }
    let error = orchestrator.input("hello".into()).await.unwrap_err();
    assert_eq!(error.code, "model_unavailable");
    assert_eq!(
        orchestrator
            .page(None, "messages".into(), 0, 50)
            .await
            .unwrap()["total"],
        0
    );
    orchestrator.shutdown().await.unwrap();
}
