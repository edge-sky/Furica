use furica_orchestrator::bootstrap;
use serde_json::json;

#[tokio::test]
async fn embedded_preserves_ownership_and_restores_history() {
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
}
