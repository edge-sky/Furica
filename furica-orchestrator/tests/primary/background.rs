use super::*;
use furica_executor::conversation::{MessageCategory, MessageRoute};

async fn detached(
    dir: &std::path::Path,
    decision: Value,
) -> (
    Arc<Orchestrator>,
    mpsc::UnboundedReceiver<Turn>,
    Turn,
    broadcast::Receiver<Value>,
) {
    let (host, model, mut turns) = fixture(dir, false, 128).await;
    *model.background.lock().unwrap() = Some(decision);
    host.input("delegate".into()).await.unwrap();
    let id = primary(&host).await;
    next(&mut turns).await.send(support::tool(
        "create_subtask",
        "child",
        json!({"prompt":"background work"}),
    ));
    let a = next(&mut turns).await;
    let b = next(&mut turns).await;
    let (child, parent) = if a
        .request
        .instructions
        .as_deref()
        .unwrap()
        .contains("background subtask")
    {
        (a, b)
    } else {
        (b, a)
    };
    parent.answer("submitted");
    terminal(&host, id).await;
    let events = host.subscribe();
    (host, turns, child, events)
}

async fn routed(host: &Orchestrator) -> furica_executor::conversation::Message {
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if let Some(m) = host
                .query()
                .await
                .unwrap()
                .messages
                .into_iter()
                .find(|m| m.category == MessageCategory::Event && m.route.is_some())
            {
                break m;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap()
}

async fn ask(
    host: &Orchestrator,
    turns: &mut mpsc::UnboundedReceiver<Turn>,
    text: &str,
) -> ModelRequest {
    host.input(text.into()).await.unwrap();
    let task = primary(host).await;
    let turn = next(turns).await;
    turn.answer("reply");
    terminal(host, task).await;
    turn.request
}

#[tokio::test]
async fn only_last_three_user_inputs_count_and_a_single_shared_tag_overrides_retain() {
    for earlier in [2, 3] {
        let dir = tempfile::tempdir().unwrap();
        let (host, mut turns, child, _) =
            detached(dir.path(), json!({"tags":["test","extra"],"retain":false})).await;
        for text in ["first A", "queued B", "queued C"]
            .into_iter()
            .take(earlier)
        {
            ask(&host, &mut turns, text).await;
        }
        child.answer("original public result");
        let message = routed(&host).await;
        if earlier == 2 {
            assert_eq!(message.route, Some(MessageRoute::Direct));
            let reply = next(&mut turns).await;
            let task = primary(&host).await;
            assert!(
                matches!(reply.request.messages.last(),Some(ModelMessage::ExecutionContext(data))
                if data["subtask_completed"]["result"]["text"]=="original public result")
            );
            reply.answer("Furica's summary");
            terminal(&host, task).await;
        } else {
            // Main replies in this fixture add "test" on every turn. They cannot trigger direct.
            assert_eq!(message.route, Some(MessageRoute::Ignore));
            assert!(message.tags.is_empty());
            assert!(
                !serde_json::to_string(&message)
                    .unwrap()
                    .contains("original public result")
            );
            assert!(turns.try_recv().is_err());
        }
        host.shutdown().await.unwrap();
    }
}

#[tokio::test]
async fn wait_survives_restart_and_only_a_matching_user_input_consumes_it() {
    for retain in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let (host, mut turns, child, mut events) =
            detached(dir.path(), json!({"tags":["A"],"retain":retain})).await;
        child.answer("original public result");
        let message = routed(&host).await;
        let route = if retain {
            MessageRoute::Wait
        } else {
            MessageRoute::Ignore
        };
        assert_eq!(message.route, Some(route));
        assert!(turns.try_recv().is_err());
        assert_eq!(
            host.page(Some("A".into()), "messages".into(), 0, 10)
                .await
                .unwrap()["total"],
            0
        );
        host.shutdown().await.unwrap();
        while let Ok(e) = events.try_recv() {
            assert_ne!(e["kind"], "subtask_completed");
            assert_ne!(e["kind"], "transcript");
        }
        drop(host);
        let (restored, model, mut turns) = fixture(dir.path(), false, 128).await;
        assert!(restored.health().await["primary_task_id"].is_null());
        let consumed = || {
            rusqlite::Connection::open(dir.path().join("configuration.sqlite3"))
                .unwrap()
                .query_row(
                    "SELECT count(*) FROM main_inputs WHERE message_id=?1 AND state='consumed'",
                    [message.id.to_string()],
                    |r| r.get::<_, usize>(0),
                )
                .unwrap()
        };
        let unrelated = ask(&restored, &mut turns, "queued C").await;
        assert!(
            !serde_json::to_string(&unrelated.messages)
                .unwrap()
                .contains("original public result")
        );
        assert_eq!(consumed(), 0);
        let related = ask(&restored, &mut turns, "first A").await;
        assert!(
            matches!(related.messages.last(), Some(ModelMessage::User(s)) if support::input_text(s)=="first A")
        );
        assert_eq!(
            serde_json::to_string(&related.messages)
                .unwrap()
                .matches("original public result")
                .count(),
            usize::from(retain)
        );
        assert_eq!(consumed(), usize::from(retain));
        let followup = ask(&restored, &mut turns, "steer A").await;
        assert_eq!(
            serde_json::to_string(&followup.messages)
                .unwrap()
                .matches("original public result")
                .count(),
            usize::from(retain)
        );
        let calls = model.calls.lock().unwrap().clone();
        // Pending and ignored bodies must not affect classification, even for the matching input.
        for request in calls.iter().take_while(
            |r| !matches!(r.messages.last(),Some(ModelMessage::User(s)) if support::input_text(s)=="first A"),
        ) {
            assert!(
                !serde_json::to_string(&request.messages)
                    .unwrap()
                    .contains("original public result")
            );
        }
        restored.shutdown().await.unwrap();
    }
}

