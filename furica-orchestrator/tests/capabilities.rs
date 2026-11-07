mod support;

use furica_orchestrator::{
    Orchestrator,
    configuration::application::{OrchestratorConfig, runtime},
    infrastructure::components,
    infrastructure::sqlite::ConfigStore,
};
use serde_json::json;

fn minimal(path: &std::path::Path) -> OrchestratorConfig {
    serde_json::from_value(json!({
        "http": {"token": "tttttttttttttttttttttttttttttttt"}, "workspace": path,
        "limits": {
            "max_acp_sessions": 0, "max_runs": 0, "question_timeout_ms": 0,
            "inference_timeout_ms": 0,
            "max_history_messages": 0, "max_context_bytes": 0, "max_output_tokens": 0,
            "max_utterance_ms": 0, "max_generated_audio_ms": 0,
            "heartbeat_timeout_ms": 0, "upload_retry_limit": 0, "upload_retry_window_ms": 0
        }
    }))
    .unwrap()
}

#[tokio::test]
async fn no_capabilities_need_no_credentials_or_inference_parameters() {
    let directory = tempfile::tempdir().unwrap();
    let config = minimal(directory.path());
    config.validate().unwrap();
    let components = components::assemble(&config, String::new()).await.unwrap();
    assert!(components.model().is_none());
    assert!(components.agents().is_empty());
    let path = directory.path().join("configuration.sqlite3");
    let (store, _) = ConfigStore::open(&path, Some(&config)).unwrap();
    let orchestrator = Orchestrator::new(components, path.clone()).await.unwrap();
    let session = support::seed_session(directory.path());
    assert_eq!(
        orchestrator.input("hello".into()).await.unwrap_err().code,
        "model_unavailable"
    );
    assert_eq!(
        orchestrator
            .open_voice_input("test".into())
            .await
            .unwrap_err()
            .code,
        "voice_unavailable"
    );
    orchestrator.interrupt().await.unwrap();
    assert_eq!(orchestrator.health().await["ready"], true);
    orchestrator.shutdown().await.unwrap();
    let restored = store.read().unwrap();
    assert!(!restored.models.enabled() && restored.acp.is_none() && restored.speech.is_none());
    let components = components::assemble(&restored, String::new())
        .await
        .unwrap();
    let orchestrator = Orchestrator::new(components, path).await.unwrap();
    assert_eq!(
        orchestrator.session_status(session.id).await.unwrap()["session"]["id"],
        session.id.to_string()
    );
    orchestrator.shutdown().await.unwrap();
}

#[test]
fn orchestrator_validates_only_configured_capabilities() {
    let directory = tempfile::tempdir().unwrap();
    let mut config = minimal(directory.path());
    config.models = support::config(directory.path()).models;
    assert!(config.validate().is_err());
    config.models = Default::default();
    config.acp = support::config(directory.path()).acp;
    assert!(config.validate().is_err());
    config.acp = None;
    config.validate().unwrap();
}

#[test]
fn recognition_and_synthesis_are_independently_optional() {
    let directory = tempfile::tempdir().unwrap();
    for speech in [
        json!({}),
        json!({"stt": {"provider":"sensevoice", "model_path":"/models/stt.onnx", "tokens_path":"/models/tokens.txt"}}),
        json!({"tts": {"provider":"aliyun", "endpoint":"wss://speech.example/tts", "model":"tts", "voice":"voice", "api_key":"fixture-api-key"}}),
    ] {
        let mut value = serde_json::to_value(support::config(directory.path())).unwrap();
        value["models"] = json!({});
        value["acp"] = json!(null);
        value["speech"] = speech;
        let config: OrchestratorConfig = serde_json::from_value(value).unwrap();
        config.validate().unwrap();
        assert!(!config.models.enabled());
    }
}

#[test]
fn orchestrator_owns_runtime_parameter_validation() {
    use furica_executor::sessions::SessionLimits;
    let limits = SessionLimits {
        max_runs: 0,
        ..Default::default()
    };
    assert!(runtime::validate_session_limits(&limits).is_err());
    runtime::validate_agents(&[], &limits).unwrap();
}
