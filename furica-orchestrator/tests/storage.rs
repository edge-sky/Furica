mod support;
use furica_orchestrator::{
    infrastructure::sqlite::ConfigStore, infrastructure::sqlite::JournalStore,
};
use serde_json::json;
use std::sync::{Arc, atomic::Ordering};
use support::*;

#[test]
fn sqlite_initialization_commit_and_rollback_are_explicit() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.sqlite");
    let c = config(dir.path());
    assert_eq!(
        ConfigStore::open(&path, None).err().unwrap().code,
        "initialization_required"
    );
    let (store, original) = ConfigStore::open(&path, Some(&c)).unwrap();
    let db = rusqlite::Connection::open(&path).unwrap();
    assert_eq!(
        db.query_row("PRAGMA user_version", [], |r| r.get::<_, u32>(0))
            .unwrap(),
        9
    );
    assert_eq!(
        ConfigStore::open(&path, Some(&c)).err().unwrap().code,
        "already_initialized"
    );
    let mut changed = original.clone();
    changed.limits.inference_timeout_ms = 42_000;
    store.save(&changed).unwrap();
    assert_eq!(
        ConfigStore::open(&path, None)
            .unwrap()
            .1
            .limits
            .inference_timeout_ms,
        42_000
    );
    db.execute_batch("CREATE TRIGGER fail_save BEFORE INSERT ON host_configuration BEGIN SELECT RAISE(ABORT,'injected'); END;").unwrap();
    assert!(store.save(&original).is_err());
    assert_eq!(store.read().unwrap().limits.inference_timeout_ms, 42_000);
    db.execute_batch("PRAGMA user_version=10;").unwrap();
    assert_eq!(
        ConfigStore::open(&path, None).err().unwrap().code,
        "unsupported_database"
    );
}

#[test]
fn configuration_rejects_retired_http_and_inapplicable_protocol_options() {
    let dir = tempfile::tempdir().unwrap();
    let c = config(dir.path());
    let mut obsolete = serde_json::to_value(&c).unwrap();
    obsolete["http"] = json!({"listen":"127.0.0.1:0"});
    assert!(
        serde_json::from_value::<furica_orchestrator::configuration::application::OrchestratorConfig>(obsolete)
            .is_err()
    );
    let mut value = serde_json::to_value(&c).unwrap();
    value["models"]["providers"][0]["models"][0]["version"] = json!("wrong-protocol");
    assert!(
        serde_json::from_value::<furica_orchestrator::configuration::application::OrchestratorConfig>(value)
            .is_err()
    );
}

#[test]
fn legacy_database_prompt_is_retired_without_losing_other_configuration() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.sqlite");
    let original = config(dir.path());
    let db = v4_configuration(&path, &original);
    db.execute(
        "INSERT INTO host_configuration(key,value) VALUES('instructions',?1)",
        ["\"old database prompt\""],
    )
    .unwrap();
    let (store, restored) = ConfigStore::open(&path, None).unwrap();
    assert_eq!(restored.workspace, original.workspace);
    assert_eq!(
        db.query_row(
            "SELECT count(*) FROM pragma_table_info('host_configuration') WHERE name IN ('key','value','instructions')",
            [],
            |r| r.get::<_, u32>(0)
        )
        .unwrap(),
        0
    );
    store.save(&restored).unwrap();
    assert_eq!(store.read().unwrap().workspace, original.workspace);
    let mut obsolete = serde_json::to_value(original).unwrap();
    obsolete["instructions"] = json!("old database prompt");
    assert!(
        serde_json::from_value::<furica_orchestrator::configuration::application::OrchestratorConfig>(obsolete)
            .is_err()
    );
}

#[test]
fn migration_ignores_retired_limits_and_rejects_unknown_fields_without_mutation() {
    for legacy_without_model in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.sqlite");
        let mut original = config(dir.path());
        if legacy_without_model {
            original.models = Default::default();
        }
        let db = v4_configuration(&path, &original);
        if legacy_without_model {
            db.execute(
                "DELETE FROM host_configuration WHERE key LIKE 'models.%'",
                [],
            )
            .unwrap();
        }
        db.execute_batch("INSERT INTO host_configuration VALUES('limits.connect_timeout_ms','12345'),('limits.idle_timeout_ms','54321');").unwrap();
        let snapshot = || {
            db.prepare("SELECT key,value FROM host_configuration ORDER BY key")
                .unwrap()
                .query_map([], |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
                })
                .unwrap()
                .collect::<rusqlite::Result<Vec<_>>>()
                .unwrap()
        };
        // Compatibility is limited to migration; public input stays strict.
        let mut invalid = serde_json::to_value(&original).unwrap();
        invalid["limits"]["idle_timeout_ms"] = json!(54321);
        assert!(
            serde_json::from_value::<
                furica_orchestrator::configuration::application::OrchestratorConfig,
            >(invalid)
            .is_err()
        );
        db.execute(
            "INSERT INTO host_configuration VALUES('limits.unknown_timeout_ms','1000')",
            [],
        )
        .unwrap();
        let before = snapshot();
        assert!(ConfigStore::open(&path, None).is_err());
        assert_eq!(snapshot(), before);
        assert_eq!(
            db.query_row("PRAGMA user_version", [], |r| r.get::<_, u32>(0))
                .unwrap(),
            4
        );
        db.execute(
            "DELETE FROM host_configuration WHERE key='limits.unknown_timeout_ms'",
            [],
        )
        .unwrap();
        let (store, reopened) = ConfigStore::open(&path, None).unwrap();
        assert_eq!(
            serde_json::to_value(&reopened).unwrap(),
            serde_json::to_value(&original).unwrap()
        );
        assert_eq!(
            serde_json::to_value(store.read().unwrap()).unwrap(),
            serde_json::to_value(&original).unwrap()
        );
    }
}

