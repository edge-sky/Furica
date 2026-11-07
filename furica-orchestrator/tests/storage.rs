mod support;
use furica_orchestrator::{
    infrastructure::sqlite::ConfigStore, infrastructure::sqlite::SessionStore,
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
        4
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
    db.execute_batch("PRAGMA user_version=5;").unwrap();
    assert_eq!(
        ConfigStore::open(&path, None).err().unwrap().code,
        "unsupported_database"
    );
}

#[test]
fn configuration_rejects_unknown_fields_nonloopback_and_inapplicable_protocol_options() {
    let dir = tempfile::tempdir().unwrap();
    let c = config(dir.path());
    let mut invalid = c.clone();
    invalid.http.listen = "0.0.0.0:1234".parse().unwrap();
    assert!(invalid.validate().is_err());
    invalid = c.clone();
    invalid.http.allowed_origins = vec!["*".into()];
    assert!(invalid.validate().is_err());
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
    let (store, _) = ConfigStore::open(&path, Some(&original)).unwrap();
    let db = rusqlite::Connection::open(&path).unwrap();
    db.execute(
        "INSERT INTO host_configuration(key,value) VALUES('instructions',?1)",
        ["\"old database prompt\""],
    )
    .unwrap();
    assert!(
        serde_json::to_value(store.read().unwrap())
            .unwrap()
            .get("instructions")
            .is_none()
    );
    let (_, restored) = ConfigStore::open(&path, None).unwrap();
    assert_eq!(restored.workspace, original.workspace);
    assert_eq!(
        db.query_row(
            "SELECT value FROM host_configuration WHERE key='instructions'",
            [],
            |r| r.get::<_, String>(0)
        )
        .unwrap(),
        "\"old database prompt\""
    );
    store.save(&restored).unwrap();
    assert_eq!(
        db.query_row(
            "SELECT count(*) FROM host_configuration WHERE key='instructions'",
            [],
            |r| r.get::<_, u32>(0)
        )
        .unwrap(),
        0
    );
    let mut obsolete = serde_json::to_value(original).unwrap();
    obsolete["instructions"] = json!("old database prompt");
    assert!(
        serde_json::from_value::<furica_orchestrator::configuration::application::OrchestratorConfig>(obsolete)
            .is_err()
    );
}

#[test]
fn retired_runtime_limits_are_ignored_on_saved_reads_without_mutating_configuration() {
    for legacy_without_model in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.sqlite");
        let mut original = config(dir.path());
        if legacy_without_model {
            original.models = Default::default();
        }
        let (store, _) = ConfigStore::open(&path, Some(&original)).unwrap();
        let db = rusqlite::Connection::open(&path).unwrap();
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
        let before = snapshot();
        let (_, reopened) = ConfigStore::open(&path, None).unwrap();
        assert_eq!(
            serde_json::to_value(&reopened).unwrap(),
            serde_json::to_value(&original).unwrap()
        );
        assert_eq!(
            serde_json::to_value(store.read().unwrap()).unwrap(),
            serde_json::to_value(&original).unwrap()
        );
        assert_eq!(
            snapshot(),
            before,
            "reading old fields must not rewrite the saved configuration"
        );
        // Compatibility is limited to saved reads: new writes still reject retired
        // fields, and an unrelated unknown saved field must not be silently ignored.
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
        assert!(store.read().is_err());
    }
}

#[test]
fn configuration_fields_use_defaults_only_when_missing() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.sqlite");
    let (store, _) = ConfigStore::open(&path, Some(&config(dir.path()))).unwrap();
    let db = rusqlite::Connection::open(&path).unwrap();
    db.execute(
        "DELETE FROM host_configuration WHERE key = 'http.listen' OR key LIKE 'limits.%'",
        [],
    )
    .unwrap();
    db.execute("UPDATE host_configuration SET value=json_remove(value,'$[0].connect_timeout_ms') WHERE key='models.providers'", []).unwrap();
    let loaded = store.read().unwrap();
    assert_eq!(loaded.http.listen.to_string(), "127.0.0.1:8765");
    assert_eq!(loaded.limits.channel_capacity, 128);
    assert_eq!(
        serde_json::to_value(&loaded).unwrap()["models"]["providers"][0]["connect_timeout_ms"],
        10000
    );
    assert_eq!(
        db.query_row(
            "SELECT count(*) FROM host_configuration WHERE key LIKE 'limits.%'",
            [],
            |r| r.get::<_, u32>(0)
        )
        .unwrap(),
        0
    );
    db.execute(
        "INSERT INTO host_configuration(key,value) VALUES('limits.channel_capacity','0')",
        [],
    )
    .unwrap();
    assert!(store.read().is_err());
    db.execute(
        "UPDATE host_configuration SET value='\"invalid\"' WHERE key='limits.channel_capacity'",
        [],
    )
    .unwrap();
    assert!(store.read().is_err());
    db.execute(
        "DELETE FROM host_configuration WHERE key IN ('limits.channel_capacity','models.providers')",
        [],
    )
    .unwrap();
    assert!(store.read().is_err());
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

