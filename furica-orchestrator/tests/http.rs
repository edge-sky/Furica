mod support;
use futures_util::StreamExt;
use serde_json::{Value, json};
use std::sync::Arc;
use support::*;

#[tokio::test]
async fn loopback_http_enforces_authorization_origin_host_and_resource_contracts() {
    let dir = tempfile::tempdir().unwrap();
    let model = Arc::new(Model::default());
    let executor = Arc::new(Execution::new(dir.path().join("configuration.sqlite3")));
    let orchestrator = model_orchestrator(
        dir.path(),
        config(dir.path()),
        model.clone(),
        executor,
        false,
    )
    .await;
    let server = Server::start(orchestrator, dir.path()).await;
    assert_eq!(
        server
            .client
            .get(format!("{}/health", server.base))
            .send()
            .await
            .unwrap()
            .status(),
        401
    );
    assert_eq!(
        server
            .get("/health")
            .header("Host", "evil.example")
            .send()
            .await
            .unwrap()
            .status(),
        403
    );
    assert_eq!(
        server
            .get("/health")
            .header("Origin", "https://evil.example")
            .send()
            .await
            .unwrap()
            .status(),
        403
    );
    let allowed = server
        .get("/health")
        .header("Origin", "http://localhost:3000")
        .send()
        .await
        .unwrap();
    assert_eq!(
        allowed.headers()["access-control-allow-origin"],
        "http://localhost:3000"
    );
    assert_eq!(allowed.json::<Value>().await.unwrap()["ready"], true);
    let options = server
        .client
        .request(
            reqwest::Method::OPTIONS,
            format!("{}/sessions", server.base),
        )
        .header("Origin", "http://localhost:3000")
        .header("Access-Control-Request-Method", "POST")
        .header(
            "Access-Control-Request-Headers",
            "authorization,content-type",
        )
        .send()
        .await
        .unwrap();
    assert_eq!(options.status(), 204);
    let session = seed_session(dir.path());
    let id = session.id.to_string();
    for path in [
        "/sessions".to_owned(),
        "/interaction/session".to_owned(),
        format!("/sessions/{id}/text"),
    ] {
        assert_eq!(
            server
                .post(&path)
                .json(&json!({"session_id":id,"text":"old"}))
                .send()
                .await
                .unwrap()
                .status(),
            404
        );
    }
    assert_eq!(
        server
            .post("/voice")
            .json(&json!({"session_id":id,"owner":"old"}))
            .send()
            .await
            .unwrap()
            .status(),
        400
    );
    let reply = server
        .post("/input")
        .json(&json!({"text":"hello"}))
        .send()
        .await
        .unwrap();
    assert_eq!(reply.status(), 202);
    until(|| !model.calls.lock().unwrap().is_empty()).await;
    let messages: Value = server
        .get(&format!("/sessions/{id}/messages?offset=0&limit=1"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(messages["items"].as_array().unwrap().len(), 1);
    assert!(!messages.to_string().contains("continuation"));
    let task = uuid::Uuid::new_v4();
    let store = furica_orchestrator::infrastructure::sqlite::SessionStore::new(
        dir.path().join("configuration.sqlite3"),
        64 * 1024 * 1024,
    );
    store
        .task_event(
            task,
            None,
            "recognition",
            &furica_executor::tasks::TaskEvent::Result(
                furica_executor::tasks::TaskResult::Transcript("recognized text".into()),
            ),
        )
        .unwrap();
    store
        .task_event(
            task,
            None,
            "recognition",
            &furica_executor::tasks::TaskEvent::State(furica_executor::tasks::TaskState::Completed),
        )
        .unwrap();
    let detail: Value = server
        .get(&format!("/tasks/{task}"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        detail,
        json!({"task_id":task,"state":"Completed","result":{"transcript":"recognized text"},"error":null})
    );
    assert_eq!(
        server
            .get("/sessions?limit=201")
            .send()
            .await
            .unwrap()
            .status(),
        400
    );
    assert_eq!(
        server
            .post("/acp/prepare")
            .json(&json!({}))
            .send()
            .await
            .unwrap()
            .status(),
        404
    );
    let mut updated = server.orchestrator.config();
    updated.limits.inference_timeout_ms = 42_000;
    updated.models = Default::default();
    updated.acp = None;
    let saved: Value = server
        .client
        .put(format!("{}/configuration", server.base))
        .bearer_auth(&server.token)
        .json(&updated)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(saved["restart_required"], false);
    assert_eq!(saved["applied"], true);
    assert_eq!(
        server.orchestrator.config().limits.inference_timeout_ms,
        42_000
    );
    assert_eq!(
        server
            .get("/configuration")
            .send()
            .await
            .unwrap()
            .json::<Value>()
            .await
            .unwrap()["limits"]["inference_timeout_ms"],
        42_000
    );
    server.close().await;
}

#[tokio::test]
async fn audio_stream_has_framed_identity_and_disconnect_releases_without_replay() {
    let dir = tempfile::tempdir().unwrap();
    let model = Arc::new(Model::default());
    model.script.lock().unwrap().extend([
        tool("speak", "speech", json!({"text":"hello"})),
        answer("done"),
    ]);
    let orchestrator = model_orchestrator(
        dir.path(),
        config(dir.path()),
        model,
        Arc::new(Execution::new(dir.path().join("configuration.sqlite3"))),
        true,
    )
    .await;
    let server = Server::start(orchestrator, dir.path()).await;
    let lease: Value = server
        .post("/voice")
        .json(&json!({"owner":"web"}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let channel = lease["channel_id"].as_str().unwrap();
    let token = lease["voice_token"].as_str().unwrap();
    let response = server
        .get(&format!("/voice/{channel}/audio"))
        .header("X-Voice-Token", token)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    assert_eq!(
        server
            .get(&format!("/voice/{channel}/audio"))
            .header("X-Voice-Token", token)
            .send()
            .await
            .unwrap()
            .status(),
        409
    );
    server.orchestrator.input("speak".into()).await.unwrap();
    let mut stream = response.bytes_stream();
    let mut bytes = Vec::new();
    tokio::time::timeout(std::time::Duration::from_secs(2), async {
        loop {
            bytes.extend_from_slice(&stream.next().await.unwrap().unwrap());
            if bytes.len() >= 4 {
                let len = u32::from_le_bytes(bytes[..4].try_into().unwrap()) as usize;
                if bytes.len() >= 4 + len + 320 {
                    break;
                }
            }
        }
    })
    .await
    .unwrap();
    let header_len = u32::from_le_bytes(bytes[..4].try_into().unwrap()) as usize;
    let envelope: Value = serde_json::from_slice(&bytes[4..4 + header_len]).unwrap();
    assert_eq!(envelope["channel_id"], channel);
    assert!(uuid::Uuid::parse_str(envelope["item_id"].as_str().unwrap()).is_ok());
    assert_eq!(envelope["samples"], 1600);
    assert_eq!(
        &bytes[4 + header_len..4 + header_len + 2],
        &42i16.to_le_bytes()
    );
    drop(stream);
    tokio::time::timeout(std::time::Duration::from_secs(3), async {
        while !server.orchestrator.health().await["voice_channel_id"].is_null() {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(
        server
            .post(&format!("/voice/{channel}/heartbeat"))
            .header("X-Voice-Token", token)
            .send()
            .await
            .unwrap()
            .status(),
        410
    );
    server.close().await;
}

#[tokio::test]
async fn sse_notifies_database_changes_without_exposing_context_or_audio() {
    let dir = tempfile::tempdir().unwrap();
    let c = config(dir.path());
    let orchestrator = model_orchestrator(
        dir.path(),
        c,
        Arc::new(Model::default()),
        Arc::new(Execution::new(dir.path().join("configuration.sqlite3"))),
        false,
    )
    .await;
    orchestrator.flush().await.unwrap();
    let server = Server::start(orchestrator, dir.path()).await;
    let response = server.get("/events").send().await.unwrap();
    assert_eq!(response.status(), 200);
    let mut stream = response.bytes_stream();
    server.orchestrator.input("hello".into()).await.unwrap();
    let result = tokio::time::timeout(std::time::Duration::from_secs(2), async {
        let mut data = String::new();
        while !data.contains("sessions_changed") && !data.contains("resync") {
            let bytes = stream.next().await.unwrap().unwrap();
            data.push_str(std::str::from_utf8(&bytes).unwrap());
        }
        data
    })
    .await
    .unwrap();
    assert!(!result.contains("samples"));
    assert!(!result.contains("continuation"));
    assert_eq!(
        server
            .get("/sessions")
            .send()
            .await
            .unwrap()
            .json::<Value>()
            .await
            .unwrap()["total"],
        1
    );
    drop(stream);
    server.close().await;
}