#[test]
fn migration_applies_defaults_and_structured_reads_reject_invalid_values() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.sqlite");
    let db = v4_configuration(&path, &config(dir.path()));
    db.execute(
        "DELETE FROM host_configuration WHERE key LIKE 'limits.%'",
        [],
    )
    .unwrap();
    db.execute("UPDATE host_configuration SET value=json_remove(value,'$[0].connect_timeout_ms') WHERE key='models.providers'", []).unwrap();
    let (store, loaded) = ConfigStore::open(&path, None).unwrap();
    assert_eq!(loaded.limits.channel_capacity, 128);
    assert_eq!(
        serde_json::to_value(&loaded).unwrap()["models"]["providers"][0]["connect_timeout_ms"],
        10000
    );
    db.execute("UPDATE host_configuration SET channel_capacity=0", [])
        .unwrap();
    assert!(store.read().is_err());
    assert!(
        db.execute(
            "UPDATE host_configuration SET channel_capacity='invalid'",
            []
        )
        .is_err()
    );
    db.execute("DELETE FROM host_configuration", []).unwrap();
    assert!(store.read().is_err());
}

#[test]
fn v5_migration_removes_http_settings_and_preserves_messages_and_configuration() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.sqlite");
    let original = config(dir.path());
    ConfigStore::open(&path, Some(&original)).unwrap();
    let journal = JournalStore::new(path.clone(), 64 * 1024 * 1024);
    let message = test_message(1);
    journal
        .receive(
            uuid::Uuid::new_v4(),
            1,
            &[furica_executor::conversation::JournalEvent::MessageRecorded(message.clone())],
        )
        .unwrap();
    let db = rusqlite::Connection::open(&path).unwrap();
    db.execute_batch(
        "ALTER TABLE host_configuration ADD COLUMN http_listen TEXT NOT NULL DEFAULT '127.0.0.1:8765';
        ALTER TABLE host_configuration ADD COLUMN http_token TEXT NOT NULL DEFAULT '';
        UPDATE host_configuration SET http_token='retired-token', channel_capacity=0;
        CREATE TABLE configuration_origins(position INTEGER PRIMARY KEY CHECK(position>=0), origin TEXT NOT NULL) STRICT;
        INSERT INTO configuration_origins VALUES(0,'http://localhost:3000');
        PRAGMA user_version=5;",
    )
    .unwrap();

    assert!(ConfigStore::open(&path, None).is_err());
    assert_eq!(
        db.query_row("PRAGMA user_version", [], |row| row.get::<_, u32>(0))
            .unwrap(),
        5
    );
    assert_eq!(
        db.query_row("SELECT http_token FROM host_configuration", [], |row| {
            row.get::<_, String>(0)
        })
        .unwrap(),
        "retired-token"
    );
    db.execute(
        "UPDATE host_configuration SET channel_capacity=?1",
        [original.limits.channel_capacity],
    )
    .unwrap();

    let (store, migrated) = ConfigStore::open(&path, None).unwrap();
    assert_eq!(
        serde_json::to_value(&migrated).unwrap(),
        serde_json::to_value(&original).unwrap()
    );
    assert_eq!(journal.context().unwrap().messages[0].id, message.id);
    assert_eq!(
        db.query_row("PRAGMA user_version", [], |row| row.get::<_, u32>(0))
            .unwrap(),
        9
    );
    assert_eq!(
        db.query_row(
            "SELECT count(*) FROM pragma_table_info('host_configuration') WHERE name IN ('http_listen', 'http_token')",
            [],
            |row| row.get::<_, u32>(0),
        )
        .unwrap(),
        0
    );
    assert!(!db.table_exists(None, "configuration_origins").unwrap());
    store.save(&migrated).unwrap();
}