#[tokio::test]
async fn legacy_main_and_output_remain_readable_without_replaying_the_result() {
    let dir = tempfile::tempdir().unwrap();
    let (host, _, child, _) = detached(dir.path(), json!({"tags":["A"],"retain":true})).await;
    child.answer("legacy result");
    let message = routed(&host).await;
    host.shutdown().await.unwrap();
    drop(host);
    let db = rusqlite::Connection::open(dir.path().join("configuration.sqlite3")).unwrap();
    db.execute(
        "UPDATE messages SET document=json_set(document,'$.route','main')
                WHERE json_extract(document,'$.category')='user_input'",
        [],
    )
    .unwrap();
    db.execute(
        "UPDATE messages SET document=json_set(document,'$.route','output') WHERE id=?1",
        [message.id.to_string()],
    )
    .unwrap();
    drop(db);

    let (host, _, mut turns) = fixture(dir.path(), false, 128).await;
    assert!(host.health().await["primary_task_id"].is_null());
    assert!(
        host.query()
            .await
            .unwrap()
            .messages
            .iter()
            .any(|m| m.id == message.id)
    );
    let related = ask(&host, &mut turns, "first A").await;
    assert!(
        matches!(related.messages.last(),Some(ModelMessage::User(s)) if support::input_text(s)=="first A")
    );
    assert!(
        serde_json::to_string(&related.messages)
            .unwrap()
            .contains("legacy result")
    );
    host.shutdown().await.unwrap();
}

#[tokio::test]
async fn invalid_background_decisions_fail_without_silently_ignoring_or_admitting() {
    for (response, code) in [
        (json!({"tags":["tag"]}), "invalid_route"),
        (json!({"tags":["test"],"retain":"true"}), "invalid_route"),
        (
            json!({"tags":["test"],"retain":true,"action":"output"}),
            "invalid_route",
        ),
        (json!({"tags":["tag"],"action":"execute"}), "invalid_route"),
        (
            json!({"tags":["tag"],"action":{"main":null}}),
            "invalid_route",
        ),
        (
            json!({"tags":["tag"],"action":"main","tool":"prepare_run"}),
            "invalid_route",
        ),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let (host, _, child, mut events) = detached(dir.path(), response).await;
        child.answer("data");
        assert_eq!(event(&mut events, "error").await["code"], code);
        let data = host.query().await.unwrap();
        let record = data
            .messages
            .iter()
            .find(|m| m.category == MessageCategory::Event)
            .unwrap();
        assert_eq!(record.route, None);
        assert!(data.runs.is_empty());
        assert!(host.health().await["primary_task_id"].is_null());
        host.shutdown().await.unwrap();
    }
}

#[tokio::test]
async fn failed_subtask_is_routed_once_without_leaking_a_preliminary_error() {
    let dir = tempfile::tempdir().unwrap();
    let (host, mut turns, child, mut events) =
        detached(dir.path(), json!({"tags":["test"],"retain":true})).await;
    drop(child);
    let reply = next(&mut turns).await;
    let task = primary(&host).await;
    assert!(
        matches!(reply.request.messages.last(), Some(ModelMessage::ExecutionContext(v))
        if v["subtask_completed"]["state"]=="Failed")
    );
    reply.answer("Furica reports the failure");
    terminal(&host, task).await;
    let mut replied = false;
    while let Ok(e) = events.try_recv() {
        assert_ne!(e["kind"], "error");
        if e["kind"] == "transcript" {
            assert_eq!(e["text"], "Furica reports the failure");
            replied = true;
        }
    }
    assert!(replied);
    let data = host.query().await.unwrap();
    let records: Vec<_> = data
        .messages
        .iter()
        .filter(|m| m.category == MessageCategory::Event)
        .collect();
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].route, Some(MessageRoute::Direct));
    host.shutdown().await.unwrap();
}

#[tokio::test]
async fn reading_unchanged_pages_never_triggers_a_refresh_notification() {
    let dir = tempfile::tempdir().unwrap();
    let (host, _, _) = fixture(dir.path(), false, 128).await;
    let mut events = host.subscribe();
    for _ in 0..3 {
        host.page(None, "messages".into(), 0, 5).await.unwrap();
        host.query().await.unwrap();
        host.flush().await.unwrap();
    }
    assert!(matches!(
        events.try_recv(),
        Err(broadcast::error::TryRecvError::Empty)
    ));
    host.shutdown().await.unwrap();
}
