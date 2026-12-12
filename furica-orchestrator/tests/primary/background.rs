use super::*;
use furica_executor::conversation::{MessageCategory, MessageRoute};
use furica_orchestrator::facade::application::projection::message_view;

async fn detached(
    dir: &std::path::Path,
    decision: Value,
) -> (
    Arc<Orchestrator>,
    Arc<Controlled>,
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
    (host, model, child, events)
}

#[tokio::test]
async fn background_output_and_ignore_are_durable_and_never_enter_main() {
    for action in [MessageRoute::Output, MessageRoute::Ignore] {
        let dir = tempfile::tempdir().unwrap();
        let (host, model, child, mut events) =
            detached(dir.path(), json!({"tags":["public"],"action":action})).await;
        child.answer("original public result");
        let message = tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                let data = host.query().await.unwrap();
                if let Some(m) = data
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
        .unwrap();
        assert_eq!(message.route, Some(action));
        let visible = action == MessageRoute::Output;
        let page = host
            .page(Some("public".into()), "messages".into(), 0, 10)
            .await
            .unwrap();
        assert_eq!(page["total"], u64::from(visible));
        if visible {
            let projected = message_view(&message);
            assert_eq!(
                projected["content"],
                json!({"kind":"system","text":"original public result"})
            );
            let delivered = event(&mut events, "transcript").await;
            assert_eq!(delivered["text"], projected["content"]["text"]);
            assert_eq!(delivered["message_id"], projected["id"]);
        }
        host.shutdown().await.unwrap();
        while let Ok(e) = events.try_recv() {
            assert_ne!(e["kind"], "subtask_completed");
            assert_ne!(e["kind"], "transcript");
        }
        {
            let calls = model.calls.lock().unwrap();
            assert_eq!(
                calls
                    .iter()
                    .filter(|c| c.instructions.as_deref().unwrap().contains("one action"))
                    .count(),
                1
            );
            assert_eq!(
                calls
                    .iter()
                    .filter(|c| c.instructions.as_deref() == Some("business"))
                    .count(),
                2
            );
        }
        drop(host);
        let (restored, _, _) = fixture(dir.path(), false, 128).await;
        assert!(restored.health().await["primary_task_id"].is_null());
        let data = restored.query().await.unwrap();
        assert_eq!(
            data.messages
                .iter()
                .filter(|m| m.id == message.id && m.route == Some(action))
                .count(),
            1
        );
        assert_eq!(
            restored
                .page(Some("public".into()), "messages".into(), 0, 10)
                .await
                .unwrap()["total"],
            u64::from(visible)
        );
        restored.shutdown().await.unwrap();
    }
}

#[tokio::test]
async fn invalid_background_decisions_fail_without_silently_ignoring_or_admitting() {
    for (response, code) in [
        (json!({"tags":["tag"]}), "invalid_route"),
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
    let (host, _, child, mut events) =
        detached(dir.path(), json!({"tags":["failed"],"action":"output"})).await;
    drop(child);
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            let e = events.recv().await.unwrap();
            assert_ne!(e["kind"], "error");
            if e["kind"] == "transcript" {
                assert_eq!(e["text"], "后台任务执行失败。");
                break;
            }
        }
    })
    .await
    .unwrap();
    host.shutdown().await.unwrap();
    let data = host.query().await.unwrap();
    let records: Vec<_> = data
        .messages
        .iter()
        .filter(|m| m.category == MessageCategory::Event)
        .collect();
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].route, Some(MessageRoute::Output));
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