#[test]
fn structured_configuration_preserves_catalog_order_references_and_native_values() {
    use furica_orchestrator::configuration::application::{
        ModelProtocol, ModelReference, RuntimeLimits,
    };
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.sqlite");
    let mut original = config(dir.path());
    original.workspace = dir.path().join("中文 'workspace'");
    original.acp.as_mut().unwrap().args = vec![
        "--name".into(),
        "中文 'quoted'\nvalue".into(),
        "".into(),
        "--name".into(),
    ];
    original.acp.as_mut().unwrap().auth_method = Some("oauth".into());
    original.limits = RuntimeLimits {
        channel_capacity: 64,
        inference_timeout_ms: 11111,
        max_history_messages: 17,
        max_context_bytes: 30001,
        max_output_tokens: 999,
        max_utterance_ms: 20001,
        max_generated_audio_ms: 25001,
        max_agent_connections: 7,
        max_runs: 9,
        question_timeout_ms: 7777,
        heartbeat_timeout_ms: 55555,
        upload_retry_limit: 5,
        upload_retry_window_ms: 3210,
        context_max_bytes: 10000000,
    };
    original.models.providers[0].id = "z.provider".into();
    original.models.providers[0].name = "供应商 'quoted'".into();
    original.models.providers[0].api_key = "key-with-\"quotes\"".into();
    original.models.providers[0].models[0].supports_reasoning_effort = true;
    let mut second_model = original.models.providers[0].models[0].clone();
    second_model.id = "a.model".into();
    original.models.providers[0].models.push(second_model);
    let mut responses = original.models.providers[0].clone();
    responses.id = "a.provider".into();
    responses.protocol = ModelProtocol::OpenaiResponses;
    responses.models.truncate(1);
    responses.models[0].max_tokens_field = "max_completion_tokens".into();
    responses.models[0].supports_reasoning_effort = false;
    responses.models[0].supports_reasoning = true;
    let mut anthropic = responses.clone();
    anthropic.id = "m.provider".into();
    anthropic.protocol = ModelProtocol::Anthropic;
    anthropic.models[0].supports_reasoning = false;
    anthropic.models[0].supports_adaptive_thinking = true;
    anthropic.models[0].supports_thinking_budget = true;
    original.models.providers.extend([responses, anthropic]);
    original.models.default = Some(ModelReference {
        provider: "z.provider".into(),
        model: "a.model".into(),
    });
    for (purpose, provider) in [("route", "a.provider"), ("reply", "m.provider")] {
        original.models.overrides.insert(
            purpose.into(),
            ModelReference {
                provider: provider.into(),
                model: "test".into(),
            },
        );
    }
    // The same fixture exercises both migration and subsequent native reads/writes.
    let db = v4_configuration(&path, &original);
    db.execute_batch(
        "CREATE TABLE sessions(id TEXT PRIMARY KEY,document TEXT NOT NULL);
        INSERT INTO sessions VALUES('kept','unchanged history');",
    )
    .unwrap();
    assert_eq!(
        ConfigStore::open(&path, Some(&original))
            .err()
            .unwrap()
            .code,
        "already_initialized"
    );
    assert_eq!(
        db.query_row("PRAGMA user_version", [], |r| r.get::<_, u32>(0))
            .unwrap(),
        4
    );
    let (store, migrated) = ConfigStore::open(&path, None).unwrap();
    assert_eq!(
        serde_json::to_value(&migrated).unwrap(),
        serde_json::to_value(&original).unwrap()
    );
    store.save(&migrated).unwrap();
    assert_eq!(
        serde_json::to_value(store.read().unwrap()).unwrap(),
        serde_json::to_value(&original).unwrap()
    );
    assert_eq!(
        db.query_row(
            "SELECT count(*) FROM sqlite_schema WHERE name='sessions'",
            [],
            |r| r.get::<_, u32>(0)
        )
        .unwrap(),
        0
    );
    assert_eq!(
        db.query_row(
            "SELECT api_key FROM configuration_providers WHERE id='z.provider'",
            [],
            |r| r.get::<_, String>(0)
        )
        .unwrap(),
        original.models.providers[0].api_key
    );
    assert_eq!(
        db.query_row(
            "SELECT typeof(channel_capacity) FROM host_configuration",
            [],
            |r| r.get::<_, String>(0)
        )
        .unwrap(),
        "integer"
    );
    db.execute(
        "UPDATE configuration_providers SET name=?1 WHERE id='z.provider'",
        ["直接 SQL '更新'"],
    )
    .unwrap();
    assert_eq!(
        store.read().unwrap().models.providers[0].name,
        "直接 SQL '更新'"
    );
    db.execute_batch("PRAGMA foreign_keys=ON").unwrap();
    assert!(
        db.execute(
            "UPDATE configuration_model_selections SET model_id='missing' WHERE purpose='default'",
            []
        )
        .is_err()
    );
    assert!(
        db.execute(
            "UPDATE configuration_models SET supports_reasoning_effort=2",
            []
        )
        .is_err()
    );
}

