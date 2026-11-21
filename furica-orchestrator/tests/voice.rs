mod support;
use serde_json::Value;
use std::{sync::Arc, time::Duration};
use support::*;
use uuid::Uuid;
fn id(lease: &Value) -> Uuid {
    serde_json::from_value(lease["channel_id"].clone()).unwrap()
}
fn token(lease: &Value) -> &str {
    lease["voice_token"].as_str().unwrap()
}
async fn orchestrator(dir: &std::path::Path) -> Arc<furica_orchestrator::Orchestrator> {
    model_orchestrator(
        dir,
        config(dir),
        Arc::new(Model::default()),
        Arc::new(Execution::new(dir.join("configuration.sqlite3"))),
        true,
    )
    .await
}
#[tokio::test]
async fn concurrent_open_and_expired_owners_are_isolated() {
    let dir = tempfile::tempdir().unwrap();
    let orchestrator = orchestrator(dir.path()).await;
    let (a, b) = tokio::join!(
        orchestrator.open_voice_input("a".into()),
        orchestrator.open_voice_input("b".into())
    );
    assert_ne!(a.is_ok(), b.is_ok());
    let lease = a.or(b).unwrap();
    assert_eq!(
        orchestrator
            .heartbeat(id(&lease), "wrong")
            .await
            .unwrap_err()
            .code,
        "invalid_voice_token"
    );
    orchestrator
        .close_voice(id(&lease), token(&lease))
        .await
        .unwrap();
    let next = orchestrator.open_voice_input("next".into()).await.unwrap();
    assert_ne!(id(&lease), id(&next));
    assert_eq!(
        orchestrator
            .upload(id(&lease), token(&lease), 0, vec![0, 0])
            .await
            .unwrap_err()
            .code,
        "voice_closed"
    );
    assert_eq!(
        orchestrator
            .take_audio(id(&lease), token(&lease))
            .await
            .err()
            .unwrap()
            .code,
        "voice_closed"
    );
    orchestrator.shutdown().await.unwrap();
}
#[tokio::test]
async fn upload_deduplicates_and_rejects_gaps_and_conflicts() {
    let dir = tempfile::tempdir().unwrap();
    let orchestrator = orchestrator(dir.path()).await;
    let lease = orchestrator.open_voice_input("owner".into()).await.unwrap();
    assert_eq!(
        orchestrator
            .upload(id(&lease), token(&lease), 0, vec![0, 0])
            .await
            .unwrap()["duplicate"],
        false
    );
    assert_eq!(
        orchestrator
            .upload(id(&lease), token(&lease), 0, vec![0, 0])
            .await
            .unwrap()["duplicate"],
        true
    );
    assert_eq!(
        orchestrator
            .upload(id(&lease), token(&lease), 0, vec![1, 0])
            .await
            .unwrap_err()
            .code,
        "batch_conflict"
    );
    assert_eq!(
        orchestrator
            .upload(id(&lease), token(&lease), 2, vec![0, 0])
            .await
            .unwrap_err()
            .code,
        "sequence_gap"
    );
    assert!(
        orchestrator
            .upload(id(&lease), token(&lease), 1, vec![0])
            .await
            .is_err()
    );
    let (_, _, cancel) = orchestrator
        .take_audio(id(&lease), token(&lease))
        .await
        .unwrap();
    assert_eq!(
        orchestrator
            .take_audio(id(&lease), token(&lease))
            .await
            .err()
            .unwrap()
            .code,
        "download_claimed"
    );
    cancel.cancel();
    tokio::time::timeout(Duration::from_secs(2), async {
        while !orchestrator.health().await["voice_channel_id"].is_null() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert!(orchestrator.query().await.unwrap().sessions.is_empty());
    orchestrator.shutdown().await.unwrap();
}
#[tokio::test]
async fn heartbeat_timeout_releases_channel() {
    let dir = tempfile::tempdir().unwrap();
    let mut config = config(dir.path());
    config.limits.heartbeat_timeout_ms = 5001;
    let orchestrator = model_orchestrator(
        dir.path(),
        config,
        Arc::new(Model::default()),
        Arc::new(Execution::new(dir.path().join("configuration.sqlite3"))),
        true,
    )
    .await;
    let lease = orchestrator.open_voice_input("owner".into()).await.unwrap();
    tokio::time::sleep(Duration::from_millis(5150)).await;
    assert_eq!(
        orchestrator
            .heartbeat(id(&lease), token(&lease))
            .await
            .unwrap_err()
            .code,
        "voice_closed"
    );
    assert!(orchestrator.health().await["voice_channel_id"].is_null());
    orchestrator.shutdown().await.unwrap();
}
