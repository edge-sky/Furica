mod support;
use furica_orchestrator::{
    configuration::application::OrchestratorConfig, infrastructure::sqlite::ConfigStore,
};
use serde_json::json;

#[test]
fn direct_credentials_roundtrip_and_environment_reference_fields_are_rejected() {
    let directory = tempfile::tempdir().unwrap();
    let mut config = support::config(directory.path());
    config.models.providers[0].api_key = "direct-key-not-an-environment-variable".into();
    let path = directory.path().join("configuration.sqlite3");
    let (store, _) = ConfigStore::open(&path, Some(&config)).unwrap();
    let loaded = store.read().unwrap();
    assert_eq!(
        loaded.models.providers[0].api_key,
        config.models.providers[0].api_key
    );
    let mut document = serde_json::to_value(&loaded).unwrap();
    document["models"]["providers"][0]["api_key_env"] = json!("USER");
    assert!(serde_json::from_value::<OrchestratorConfig>(document).is_err());
    let mut speech = serde_json::to_value(&loaded).unwrap();
    speech["speech"] = json!({"stt":{"provider":"aliyun","endpoint":"https://example.com/stt","model":"stt","api_key_env":"USER"}});
    assert!(serde_json::from_value::<OrchestratorConfig>(speech).is_err());
}

#[tokio::test]
async fn invalid_save_returns_a_field_and_preserves_saved_and_active_configuration() {
    let directory = tempfile::tempdir().unwrap();
    let model = std::sync::Arc::new(support::Model::default());
    let executor = std::sync::Arc::new(support::Execution::new(
        directory.path().join("configuration.sqlite3"),
    ));
    let original = support::config(directory.path());
    let orchestrator =
        support::model_orchestrator(directory.path(), original.clone(), model, executor, false)
            .await;
    let mut candidate = original.clone();
    candidate.models.providers[0].api_key = String::new();
    let error = orchestrator
        .update_configuration(candidate)
        .await
        .unwrap_err();
    assert_eq!(error.code, "invalid_configuration");
    assert_eq!(error.field.as_deref(), Some("models.providers[0].api_key"));
    assert!(!error.message.is_empty());
    assert!(orchestrator.config().models == original.models);
    assert!(orchestrator.saved_configuration().await.unwrap().models == original.models);
    assert_eq!(orchestrator.health().await["ready"], true);
    orchestrator.shutdown().await.unwrap();
}

#[test]
fn missing_modules_are_optional_but_present_modules_report_their_own_fields() {
    let directory = tempfile::tempdir().unwrap();
    let minimal: OrchestratorConfig =
        serde_json::from_value(json!({"workspace":directory.path()})).unwrap();
    minimal.validate().unwrap();
    let original = serde_json::to_value(support::config(directory.path())).unwrap();
    for (pointer, replacement, expected) in [
        (
            "/models/providers/0/api_key",
            json!(""),
            "models.providers[0].api_key",
        ),
        (
            "/models/providers/0/base_url",
            json!(""),
            "models.providers[0].base_url",
        ),
        (
            "/models/providers/0/models/0/id",
            json!(""),
            "models.providers[0].models[0].id",
        ),
        ("/models/default/model", json!("absent"), "models.default"),
        ("/acp/command", json!(""), "acp.command"),
        ("/limits/max_runs", json!(0), "limits.max_runs"),
    ] {
        let mut candidate = original.clone();
        *candidate.pointer_mut(pointer).unwrap() = replacement;
        let config: OrchestratorConfig = serde_json::from_value(candidate).unwrap();
        let error = config.validate().unwrap_err();
        assert_eq!(error.field.as_deref(), Some(expected));
    }
    for kind in ["stt", "tts"] {
        let mut candidate = original.clone();
        candidate["speech"] = json!({kind:{"provider":"volcengine","endpoint":"https://speech.example/api","model":"model","api_key":"","voice":"voice","resource_id":"resource"}});
        if kind == "stt" {
            candidate["speech"][kind]
                .as_object_mut()
                .unwrap()
                .remove("voice");
        }
        let config: OrchestratorConfig = serde_json::from_value(candidate).unwrap();
        assert_eq!(
            config.validate().unwrap_err().field,
            Some(format!("speech.{kind}.api_key"))
        );
    }
}