#[test]
fn speech_variants_and_disabling_optional_modules_replace_all_saved_rows() {
    use furica_orchestrator::configuration::application::SpeechConfig;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.sqlite");
    let mut original = config(dir.path());
    let (store, _) = ConfigStore::open(&path, Some(&original)).unwrap();
    for (stt_index, stt) in [
        json!(null),
        json!({"provider":"sensevoice","model_path":"/模型/model.onnx","tokens_path":"/模型/tokens.txt"}),
        json!({"provider":"aliyun","endpoint":"https://speech.example/stt","model":"stt","api_key":"stt-key"}),
        json!({"provider":"volcengine","endpoint":"https://speech.example/stt","model":"stt","api_key":"stt-key","resource_id":"stt-resource"}),
    ].into_iter().enumerate() {
        for (tts_index, tts) in [
            json!(null),
            json!({"provider":"aliyun","endpoint":"wss://speech.example/tts","model":"tts","voice":"中文","api_key":"tts-key"}),
            json!({"provider":"volcengine","endpoint":"https://speech.example/tts","model":"tts","voice":"中文","api_key":"tts-key","resource_id":"tts-resource"}),
        ].into_iter().enumerate() {
            let speech = json!({"stt":stt,"tts":tts,"vad":{"speech_threshold":0.6,"silence_threshold":0.2,"min_speech_ms":100,"min_silence_ms":800}});
            original.speech = Some(serde_json::from_value::<SpeechConfig>(speech.clone()).unwrap());
            let migration_path = dir.path().join(format!("speech-{stt_index}-{tts_index}.sqlite"));
            v4_configuration(&migration_path, &original);
            let migrated = ConfigStore::open(&migration_path, None).unwrap().1;
            assert_eq!(serde_json::to_value(migrated).unwrap()["speech"], speech);
            store.save(&original).unwrap();
            assert_eq!(
                serde_json::to_value(store.read().unwrap()).unwrap()["speech"],
                speech
            );
        }
    }
    original.models.default = None;
    original.acp = None;
    original.speech = None;
    store.save(&original).unwrap();
    assert_eq!(
        serde_json::to_value(store.read().unwrap()).unwrap(),
        serde_json::to_value(&original).unwrap()
    );
    assert!(!store.read().unwrap().models.providers.is_empty());
    original.models.providers.clear();
    store.save(&original).unwrap();
    assert_eq!(
        serde_json::to_value(store.read().unwrap()).unwrap(),
        serde_json::to_value(&original).unwrap()
    );
    let db = rusqlite::Connection::open(&path).unwrap();
    assert_eq!(db.query_row("SELECT (SELECT count(*) FROM configuration_stt)
        +(SELECT count(*) FROM configuration_tts)+(SELECT count(*) FROM configuration_speech)
        +(SELECT count(*) FROM configuration_acp)+(SELECT count(*) FROM configuration_acp_args)
        +(SELECT count(*) FROM configuration_model_selections)+(SELECT count(*) FROM configuration_models)
        +(SELECT count(*) FROM configuration_providers)", [], |r|r.get::<_,u32>(0)).unwrap(), 0);
}

#[test]
fn migration_and_late_save_failures_roll_back_schema_version_and_all_configuration() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.sqlite");
    let mut original = config(dir.path());
    original.acp.as_mut().unwrap().args = vec!["original".into()];
    let db = v4_configuration(&path, &original);
    let old_rows = db
        .query_row("SELECT count(*) FROM host_configuration", [], |r| {
            r.get::<_, u32>(0)
        })
        .unwrap();
    db.execute_batch("CREATE TABLE configuration_acp(conflict TEXT)")
        .unwrap();
    assert!(ConfigStore::open(&path, None).is_err());
    assert_eq!(
        db.query_row("PRAGMA user_version", [], |r| r.get::<_, u32>(0))
            .unwrap(),
        4
    );
    assert_eq!(
        db.query_row("SELECT count(*) FROM host_configuration", [], |r| r
            .get::<_, u32>(0))
            .unwrap(),
        old_rows
    );
    assert_eq!(
        db.query_row(
            "SELECT count(*) FROM sqlite_master WHERE name='configuration_providers'",
            [],
            |r| r.get::<_, u32>(0)
        )
        .unwrap(),
        0
    );
    db.execute_batch("DROP TABLE configuration_acp").unwrap();
    let (store, _) = ConfigStore::open(&path, None).unwrap();
    db.execute_batch("CREATE TRIGGER fail_args BEFORE INSERT ON configuration_acp_args BEGIN SELECT RAISE(ABORT,'late failure'); END;").unwrap();
    let mut candidate = original.clone();
    candidate.models = Default::default();
    candidate.limits.inference_timeout_ms = 12345;
    candidate.acp.as_mut().unwrap().args = vec!["changed".into()];
    assert!(store.save(&candidate).is_err());
    assert_eq!(
        serde_json::to_value(store.read().unwrap()).unwrap(),
        serde_json::to_value(&original).unwrap()
    );
}

#[test]
fn native_sql_defaults_match_typed_defaults_without_rewriting_on_read() {
    use furica_orchestrator::configuration::application::OrchestratorConfig;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.sqlite");
    let expected: OrchestratorConfig =
        serde_json::from_value(json!({"workspace":dir.path(),"speech":{}})).unwrap();
    let (store, _) = ConfigStore::open(&path, Some(&expected)).unwrap();
    let db = rusqlite::Connection::open(&path).unwrap();
    db.execute("DELETE FROM host_configuration", []).unwrap();
    db.execute(
        "INSERT INTO host_configuration(id,workspace) VALUES(1,?1)",
        [dir.path().to_str().unwrap()],
    )
    .unwrap();
    db.execute("DELETE FROM configuration_speech", []).unwrap();
    db.execute("INSERT INTO configuration_speech(id) VALUES(1)", [])
        .unwrap();
    let data_version: u32 = db
        .query_row("PRAGMA data_version", [], |r| r.get(0))
        .unwrap();
    assert_eq!(
        serde_json::to_value(store.read().unwrap()).unwrap(),
        serde_json::to_value(expected).unwrap()
    );
    assert_eq!(
        db.query_row("PRAGMA data_version", [], |r| r.get::<_, u32>(0))
            .unwrap(),
        data_version
    );
}

fn v4_configuration(
    path: &std::path::Path,
    config: &furica_orchestrator::configuration::application::OrchestratorConfig,
) -> rusqlite::Connection {
    fn insert(db: &rusqlite::Connection, key: &str, value: &serde_json::Value) {
        if let serde_json::Value::Object(fields) = value {
            for (field, value) in fields {
                let path = if key.is_empty() {
                    field.clone()
                } else {
                    format!("{key}.{field}")
                };
                insert(db, &path, value);
            }
        } else {
            db.execute(
                "INSERT INTO host_configuration(key,value) VALUES(?1,?2)",
                rusqlite::params![key, value.to_string()],
            )
            .unwrap();
        }
    }
    let db = rusqlite::Connection::open(path).unwrap();
    db.execute_batch("CREATE TABLE host_configuration(key TEXT PRIMARY KEY NOT NULL,value TEXT NOT NULL); PRAGMA user_version=4;").unwrap();
    let mut legacy = serde_json::to_value(config).unwrap();
    legacy["http"] = json!({
        "listen": "127.0.0.1:8765",
        "token": "legacy-access-token",
        "allowed_origins": ["http://localhost:3000"]
    });
    insert(&db, "", &legacy);
    db
}

#[test]
fn early_v4_single_model_keeps_its_endpoint_and_credentials() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("v4.sqlite");
    let config = config(dir.path());
    let db = v4_configuration(&path, &config);
    db.execute(
        "DELETE FROM host_configuration WHERE key LIKE 'models.%'",
        [],
    )
    .unwrap();
    let provider = &config.models.providers[0];
    let old = json!({"protocol":provider.protocol,"endpoint":provider.endpoint(),"model":"test",
        "api_key":provider.api_key,"isolation_scope":"legacy","connect_timeout_ms":1000,
        "max_tokens_field":"max_tokens","supports_reasoning_effort":false});
    for (field, value) in old.as_object().unwrap() {
        db.execute(
            "INSERT INTO host_configuration VALUES(?1,?2)",
            rusqlite::params![format!("model.{field}"), value.to_string()],
        )
        .unwrap();
    }
    let (_, migrated) = ConfigStore::open(&path, None).unwrap();
    let selected = migrated.models.selected("reply").unwrap();
    let (restored, model) = migrated.models.resolve(selected).unwrap();
    assert_eq!(restored.endpoint(), provider.endpoint());
    assert!(restored.api_key == provider.api_key);
    assert_eq!(model.id, "test");
    assert_eq!(selected.provider, "legacy");
}

