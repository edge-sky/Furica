mod support;
use furica_orchestrator::configuration::application::OrchestratorConfig;
use furica_orchestrator::infrastructure::sqlite::ConfigStore;
use serde_json::json;

#[test]
fn old_speech_settings_default_and_custom_vad_survives_storage() {
    let dir = tempfile::tempdir().unwrap();
    let mut doc = serde_json::to_value(support::config(dir.path())).unwrap();
    doc["speech"] = json!({"stt":null,"tts":null});
    let old: OrchestratorConfig = serde_json::from_value(doc.clone()).unwrap();
    old.validate().unwrap();
    let vad = &old.speech.as_ref().unwrap().vad;
    assert_eq!(vad.min_speech_ms, 64);
    assert_eq!(vad.min_silence_ms, 300);
    assert_eq!(vad.speech_threshold, 0.5);
    assert_eq!(vad.silence_threshold, 0.35);
    doc["speech"]["vad"] = json!({"speech_threshold":0.4,"silence_threshold":0.25,"min_speech_ms":128,"min_silence_ms":1200});
    let custom: OrchestratorConfig = serde_json::from_value(doc.clone()).unwrap();
    custom.validate().unwrap();
    let (store, _) = ConfigStore::open(&dir.path().join("config.sqlite3"), Some(&custom)).unwrap();
    assert_eq!(
        serde_json::to_value(store.read().unwrap()).unwrap()["speech"],
        doc["speech"]
    );
}

#[test]
fn rejects_invalid_thresholds_and_unbounded_confirmation_buffers() {
    let dir = tempfile::tempdir().unwrap();
    let mut doc = serde_json::to_value(support::config(dir.path())).unwrap();
    for vad in [
        json!({"speech_threshold":1}),
        json!({"speech_threshold":0.35}),
        json!({"silence_threshold":0}),
        json!({"silence_threshold":0.7}),
        json!({"min_speech_ms":0}),
        json!({"min_speech_ms":1001}),
        json!({"min_silence_ms":0}),
        json!({"min_silence_ms":5001}),
    ] {
        doc["speech"] = json!({"stt":null,"tts":null,"vad":vad});
        let config: OrchestratorConfig = serde_json::from_value(doc.clone()).unwrap();
        assert_eq!(config.validate().unwrap_err().code, "invalid_vad");
    }
    doc["speech"]["vad"] = json!({"min_silence_ms":1000,"typo":true});
    assert!(serde_json::from_value::<OrchestratorConfig>(doc).is_err());
}