#[test]
fn messages_are_transactional_idempotent_and_ordered() {
    use furica_executor::sessions::{Session, SessionEvent};
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("data.sqlite");
    ConfigStore::open(&path, Some(&config(dir.path()))).unwrap();
    let store = SessionStore::new(&path, 64 * 1024 * 1024);
    let db = rusqlite::Connection::open(&path).unwrap();
    let stream = uuid::Uuid::new_v4();
    let mut session = Session::new();
    let first = vec![SessionEvent::SessionChanged(session.clone())];
    assert!(store.receive(stream, 2, &first).is_err());
    store.receive(stream, 1, &first).unwrap();
    store.receive(stream, 1, &first).unwrap();
    session.name = "new name".into();
    let second = vec![SessionEvent::SessionChanged(session.clone())];
    assert!(store.receive(stream, 1, &second).is_err());
    db.execute_batch("CREATE TRIGGER fail_receipt BEFORE UPDATE ON received_messages BEGIN SELECT RAISE(ABORT,'injected'); END;").unwrap();
    assert!(store.receive(stream, 2, &second).is_err());
    assert_eq!(store.session(session.id).unwrap().name, "新会话");
    db.execute_batch("DROP TRIGGER fail_receipt;").unwrap();
    store.receive(stream, 2, &second).unwrap();
    assert_eq!(store.session(session.id).unwrap().name, "new name");
    assert_eq!(store.page(None, "sessions", 0, 1).unwrap()["total"], 1);
    assert!(SessionStore::new(&path, 1).context(session.id).is_err());
    assert!(store.receive(stream, 1, &first).is_err());
}

#[test]
fn pagination_and_context_are_scoped_to_the_requested_conversation() {
    use furica_executor::sessions::{
        Message, MessageContent, MessageRole, MessageSource, MessageState, SessionEvent,
    };
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("data.sqlite");
    ConfigStore::open(&path, Some(&config(dir.path()))).unwrap();
    let store = SessionStore::new(&path, 64 * 1024 * 1024);
    let first = store.create_session().unwrap();
    let other = store.create_session().unwrap();
    let messages: Vec<_> = (1..=3)
        .map(|sequence| {
            SessionEvent::MessageRecorded(Message {
                id: uuid::Uuid::new_v4(),
                session_id: first.id,
                acp_session_id: None,
                run_id: None,
                source_message_id: None,
                sequence,
                role: MessageRole::System,
                source: MessageSource::System,
                content: MessageContent::System(format!("message {sequence}")),
                state: MessageState::Complete,
                created_at_ms: 1,
                updated_at_ms: 1,
            })
        })
        .collect();
    store.receive(uuid::Uuid::new_v4(), 1, &messages).unwrap();
    let page = store.page(Some(first.id), "messages", 1, 1).unwrap();
    assert_eq!(page["total"], 3);
    assert_eq!(page["items"][0]["sequence"], 2);
    assert_eq!(
        store.page(Some(other.id), "messages", 0, 50).unwrap()["total"],
        0
    );
    let db = rusqlite::Connection::open(&path).unwrap();
    db.execute(
        "UPDATE sessions SET document='broken' WHERE id=?1",
        [other.id.to_string()],
    )
    .unwrap();
    assert_eq!(store.context(first.id).unwrap().messages.len(), 3);
    assert!(store.context(other.id).is_err());
    assert_eq!(
        store.page(Some(first.id), "messages", 0, 50).unwrap()["total"],
        3
    );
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
    let session = seed_session(dir.path());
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
    let data = SessionStore::new(dir.path().join("configuration.sqlite3"), 64 * 1024 * 1024)
        .context(session.id)
        .unwrap();
    data.validate().unwrap();
    assert_eq!(data.runs.len(), 1);
}