#[test]
fn old_database_is_rejected_without_mutation() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("old.sqlite");
    let db = rusqlite::Connection::open(&path).unwrap();
    db.execute_batch("CREATE TABLE session_snapshot(id INTEGER PRIMARY KEY, document TEXT); INSERT INTO session_snapshot VALUES(1,'old data'); PRAGMA user_version=3;").unwrap();
    assert_eq!(
        ConfigStore::open(&path, None).err().unwrap().code,
        "unsupported_database"
    );
    assert_eq!(
        db.query_row("SELECT document FROM session_snapshot", [], |r| r
            .get::<_, String>(0))
            .unwrap(),
        "old data"
    );
}

fn test_message(sequence: u64) -> furica_executor::conversation::Message {
    use furica_executor::conversation::*;
    Message {
        id: uuid::Uuid::new_v4(),
        sequence,
        category: MessageCategory::Record,
        route: None,
        tags: Default::default(),
        source_message_id: None,
        role: MessageRole::System,
        source: MessageSource::System,
        content: MessageContent::System(format!("message {sequence}")),
        state: MessageState::Complete,
        created_at_ms: 1,
        updated_at_ms: 1,
    }
}

#[test]
fn messages_are_transactional_idempotent_and_ordered() {
    use furica_executor::conversation::JournalEvent;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("data.sqlite");
    ConfigStore::open(&path, Some(&config(dir.path()))).unwrap();
    let store = JournalStore::new(&path, 64 * 1024 * 1024);
    let db = rusqlite::Connection::open(&path).unwrap();
    let stream = uuid::Uuid::new_v4();
    let mut message = test_message(1);
    let first = vec![JournalEvent::MessageRecorded(message.clone())];
    assert!(store.receive(stream, 2, &first).is_err());
    store.receive(stream, 1, &first).unwrap();
    store.receive(stream, 1, &first).unwrap();
    message.tags.insert("updated".into());
    let second = vec![JournalEvent::MessageRecorded(message.clone())];
    assert!(store.receive(stream, 1, &second).is_err());
    db.execute_batch("CREATE TRIGGER fail_receipt BEFORE UPDATE ON received_messages BEGIN SELECT RAISE(ABORT,'injected'); END;").unwrap();
    assert!(store.receive(stream, 2, &second).is_err());
    assert!(store.context().unwrap().messages[0].tags.is_empty());
    db.execute_batch("DROP TRIGGER fail_receipt;").unwrap();
    store.receive(stream, 2, &second).unwrap();
    assert!(
        store.context().unwrap().messages[0]
            .tags
            .contains("updated")
    );
    assert_eq!(store.page(None, "messages", 0, 1).unwrap()["total"], 1);
    assert!(JournalStore::new(&path, 1).context().is_err());
    assert!(store.receive(stream, 1, &first).is_err());
}

