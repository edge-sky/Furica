#![cfg(unix)]
mod support;
use serde_json::{Value, json};
use std::{path::Path, process::Stdio, time::Duration};
use support::{config, internal_answer, write_answer};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    process::{Child, Command},
};

async fn launch(directory: &Path, initialize: Option<&Path>) -> (Child, String) {
    let mut command = Command::new(env!("CARGO_BIN_EXE_furica-orchestrator"));
    command
        .arg(directory)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    if let Some(path) = initialize {
        command.arg("--initialize").arg(path);
    }
    let mut child = command.spawn().unwrap();
    let mut lines = BufReader::new(child.stderr.take().unwrap()).lines();
    let line = tokio::time::timeout(Duration::from_secs(5), lines.next_line())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let address = line
        .strip_prefix("furica-orchestrator listening on ")
        .unwrap_or_else(|| panic!("orchestrator failed to start: {line}"));
    (child, format!("http://{address}"))
}

async fn terminate(child: &mut Child) {
    let status = std::process::Command::new("/bin/kill")
        .arg("-TERM")
        .arg(child.id().unwrap().to_string())
        .status()
        .unwrap();
    assert!(status.success());
    assert!(
        tokio::time::timeout(Duration::from_secs(15), child.wait())
            .await
            .unwrap()
            .unwrap()
            .success()
    );
}

#[tokio::test]
async fn executable_bootstraps_real_adapter_saves_on_sigterm_and_restores_history() {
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
            assert!(instructions.contains("Asia/Shanghai"));
            assert!(!instructions.contains("{{"));
            let body = concat!(
                "data: {\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"hello from adapter\"},\"finish_reason\":null}]}\n\n",
                "data: {\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
                "data: [DONE]\n\n"
            );
            socket.write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len()).as_bytes()).await.unwrap();
        }
    });
    let mut config = serde_json::to_value(config(dir.path())).unwrap();
    config["models"]["providers"][0]["base_url"] =
        json!(endpoint.trim_end_matches("/chat/completions"));
    config["acp"]["command"] = json!("/usr/bin/false");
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
    let (mut child, base) = launch(&data, Some(&initial)).await;
    let duplicate = Command::new(env!("CARGO_BIN_EXE_furica-orchestrator"))
        .arg(&data)
        .kill_on_drop(true)
        .output()
        .await
        .unwrap();
    assert!(!duplicate.status.success());
    assert!(
        String::from_utf8(duplicate.stderr)
            .unwrap()
            .contains("orchestrator_data_in_use")
    );
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let token = "t".repeat(32);
    assert_eq!(
        client
            .post(format!("{base}/input"))
            .bearer_auth(&token)
            .json(&json!({"text":"hello"}))
            .send()
            .await
            .unwrap()
            .status(),
        202
    );
    let id = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let page: Value = client
                .get(format!("{base}/sessions"))
                .bearer_auth(&token)
                .send()
                .await
                .unwrap()
                .json()
                .await
                .unwrap();
            if let Some(id) = page["items"][0]["id"].as_str() {
                break id.to_owned();
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let messages: Value = client
                .get(format!("{base}/sessions/{id}/messages"))
                .bearer_auth(&token)
                .send()
                .await
                .unwrap()
                .json()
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
    terminate(&mut child).await;
    std::fs::write(
        &prompt_file,
        "system = 'Edited system {{language}} {{timezone}} {{workspace}}'",
    )
    .unwrap();
    let (mut restarted, base) = launch(&data, None).await;
    let messages: Value = client
        .get(format!("{base}/sessions/{id}/messages"))
        .bearer_auth(&token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(messages.to_string().contains("hello from adapter"));
    assert_eq!(
        client
            .post(format!("{base}/input"))
            .bearer_auth(&token)
            .json(&json!({"text":"hello again"}))
            .send()
            .await
            .unwrap()
            .status(),
        202
    );
    tokio::time::timeout(Duration::from_secs(5), provider_task)
        .await
        .unwrap()
        .unwrap();
    terminate(&mut restarted).await;
    let context = furica_orchestrator::infrastructure::sqlite::SessionStore::new(
        data.join("configuration.sqlite3"),
        64 * 1024 * 1024,
    )
    .context(id.parse().unwrap())
    .unwrap();
    context.validate().unwrap();
    assert_eq!(context.sessions.len(), 1);
}

#[tokio::test]
async fn executable_starts_and_restores_records_without_any_model_or_agent() {
    let dir = tempfile::tempdir().unwrap();
    let initial = dir.path().join("initial.json");
    std::fs::write(
        &initial,
        serde_json::to_vec(&json!({
            "http": {"listen":"127.0.0.1:0", "token":"tttttttttttttttttttttttttttttttt"},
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
    let (mut child, base) = launch(&data, Some(&initial)).await;
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let token = "t".repeat(32);
    let health: Value = client
        .get(format!("{base}/health"))
        .bearer_auth(&token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(health["ready"], true);
    for capability in ["text_available", "acp_available", "voice_available"] {
        assert_eq!(health[capability], false);
    }
    let response = client
        .post(format!("{base}/input"))
        .bearer_auth(&token)
        .json(&json!({"text":"hello"}))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 503);
    assert_eq!(
        response.json::<Value>().await.unwrap()["code"],
        "model_unavailable"
    );
    terminate(&mut child).await;
    let (mut child, base) = launch(&data, None).await;
    let restored: Value = client
        .get(format!("{base}/sessions"))
        .bearer_auth(&token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(restored["total"], 0);
    terminate(&mut child).await;
}
