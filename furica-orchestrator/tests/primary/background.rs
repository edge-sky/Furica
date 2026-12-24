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

#[tokio::test]
async fn background_tasks_projection_tracks_running_subtasks_beyond_first_history_page() {
    let dir = tempfile::tempdir().unwrap();
    let (host, _, mut turns) = fixture(dir.path(), false, 128).await;
    let mut events = host.subscribe();

    assert_eq!(host.background_tasks().await.unwrap(), json!([]));

    // Foreground Main + Route must never appear as background tasks.
    host.input("start background work".into()).await.unwrap();
    let parent_id = primary(&host).await;
    let first = next(&mut turns).await;
    assert_eq!(host.background_tasks().await.unwrap(), json!([]));

    // Submit one titled subtask and one untitled subtask (raw prompt must NOT become title).
    first.send(vec![
        ModelEvent::ToolStart {
            index: 0,
            call_id: "c1".into(),
            name: "create_subtask".into(),
        },
        ModelEvent::ToolArgumentsDelta {
            index: 0,
            json: json!({
                "prompt": "SECRET_RAW_PROMPT_SHOULD_NEVER_SHOW_1",
                "title": "整理今天的会议纪要"
            })
            .to_string(),
        },
        ModelEvent::ContentEnd { index: 0 },
        ModelEvent::ToolStart {
            index: 1,
            call_id: "c2".into(),
            name: "create_subtask".into(),
        },
        ModelEvent::ToolArgumentsDelta {
            index: 1,
            json: json!({
                "prompt": "SECRET_RAW_PROMPT_SHOULD_NEVER_SHOW_2"
            })
            .to_string(),
        },
        ModelEvent::ContentEnd { index: 1 },
        ModelEvent::Finished {
            reason: FinishReason::ToolCalls,
            usage: None,
            continuation: None,
        },
    ]);

    let mut sub_turns = Vec::new();
    let mut parent_follow = None;
    for _ in 0..3 {
        let turn = next(&mut turns).await;
        if turn
            .request
            .instructions
            .as_deref()
            .is_some_and(|i| i.contains("background subtask"))
        {
            sub_turns.push(turn);
        } else {
            parent_follow = Some(turn);
        }
    }
    parent_follow.unwrap().answer("已派发后台任务");
    terminal(&host, parent_id).await;

    event(&mut events, "background_tasks_changed").await;
    let running = host.background_tasks().await.unwrap();
    assert_eq!(
        running,
        json!([
            {"title": "整理今天的会议纪要"},
            {"title": "后台子任务"}
        ])
    );
    let serialized = running.to_string();
    assert!(!serialized.contains("SECRET_RAW_PROMPT"));
    assert!(!serialized.contains("task_id"));

    // Push >50 newer tasks into task_runs so the running subtasks fall off history page 1.
    // Also verify memory_review coprocessing appears as a background task while running.
    let mut saw_memory_review = false;
    for index in 0..26 {
        host.input(format!("foreground turn {index}")).await.unwrap();
        let task = primary(&host).await;
        loop {
            let turn = next(&mut turns).await;
            if turn.request.instructions.as_deref() == Some("business") {
                turn.answer("reply");
                break;
            }
            let live = host.background_tasks().await.unwrap();
            if live
                .as_array()
                .unwrap()
                .iter()
                .any(|item| item["title"] == "整理长期记忆")
            {
                saw_memory_review = true;
            }
            turn.answer(r#"{"memories":[],"skills":[]}"#);
        }
        terminal(&host, task).await;
    }
    // Drain any final triggered coprocessing turn before asserting only the two subtasks remain.
    tokio::time::sleep(Duration::from_millis(50)).await;
    while let Ok(turn) = turns.try_recv() {
        if turn.request.instructions.as_deref() != Some("business") {
            let live = host.background_tasks().await.unwrap();
            if live
                .as_array()
                .unwrap()
                .iter()
                .any(|item| item["title"] == "整理长期记忆")
            {
                saw_memory_review = true;
            }
            turn.answer(r#"{"memories":[],"skills":[]}"#);
        }
    }
    assert!(saw_memory_review, "memory_review coprocessing should appear in background_tasks while running");
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if host.background_tasks().await.unwrap()
                == json!([
                    {"title": "整理今天的会议纪要"},
                    {"title": "后台子任务"}
                ])
            {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    let page1 = host.task_page(0, 50).await.unwrap();
    assert_eq!(page1.as_array().unwrap().len(), 50);
    assert!(
        !page1
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["purpose"] == "subtask"),
        "subtasks should be older than history page 1"
    );

    // Finish both subtasks and verify they disappear immediately and emit background_tasks_changed.
    let mut events = host.subscribe();
    for sub in sub_turns {
        sub.answer("subtask done");
    }
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if host.background_tasks().await.unwrap() == json!([]) {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    event(&mut events, "background_tasks_changed").await;
    host.shutdown().await.unwrap();
}