#[test]
fn pagination_filters_the_global_message_sequence_by_exact_tag() {
    use furica_executor::conversation::JournalEvent;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("data.sqlite");
    ConfigStore::open(&path, Some(&config(dir.path()))).unwrap();
    let store = JournalStore::new(&path, 1024 * 1024);
    let events: Vec<_> = (1..=4)
        .map(|i| {
            let mut m = test_message(i);
            m.tags.insert(if i % 2 == 0 { "ab" } else { "a" }.into());
            JournalEvent::MessageRecorded(m)
        })
        .collect();
    store.receive(uuid::Uuid::new_v4(), 1, &events).unwrap();
    let page = store.page(Some("a".into()), "messages", 1, 1).unwrap();
    assert_eq!(page["total"], 2);
    assert_eq!(page["items"][0]["sequence"], 3);
    assert_eq!(store.context().unwrap().messages.len(), 4);
}

#[tokio::test]
async fn failed_delivery_never_starts_prepared_work_and_retry_executes_once() {
    let dir = tempfile::tempdir().unwrap();
    let model = Arc::new(Model::default());
    model.script.lock().unwrap().push_back(tool(
        "prepare_run",
        "prepared",
        json!({"prompt":"task"}),
    ));
    let execution = Arc::new(Execution::new(dir.path().join("configuration.sqlite3")));
    let orchestrator = model_orchestrator(
        dir.path(),
        config(dir.path()),
        model.clone(),
        execution.clone(),
        false,
    )
    .await;
    let db = rusqlite::Connection::open(dir.path().join("configuration.sqlite3")).unwrap();
    db.execute_batch(
        "CREATE TRIGGER fail_run BEFORE INSERT ON runs BEGIN SELECT RAISE(ABORT,'injected'); END;",
    )
    .unwrap();
    orchestrator.input("prepare".into()).await.unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(3), async {
        while orchestrator.health().await["storage"] != "failed" {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert!(orchestrator.flush().await.is_err());
    assert_eq!(execution.opened.load(Ordering::Acquire), 0);
    assert_eq!(
        db.query_row("SELECT count(*) FROM runs", [], |r| r.get::<_, u64>(0))
            .unwrap(),
        0
    );
    db.execute_batch("DROP TRIGGER fail_run;").unwrap();
    orchestrator.flush().await.unwrap();
    until(|| execution.prompts.load(Ordering::Acquire) == 1).await;
    orchestrator.flush().await.unwrap();
    orchestrator.flush().await.unwrap();
    assert_eq!(execution.opened.load(Ordering::Acquire), 1);
    orchestrator.shutdown().await.unwrap();
    let store = JournalStore::new(dir.path().join("configuration.sqlite3"), 64 * 1024 * 1024);
    let data = store.context().unwrap();
    data.validate().unwrap();
    assert_eq!(data.runs.len(), 1);
}

#[test]
fn configured_backups_keep_their_own_arguments_and_order_after_restart() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.sqlite");
    let mut original = config(dir.path());
    let (store, _) = ConfigStore::open(&path, Some(&original)).unwrap();
    for name in ["backup-b", "backup-a"] {
        let mut agent = original.acp.clone().unwrap();
        agent.agent_id = name.into();
        agent.args = vec!["two words".into(), name.into()];
        original.acp_fallbacks.push(agent);
    }
    store.save(&original).unwrap();
    let (_, restored) = ConfigStore::open(&path, None).unwrap();
    assert_eq!(
        serde_json::to_value(restored).unwrap(),
        serde_json::to_value(&original).unwrap()
    );
    original.acp_fallbacks[0].agent_id = original.acp.as_ref().unwrap().agent_id.clone();
    assert_eq!(
        store.save(&original).unwrap_err().field.as_deref(),
        Some("acp_fallbacks[0].agent_id")
    );
    original.acp = None;
    assert!(store.save(&original).is_err());
}

#[test]
fn v7_preserves_main_messages_and_queue_while_clearing_agent_records() {
    use furica_executor::conversation::{
        MessageCategory, MessageContent, MessageRole, MessageSource,
    };
    use furica_executor::text_model::ModelMessage;
    use rusqlite::params;
    use uuid::Uuid;

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("v7.sqlite");
    ConfigStore::open(&path, Some(&config(dir.path()))).unwrap();
    let db = rusqlite::Connection::open(&path).unwrap();
    db.execute_batch("DROP TABLE messages; DROP TABLE runs; DROP TABLE tool_calls;
        ALTER TABLE host_configuration RENAME COLUMN max_agent_connections TO max_acp_sessions;
        PRAGMA user_version=7;

        CREATE TABLE task_runs(task_id TEXT PRIMARY KEY,session_id TEXT,purpose TEXT,state TEXT,result TEXT,error TEXT);").unwrap();
    for table in [
        "sessions",
        "messages",
        "acp_sessions",
        "runs",
        "questions",
        "tool_calls",
    ] {
        db.execute_batch(&format!("CREATE TABLE {table}(id TEXT PRIMARY KEY,session_id TEXT,sequence INTEGER,document TEXT)")).unwrap();
    }
    let main = "66757269-6361-4000-8000-000000000001";
    let other = Uuid::new_v4().to_string();
    let agent = Uuid::new_v4();
    let run = Uuid::new_v4();
    let mut ids = Vec::new();
    for (index, owner) in [main, other.as_str(), main].into_iter().enumerate() {
        let old_sequence = if index == 2 { 2 } else { 1 };
        let mut message = test_message(old_sequence);
        message.role = MessageRole::User;
        message.source = MessageSource::UserText;
        message.content = MessageContent::Model(ModelMessage::User("same topic".into()));
        message.category = MessageCategory::UserInput;
        message.tags.insert("Furica".into());
        if index == 2 {
            message.category = MessageCategory::Record;
        }
        ids.push(message.id);
        let mut document = serde_json::to_value(message).unwrap();
        document["session_id"] = json!(owner);
        document["acp_session_id"] = if index == 2 {
            document["run_id"] = json!(run);
            document["content"] = json!({"Blocks":[{"type":"text","text":"work"}]});
            json!(agent)
        } else {
            serde_json::Value::Null
        };
        db.execute(
            "INSERT INTO messages VALUES(?1,?2,?3,?4)",
            params![
                ids[index].to_string(),
                owner,
                old_sequence,
                document.to_string()
            ],
        )
        .unwrap();
    }
    db.execute(
        "INSERT INTO main_inputs VALUES(?1,'waiting')",
        [ids[0].to_string()],
    )
    .unwrap();
    let record = json!({"id":run,"session_id":main,"acp_session_id":agent,"input_message_id":ids[2],
        "request_key":"old:call","state":"completed","summary":"done","created_at_ms":1,"updated_at_ms":1});
    db.execute(
        "INSERT INTO runs VALUES(?1,?2,0,?3)",
        params![run.to_string(), main, record.to_string()],
    )
    .unwrap();

    db.execute(
        "INSERT INTO acp_sessions VALUES(?1,?2,0,?3)",
        params![
            agent.to_string(),
            main,
            json!({"workspace":dir.path(),"agent_id":"worker","remote_session_id":"expired"})
                .to_string()
        ],
    )
    .unwrap();
    ConfigStore::open(&path, None).unwrap();
    ConfigStore::open(&path, None).unwrap();
    let journal = JournalStore::new(&path, 1024 * 1024);
    let history = journal.context().unwrap();
    assert_eq!(
        history.messages.iter().map(|m| m.id).collect::<Vec<_>>(),
        ids[..2]
    );
    assert_eq!(
        history
            .messages
            .iter()
            .map(|m| m.sequence)
            .collect::<Vec<_>>(),
        [1, 2]
    );
    assert!(history.messages.iter().all(|m| m.tags.contains("Furica")));
    assert!(history.runs.is_empty());
    for (id, state) in [(ids[0], "waiting"), (ids[1], "consumed")] {
        assert_eq!(
            db.query_row(
                "SELECT state FROM main_inputs WHERE message_id=?1",
                [id.to_string()],
                |r| r.get::<_, String>(0)
            )
            .unwrap(),
            state
        );
    }
    assert_eq!(
        db.query_row(
            "SELECT count(*) FROM sqlite_schema WHERE name IN ('sessions','acp_sessions')",
            [],
            |r| r.get::<_, u32>(0)
        )
        .unwrap(),
        0
    );
    assert_eq!(
        db.query_row(
            "SELECT count(*) FROM pragma_table_info('task_runs') WHERE name='session_id'",
            [],
            |r| r.get::<_, u32>(0)
        )
        .unwrap(),
        0
    );
}

#[test]
fn v8_clears_agent_history_and_receipts_once_while_preserving_main_input() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("v8.sqlite");
    ConfigStore::open(&path, Some(&config(dir.path()))).unwrap();
    let journal = JournalStore::new(&path, 1024 * 1024);
    journal.initialize_routing().unwrap();
    let db = rusqlite::Connection::open(&path).unwrap();
    let input = test_message(1);
    db.execute(
        "INSERT INTO messages VALUES(?1,1,?2)",
        [input.id.to_string(), serde_json::to_string(&input).unwrap()],
    )
    .unwrap();
    db.execute_batch(r#"PRAGMA user_version=8;
        CREATE TABLE questions(id TEXT PRIMARY KEY, document TEXT);
        INSERT INTO questions VALUES('q','{"kind":"private"}');
        INSERT INTO runs VALUES('r','{"summary":"private"}');
        INSERT INTO messages VALUES('agent',2,'{"run_id":"r"}');
        INSERT INTO tool_calls VALUES('tool','{"run_id":"r"}');
        INSERT INTO tool_calls VALUES('query','{"name":"get_execution_status","output":"private"}');
        INSERT INTO messages VALUES('result',3,'{"content":{"ToolResult":"query"}}');
        INSERT INTO messages VALUES('call',4,'{"content":{"Model":{"Assistant":{"content":[{"ToolCall":{"name":"prepare_run"}}]}}}}');
        INSERT INTO task_records VALUES('agent-task',1,'{"Assistant":{"content":[{"ToolCall":{"name":"prepare_run"}}]}}');
        INSERT INTO task_records VALUES('agent-task',2,'{"ToolResult":{"result":"private"}}');
        INSERT INTO task_records VALUES('main-task',1,'{"User":"preserved"}');
        INSERT INTO received_messages VALUES('s',1,'private');"#).unwrap();
    ConfigStore::open(&path, None).unwrap();
    let data = journal.context().unwrap();
    assert!(data.runs.is_empty() && data.tool_calls.is_empty());
    assert_eq!(data.messages.len(), 1);
    assert_eq!(data.messages[0].id, input.id);
    assert_eq!(
        db.query_row(
            "SELECT group_concat(task_id) FROM task_records",
            [],
            |row| row.get::<_, String>(0)
        )
        .unwrap(),
        "main-task"
    );
    assert_eq!(
        db.query_row("SELECT count(*) FROM received_messages", [], |row| row
            .get::<_, u32>(0))
            .unwrap(),
        0
    );
    assert_eq!(
        db.query_row(
            "SELECT count(*) FROM sqlite_schema WHERE name='questions'",
            [],
            |row| row.get::<_, u32>(0)
        )
        .unwrap(),
        0
    );
}

#[test]
fn only_committed_main_decisions_are_enqueued_and_replay_cannot_change_them() {
    use furica_executor::conversation::{JournalEvent, MessageCategory, MessageRoute};
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("journal.sqlite");
    ConfigStore::open(&path, Some(&config(dir.path()))).unwrap();
    let store = JournalStore::new(&path, 1024 * 1024);
    let db = rusqlite::Connection::open(&path).unwrap();
    let stream = uuid::Uuid::new_v4();
    let mut events = Vec::new();
    for (i, route) in [
        None,
        Some(MessageRoute::Ignore),
        Some(MessageRoute::Wait),
        Some(MessageRoute::Direct),
    ]
    .into_iter()
    .enumerate()
    {
        let mut m = test_message(i as u64 + 1);
        m.category = MessageCategory::Event;
        m.tags.insert("work".into());
        m.route = route;
        events.push(JournalEvent::MessageRecorded(m));
    }
    db.execute_batch("CREATE TRIGGER deny_queue BEFORE INSERT ON main_inputs BEGIN SELECT RAISE(ABORT,'injected'); END;").unwrap();
    assert!(store.receive(stream, 1, &events).is_err());
    assert!(store.context().unwrap().messages.is_empty());
    db.execute_batch("DROP TRIGGER deny_queue").unwrap();
    store.receive(stream, 1, &events).unwrap();
    let records = store.context().unwrap().messages;
    let queued = || {
        db.query_row(
            "SELECT count(*),message_id,state FROM main_inputs",
            [],
            |r| {
                Ok((
                    r.get::<_, u32>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                ))
            },
        )
        .unwrap()
    };
    assert_eq!(queued(), (1, records[3].id.to_string(), "waiting".into()));
    db.execute_batch("UPDATE main_inputs SET state='consumed'")
        .unwrap();
    store.receive(stream, 1, &events).unwrap();
    store.receive(stream, 2, &events).unwrap();
    let mut conflict = records[1].clone();
    conflict.route = Some(MessageRoute::Direct);
    assert!(
        store
            .receive(stream, 3, &[JournalEvent::MessageRecorded(conflict)])
            .is_err()
    );
    assert_eq!(queued(), (1, records[3].id.to_string(), "consumed".into()));
    assert_eq!(
        store.context().unwrap().messages[1].route,
        Some(MessageRoute::Ignore)
    );
}
