use furica_orchestrator::bootstrap;
use serde_json::json;

#[tokio::test]
async fn embedded_needs_no_http_secret_preserves_ownership_and_restores_history() {
    let dir = tempfile::tempdir().unwrap();
    let initial = dir.path().join("initial.json");
    std::fs::write(
        &initial,
        serde_json::to_vec(&json!({
            "http": {}, "workspace": dir.path().join("workspace")
        }))
        .unwrap(),
    )
    .unwrap();
    let data = dir.path().join("data");
    let orchestrator = bootstrap::start_embedded(data.clone(), Some(initial))
        .await
        .unwrap();
    assert_eq!(orchestrator.health().await["ready"], true);
    let session = furica_orchestrator::infrastructure::sqlite::SessionStore::new(
        data.join("configuration.sqlite3"),
        64 * 1024 * 1024,
    )
    .create_session()
    .unwrap();
    assert_eq!(
        bootstrap::start_embedded(data.clone(), None)
            .await
            .err()
            .unwrap()
            .code,
        "orchestrator_data_in_use"
    );
    orchestrator.shutdown().await.unwrap();
    drop(orchestrator);
    let restored = bootstrap::start_embedded(data.clone(), None).await.unwrap();
    assert_eq!(
        restored.session_status(session.id).await.unwrap()["session"]["id"],
        session.id.to_string()
    );
    restored.shutdown().await.unwrap();
    drop(restored);
    // Keeping the HTTP binary must not weaken its credential requirement.
    assert!(bootstrap::start(data, None).await.is_err());
}

#[tokio::test]
async fn embedded_does_not_bind_the_configured_http_port() {
    let occupied = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let dir = tempfile::tempdir().unwrap();
    let initial = dir.path().join("initial.json");
    std::fs::write(
        &initial,
        serde_json::to_vec(&json!({
            "http": {"listen": occupied.local_addr().unwrap(), "token": ""},
            "workspace": dir.path().join("workspace")
        }))
        .unwrap(),
    )
    .unwrap();
    let orchestrator = bootstrap::start_embedded(dir.path().join("data"), Some(initial))
        .await
        .unwrap();
    assert_eq!(orchestrator.health().await["ready"], true);
    orchestrator.shutdown().await.unwrap();
}
