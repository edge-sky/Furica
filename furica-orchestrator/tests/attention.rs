mod support;

use async_trait::async_trait;
use furica_executor::{
    tasks::TaskState,
    text_model::{ModelEvent, ModelMessage, ModelRequest, ModelStream, TextModel},
};
use furica_orchestrator::{
    Components, Orchestrator, attention::ATTENTION_IDLE_DELAY, infrastructure::sqlite::ConfigStore,
    memory::REVIEW_INTERVAL_TURNS,
};
use serde_json::{Value, json};
use std::{
    path::Path,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::sync::{broadcast, mpsc};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

struct Turn {
    request: ModelRequest,
    events: mpsc::UnboundedSender<ModelEvent>,
}

impl Turn {
    fn answer(&self, text: &str) {
        for event in support::answer(text) {
            self.events.send(event).unwrap();
        }
    }
}

struct Controlled {
    calls: Mutex<Vec<ModelRequest>>,
    main_turns: mpsc::UnboundedSender<Turn>,
    attention_turns: mpsc::UnboundedSender<Turn>,
    review_turns: mpsc::UnboundedSender<Turn>,
    tag_mode: Mutex<Option<Vec<String>>>,
}

#[async_trait]
impl TextModel for Controlled {
    fn continuation_source(&self) -> &str {
        "controlled-attention"
    }

    async fn generate_stream(
        &self,
        request: ModelRequest,
        _: CancellationToken,
    ) -> furica_executor::Result<ModelStream> {
        self.calls.lock().unwrap().push(request.clone());
        let instructions = request.instructions.as_deref().unwrap_or("");
        if instructions.starts_with("Assign topic tags") {
            let tags = self
                .tag_mode
                .lock()
                .unwrap()
                .clone()
                .unwrap_or_else(|| vec!["release".into()]);
            let reply = if instructions.contains("boolean retain") {
                json!({"tags": tags, "retain": true})
            } else {
                json!({"tags": tags})
            };
            return Ok(Box::pin(futures_util::stream::iter(
                support::answer(&reply.to_string()).into_iter().map(Ok),
            )));
        }
        let (events, receiver) = mpsc::unbounded_channel();
        let target = if instructions.starts_with("Review the unprocessed conversation messages") {
            &self.attention_turns
        } else if instructions.starts_with("Review the recent user-assistant dialogue") {
            &self.review_turns
        } else {
            &self.main_turns
        };
        target
            .send(Turn { request, events })
            .map_err(|_| furica_executor::Error::Closed)?;
        Ok(Box::pin(futures_util::stream::unfold(
            receiver,
            |mut receiver| async { receiver.recv().await.map(|event| (Ok(event), receiver)) },
        )))
    }
}

struct Fixture {
    orchestrator: Arc<Orchestrator>,
    model: Arc<Controlled>,
    main_turns: mpsc::UnboundedReceiver<Turn>,
    attention_turns: mpsc::UnboundedReceiver<Turn>,
    review_turns: mpsc::UnboundedReceiver<Turn>,
}

async fn open_fixture(
    data_dir: &Path,
    workspace_dir: &Path,
    idle_delay: Duration,
    limits: Option<Value>,
) -> Fixture {
    let mut config = support::config(workspace_dir);
    config.acp = None;
    config.limits.channel_capacity = 128;
    if let Some(limits) = limits {
        config.limits = serde_json::from_value(limits).unwrap();
    }
    let path = data_dir.join("configuration.sqlite3");
    ConfigStore::open(&path, (!path.exists()).then_some(&config)).unwrap();
    let (main_tx, main_turns) = mpsc::unbounded_channel();
    let (attention_tx, attention_turns) = mpsc::unbounded_channel();
    let (review_tx, review_turns) = mpsc::unbounded_channel();
    let model = Arc::new(Controlled {
        calls: Mutex::new(Vec::new()),
        main_turns: main_tx,
        attention_turns: attention_tx,
        review_turns: review_tx,
        tag_mode: Mutex::new(None),
    });
    let components = Components::new(
        config,
        Some("business".into()),
        Some(model.clone()),
        None,
        None,
        vec![],
    )
    .with_global_skills_dir(None)
    .with_attention_idle_delay(idle_delay);
    let orchestrator = Orchestrator::new(components, path).await.unwrap();
    Fixture {
        orchestrator,
        model,
        main_turns,
        attention_turns,
        review_turns,
    }
}

async fn next(turns: &mut mpsc::UnboundedReceiver<Turn>) -> Turn {
    tokio::time::timeout(Duration::from_secs(5), turns.recv())
        .await
        .expect("timed out waiting for model turn")
        .unwrap()
}

async fn primary(orchestrator: &Orchestrator) -> Uuid {
    serde_json::from_value(orchestrator.health().await["primary_task_id"].clone()).unwrap()
}

async fn terminal(orchestrator: &Orchestrator, id: Uuid) {
    support::until(|| {
        orchestrator
            .task(id)
            .is_ok_and(|task| task.state.is_terminal())
    })
    .await;
}

async fn complete_user_turn(
    orchestrator: &Orchestrator,
    turns: &mut mpsc::UnboundedReceiver<Turn>,
    input: &str,
    reply: &str,
) -> ModelRequest {
    orchestrator.input(input.into()).await.unwrap();
    let id = primary(orchestrator).await;
    let turn = next(turns).await;
    let request = turn.request.clone();
    turn.answer(reply);
    terminal(orchestrator, id).await;
    assert_eq!(
        orchestrator.task(id).unwrap().state,
        TaskState::Completed,
        "expected completed Main turn"
    );
    request
}

async fn wait_event_kind(events: &mut broadcast::Receiver<Value>, kind: &str) {
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            match events.recv().await {
                Ok(event) if event["kind"] == kind => break,
                Ok(_) | Err(broadcast::error::RecvError::Lagged(_)) => continue,
                Err(err) => panic!("event stream closed while waiting for {kind}: {err}"),
            }
        }
    })
    .await
    .unwrap_or_else(|_| panic!("timed out waiting for event {kind}"));
}

fn ignored_events_in_request(request: &ModelRequest) -> Vec<Value> {
    request
        .messages
        .iter()
        .filter_map(|message| match message {
            ModelMessage::ExecutionContext(value) if value.get("attention_ignored").is_some() => {
                Some(value["attention_ignored"].clone())
            }
            _ => None,
        })
        .collect()
}

fn pending_injection_count(data_dir: &Path) -> i64 {
    let db = rusqlite::Connection::open(data_dir.join("configuration.sqlite3")).unwrap();
    db.query_row(
        "SELECT count(*) FROM main_inputs WHERE state = 'pending_injection'",
        [],
        |r| r.get(0),
    )
    .unwrap()
}

fn attention_cursor(data_dir: &Path) -> i64 {
    let db = rusqlite::Connection::open(data_dir.join("configuration.sqlite3")).unwrap();
    db.query_row(
        "SELECT coalesce((SELECT last_sequence FROM coprocessing_cursors WHERE kind='attention'), 0)",
        [],
        |r| r.get(0),
    )
    .unwrap()
}

#[tokio::test]
async fn silence_timer_resets_on_input_fires_once_and_skips_when_no_new_dialogue() {
    assert_eq!(ATTENTION_IDLE_DELAY, Duration::from_secs(60));
    let data_dir = tempfile::tempdir().unwrap();
    let workspace_dir = tempfile::tempdir().unwrap();
    let delay = Duration::from_millis(250);
    let mut fx = open_fixture(data_dir.path(), workspace_dir.path(), delay, None).await;
    let mut events = fx.orchestrator.subscribe();

    // No dialogue yet: sitting silent past the delay must NOT trigger attention maintenance.
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert!(fx.attention_turns.try_recv().is_err());

    // Turn 1 completes, starts idle timer.
    complete_user_turn(
        &fx.orchestrator,
        &mut fx.main_turns,
        "帮我确认发布范围，是否包含 Windows 版？",
        "好的，等你确认是否包含 Windows 版。",
    )
    .await;

    // Speak again BEFORE the silence delay expires: old timer MUST be cancelled!
    tokio::time::sleep(Duration::from_millis(120)).await;
    assert!(fx.attention_turns.try_recv().is_err());
    fx.orchestrator
        .input("顺便确认 macOS 安装包能否发布".into())
        .await
        .unwrap();
    let turn2_id = primary(&fx.orchestrator).await;
    let turn2 = next(&mut fx.main_turns).await;
    // Wait past the original Turn-1 deadline while Turn 2 is still running: MUST NOT fire!
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(fx.attention_turns.try_recv().is_err());
    turn2.answer("好的，正在等待 macOS 签名检查。");
    terminal(&fx.orchestrator, turn2_id).await;

    // After Turn 2 finishes and full silence elapses, attention maintenance fires ONCE with both turns.
    let attention = next(&mut fx.attention_turns).await;
    assert!(attention.request.tools.is_empty());
    let payload = serde_json::to_string(&attention.request.messages).unwrap();
    assert!(payload.contains("是否包含 Windows 版"));
    assert!(payload.contains("macOS 安装包能否发布"));

    attention.answer(
        &json!({
            "add": [
                {"title": "确定发布范围", "progress": "等你确认是否包含 Windows 版"},
                {"title": "确认 macOS 安装包能否发布", "progress": "等待签名检查"},
                {"title": "含密钥的事项", "progress": "使用 api_key=fixture-api-key"}
            ],
            "update": [],
            "complete": []
        })
        .to_string(),
    );

    wait_event_kind(&mut events, "attention_changed").await;
    let items = fx.orchestrator.attention_items().await.unwrap();
    let list = items.as_array().unwrap();
    assert_eq!(list.len(), 2);
    assert_eq!(list[0]["title"], "确定发布范围");
    assert_eq!(list[0]["progress"], "等你确认是否包含 Windows 版");
    assert!(Uuid::parse_str(list[0]["id"].as_str().unwrap()).is_ok());
    assert_eq!(list[1]["title"], "确认 macOS 安装包能否发布");
    assert_eq!(list[1]["progress"], "等待签名检查");
    assert!(Uuid::parse_str(list[1]["id"].as_str().unwrap()).is_ok());

    // Continuing silence must NOT trigger a second attention maintenance or wake Main.
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(fx.attention_turns.try_recv().is_err());
    assert!(fx.main_turns.try_recv().is_err());

    // Raw attention maintenance output must NOT persist into task_runs.result or task_records.
    {
        let db = rusqlite::Connection::open(data_dir.path().join("configuration.sqlite3")).unwrap();
        let (count, result): (i64, Option<String>) = db
            .query_row(
                "SELECT count(*), max(result) FROM task_runs WHERE purpose='attention_maintenance' AND state='Completed'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(count, 1);
        assert!(result.is_none());
        let records: i64 = db
            .query_row(
                "SELECT count(*) FROM task_records WHERE task_id IN (SELECT task_id FROM task_runs WHERE purpose='attention_maintenance')",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(records, 0);
        let leaked: i64 = db
            .query_row(
                "SELECT count(*) FROM task_runs WHERE coalesce(result,'') LIKE '%fixture-api-key%'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(leaked, 0);
    }

    // Restart with no new dialogue: sitting silent must skip without calling the model.
    fx.orchestrator.shutdown().await.unwrap();
    drop(fx);

    let mut fx = open_fixture(data_dir.path(), workspace_dir.path(), delay, None).await;
    let restored = fx.orchestrator.attention_items().await.unwrap();
    assert_eq!(restored, items);
    tokio::time::sleep(Duration::from_millis(450)).await;
    assert!(fx.attention_turns.try_recv().is_err());
    assert!(fx.main_turns.try_recv().is_err());

    fx.orchestrator.shutdown().await.unwrap();
}


#[tokio::test]
async fn failure_retry_validation_and_concurrent_ignore_prevent_overwriting_or_reopening() {
    let data_dir = tempfile::tempdir().unwrap();
    let workspace_dir = tempfile::tempdir().unwrap();
    let delay = Duration::from_millis(120);
    let mut fx = open_fixture(data_dir.path(), workspace_dir.path(), delay, None).await;
    let mut events = fx.orchestrator.subscribe();

    // Seed two active items via turn 1 + silence.
    complete_user_turn(
        &fx.orchestrator,
        &mut fx.main_turns,
        "准备发布版本",
        "已记录发布范围与 macOS 签名两件事。",
    )
    .await;
    let run1 = next(&mut fx.attention_turns).await;
    run1.answer(
        &json!({
            "add": [
                {"title": "确定发布范围", "progress": "等你确认是否包含 Windows 版"},
                {"title": "确认 macOS 安装包能否发布", "progress": "等待签名检查"}
            ],
            "update": [],
            "complete": []
        })
        .to_string(),
    );
    wait_event_kind(&mut events, "attention_changed").await;
    let items = fx.orchestrator.attention_items().await.unwrap();
    let item_a_id = Uuid::parse_str(items[0]["id"].as_str().unwrap()).unwrap();
    let item_b_id = Uuid::parse_str(items[1]["id"].as_str().unwrap()).unwrap();
    let cursor_after_1 = attention_cursor(data_dir.path());
    assert!(cursor_after_1 > 0);

    // Turn 2 -> attention run fails with malformed JSON: cursor MUST NOT advance.
    complete_user_turn(
        &fx.orchestrator,
        &mut fx.main_turns,
        "TURN_2_MARKER",
        "收到 TURN_2",
    )
    .await;
    let run2 = next(&mut fx.attention_turns).await;
    run2.answer("not-valid-json");
    tokio::time::sleep(Duration::from_millis(80)).await;
    assert_eq!(attention_cursor(data_dir.path()), cursor_after_1);

    // Turn 3 -> attention run fails validation (unknown UUID): cursor STILL MUST NOT advance,
    // and payload MUST include both Turn 2 and Turn 3.
    complete_user_turn(
        &fx.orchestrator,
        &mut fx.main_turns,
        "TURN_3_MARKER",
        "收到 TURN_3",
    )
    .await;
    let run3 = next(&mut fx.attention_turns).await;
    let run3_payload = serde_json::to_string(&run3.request.messages).unwrap();
    assert!(run3_payload.contains("TURN_2_MARKER"));
    assert!(run3_payload.contains("TURN_3_MARKER"));
    run3.answer(
        &json!({
            "add": [],
            "update": [{"id": Uuid::new_v4(), "progress": "hallucinated"}],
            "complete": []
        })
        .to_string(),
    );
    tokio::time::sleep(Duration::from_millis(80)).await;
    assert_eq!(attention_cursor(data_dir.path()), cursor_after_1);

    // Turn 4 -> hold run 4 in-flight while user concurrently ignores item A!
    complete_user_turn(
        &fx.orchestrator,
        &mut fx.main_turns,
        "macOS 签名正在检查中",
        "好的，持续关注。",
    )
    .await;
    let run4 = next(&mut fx.attention_turns).await;

    // Concurrent ignore takes effect immediately and is idempotent.
    fx.orchestrator.ignore_attention(item_a_id).await.unwrap();
    wait_event_kind(&mut events, "attention_changed").await;
    assert_eq!(pending_injection_count(data_dir.path()), 1);
    let after_ignore = fx.orchestrator.attention_items().await.unwrap();
    assert_eq!(after_ignore.as_array().unwrap().len(), 1);
    assert_eq!(after_ignore[0]["id"], json!(item_b_id));

    // Repeated ignore is idempotent (no second event) and unknown ID fails with not_found.
    fx.orchestrator.ignore_attention(item_a_id).await.unwrap();
    assert_eq!(pending_injection_count(data_dir.path()), 1);
    assert_eq!(
        fx.orchestrator
            .ignore_attention(Uuid::new_v4())
            .await
            .unwrap_err()
            .code,
        "not_found"
    );

    // Stale run 4 finishes with: update on ignored item A, valid update on item B,
    // duplicate add of item B, and attempted re-add of ignored item A!
    run4.answer(
        &json!({
            "add": [
                {"title": "确定发布范围", "progress": "过期结果试图重新开启"},
                {"title": "确认 macOS 安装包能否发布", "progress": "重复添加"}
            ],
            "update": [
                {"id": item_a_id, "progress": "过期结果试图覆盖忽略"},
                {"id": item_b_id, "progress": "签名检查进行中"}
            ],
            "complete": []
        })
        .to_string(),
    );
    wait_event_kind(&mut events, "attention_changed").await;
    support::until(|| attention_cursor(data_dir.path()) > cursor_after_1).await;

    let after_run4 = fx.orchestrator.attention_items().await.unwrap();
    assert_eq!(
        after_run4,
        json!([{
            "id": item_b_id,
            "title": "确认 macOS 安装包能否发布",
            "progress": "签名检查进行中"
        }])
    );

    // Turn 5: subsequent progress mentioning item A and completing item B must NOT reopen item A!
    complete_user_turn(
        &fx.orchestrator,
        &mut fx.main_turns,
        "macOS 签名检查通过，可以发布了；另外 Windows 版还在讨论",
        "太好了，macOS 签名已完成。",
    )
    .await;
    let run5 = next(&mut fx.attention_turns).await;
    let run5_payload = serde_json::to_string(&run5.request.messages).unwrap();
    assert!(run5_payload.contains("ignored_items"));
    assert!(run5_payload.contains("确定发布范围"));
    run5.answer(
        &json!({
            "add": [{"title": "确定发布范围。", "progress": "后续进展试图重开"}],
            "update": [],
            "complete": [item_b_id]
        })
        .to_string(),
    );
    wait_event_kind(&mut events, "attention_changed").await;
    assert_eq!(fx.orchestrator.attention_items().await.unwrap(), json!([]));

    // Ensure no user-facing error events were emitted for background coprocessing failures.
    while let Ok(event) = events.try_recv() {
        assert_ne!(event["kind"], "error");
    }

    fx.orchestrator.shutdown().await.unwrap();
}


#[tokio::test]
async fn ignore_stays_silent_survives_restart_injects_once_tag_independently_and_never_recalls() {
    let data_dir = tempfile::tempdir().unwrap();
    let workspace_dir = tempfile::tempdir().unwrap();
    let delay = Duration::from_millis(120);
    let mut fx = open_fixture(data_dir.path(), workspace_dir.path(), delay, None).await;
    let mut events = fx.orchestrator.subscribe();

    *fx.model.tag_mode.lock().unwrap() = Some(vec!["release".into()]);
    complete_user_turn(
        &fx.orchestrator,
        &mut fx.main_turns,
        "看看发布进度",
        "当前有发布范围和 macOS 签名两项待确认。",
    )
    .await;
    let run = next(&mut fx.attention_turns).await;
    run.answer(
        &json!({
            "add": [
                {"title": "确定发布范围", "progress": "等你确认是否包含 Windows 版"},
                {"title": "确认 macOS 安装包能否发布", "progress": "等待签名检查"}
            ],
            "update": [],
            "complete": []
        })
        .to_string(),
    );
    wait_event_kind(&mut events, "attention_changed").await;
    let items = fx.orchestrator.attention_items().await.unwrap();
    let release_scope_id = Uuid::parse_str(items[0]["id"].as_str().unwrap()).unwrap();
    let macos_sign_id = Uuid::parse_str(items[1]["id"].as_str().unwrap()).unwrap();

    // User ignores "确定发布范围" while Furica is idle.
    let calls_before_ignore = fx.model.calls.lock().unwrap().len();
    fx.orchestrator
        .ignore_attention(release_scope_id)
        .await
        .unwrap();
    wait_event_kind(&mut events, "attention_changed").await;

    // Furica stays completely silent: no Route, no Main, no extra attention maintenance.
    tokio::time::sleep(Duration::from_millis(250)).await;
    assert_eq!(fx.model.calls.lock().unwrap().len(), calls_before_ignore);
    assert!(fx.main_turns.try_recv().is_err());
    assert!(fx.attention_turns.try_recv().is_err());
    assert_eq!(pending_injection_count(data_dir.path()), 1);

    // Restart Orchestrator: pending ignore event persists and MUST NOT auto-start Main!
    fx.orchestrator.shutdown().await.unwrap();
    drop(fx);

    let mut fx = open_fixture(data_dir.path(), workspace_dir.path(), delay, None).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(fx.main_turns.try_recv().is_err());
    assert_eq!(pending_injection_count(data_dir.path()), 1);
    assert_eq!(
        fx.orchestrator.attention_items().await.unwrap(),
        json!([{
            "id": macos_sign_id,
            "title": "确认 macOS 安装包能否发布",
            "progress": "等待签名检查"
        }])
    );

    // User asks an unrelated question ("weather" tag): Main receives the ignore event ONCE
    // right before the current round's user input; Route never sees it.
    *fx.model.tag_mode.lock().unwrap() = Some(vec!["weather".into()]);
    let weather_req = complete_user_turn(
        &fx.orchestrator,
        &mut fx.main_turns,
        "今天天气怎么样？",
        "今天晴朗。",
    )
    .await;

    for call in fx.model.calls.lock().unwrap().iter() {
        if call
            .instructions
            .as_deref()
            .unwrap_or("")
            .starts_with("Assign topic tags")
        {
            assert!(ignored_events_in_request(call).is_empty());
        }
    }

    let injected = ignored_events_in_request(&weather_req);
    assert_eq!(injected.len(), 1);
    assert_eq!(injected[0]["id"], json!(release_scope_id));
    assert_eq!(injected[0]["title"], "确定发布范围");

    // Verify ordering: ignore event is immediately before the current round's user input.
    let len = weather_req.messages.len();
    assert!(len >= 2);
    assert!(matches!(
        &weather_req.messages[len - 2],
        ModelMessage::ExecutionContext(v) if v.get("attention_ignored").is_some()
    ));
    assert!(matches!(
        &weather_req.messages[len - 1],
        ModelMessage::User(text) if text.contains("今天天气怎么样？")
    ));
    assert_eq!(pending_injection_count(data_dir.path()), 0);

    // Subsequent turns (both unrelated and original "release" tag) MUST NOT re-inject or recall it.
    let weather_2 = complete_user_turn(
        &fx.orchestrator,
        &mut fx.main_turns,
        "明天呢？",
        "明天多云。",
    )
    .await;
    assert!(ignored_events_in_request(&weather_2).is_empty());

    *fx.model.tag_mode.lock().unwrap() = Some(vec!["release".into()]);
    let release_2 = complete_user_turn(
        &fx.orchestrator,
        &mut fx.main_turns,
        "macOS 签名进展如何？",
        "仍在等待签名检查。",
    )
    .await;
    assert!(ignored_events_in_request(&release_2).is_empty());
    let serialized = serde_json::to_string(&release_2.messages).unwrap();
    assert!(!serialized.contains("attention_ignored"));

    // Item B remains tracked.
    let remaining = fx.orchestrator.attention_items().await.unwrap();
    assert_eq!(remaining.as_array().unwrap().len(), 1);
    assert_eq!(remaining[0]["id"], json!(macos_sign_id));

    fx.orchestrator.shutdown().await.unwrap();
}


#[tokio::test]
async fn ignore_during_active_main_waits_for_next_main_and_consumes_only_budget_fitting_events_in_order()
 {
    let data_dir = tempfile::tempdir().unwrap();
    let workspace_dir = tempfile::tempdir().unwrap();
    let delay = Duration::from_millis(120);
    let mut fx = open_fixture(data_dir.path(), workspace_dir.path(), delay, None).await;
    let mut events = fx.orchestrator.subscribe();

    complete_user_turn(&fx.orchestrator, &mut fx.main_turns, "开始任务", "已记录。").await;
    let run = next(&mut fx.attention_turns).await;
    run.answer(
        &json!({
            "add": [
                {"title": "事项一", "progress": "进展一"},
                {"title": "事项二", "progress": "进展二"},
                {"title": "事项三", "progress": "进展三"},
                {"title": "事项四", "progress": "进展四"}
            ],
            "update": [],
            "complete": []
        })
        .to_string(),
    );
    wait_event_kind(&mut events, "attention_changed").await;
    let items = fx.orchestrator.attention_items().await.unwrap();
    let ids: Vec<Uuid> = items
        .as_array()
        .unwrap()
        .iter()
        .map(|item| Uuid::parse_str(item["id"].as_str().unwrap()).unwrap())
        .collect();

    // Start a Main turn and hold it running.
    *fx.model.tag_mode.lock().unwrap() = Some(vec!["active-turn".into()]);
    fx.orchestrator.input("正在进行的轮次".into()).await.unwrap();
    let active_id = primary(&fx.orchestrator).await;
    let active_turn = next(&mut fx.main_turns).await;

    // Ignore items 1 & 2 while Main is running: must NOT cancel Main and must NOT inject on steering!
    fx.orchestrator.ignore_attention(ids[0]).await.unwrap();
    fx.orchestrator.ignore_attention(ids[1]).await.unwrap();
    assert_eq!(
        fx.orchestrator.task(active_id).unwrap().state,
        TaskState::Running
    );

    // Steer the running Main turn with the same tag.
    fx.orchestrator.input("同轮补充信息".into()).await.unwrap();
    active_turn.answer("收到，先处理中。");
    let steered_turn = next(&mut fx.main_turns).await;
    assert!(
        ignored_events_in_request(&steered_turn.request).is_empty(),
        "ignore events must not be injected into an already running Main round"
    );
    steered_turn.answer("本轮处理完成。");
    terminal(&fx.orchestrator, active_id).await;
    assert_eq!(pending_injection_count(data_dir.path()), 2);

    // Reopen with tight max_history_messages=3 (available=2 -> target + at most 1 pending event per turn).
    fx.orchestrator.shutdown().await.unwrap();
    drop(fx);

    let mut fx = open_fixture(
        data_dir.path(),
        workspace_dir.path(),
        Duration::from_secs(60),
        Some(json!({
            "channel_capacity": 128,
            "max_history_messages": 3,
            "max_context_bytes": 65536
        })),
    )
    .await;

    // Turn A consumes ONLY Item 1; Item 2 stays pending_injection!
    *fx.model.tag_mode.lock().unwrap() = Some(vec!["budget-a".into()]);
    let req_a = complete_user_turn(&fx.orchestrator, &mut fx.main_turns, "问题 A", "答复 A").await;
    let injected_a = ignored_events_in_request(&req_a);
    assert_eq!(injected_a.len(), 1);
    assert_eq!(injected_a[0]["id"], json!(ids[0]));
    assert_eq!(injected_a[0]["title"], "事项一");
    assert_eq!(pending_injection_count(data_dir.path()), 1);

    // Turn B consumes Item 2; Item 1 is NOT repeated!
    *fx.model.tag_mode.lock().unwrap() = Some(vec!["budget-b".into()]);
    let req_b = complete_user_turn(&fx.orchestrator, &mut fx.main_turns, "问题 B", "答复 B").await;
    let injected_b = ignored_events_in_request(&req_b);
    assert_eq!(injected_b.len(), 1);
    assert_eq!(injected_b[0]["id"], json!(ids[1]));
    assert_eq!(injected_b[0]["title"], "事项二");
    assert_eq!(pending_injection_count(data_dir.path()), 0);

    // Turn C sees zero ignore events.
    *fx.model.tag_mode.lock().unwrap() = Some(vec!["budget-c".into()]);
    let req_c = complete_user_turn(&fx.orchestrator, &mut fx.main_turns, "问题 C", "答复 C").await;
    assert!(ignored_events_in_request(&req_c).is_empty());

    // Now test multiple pending events injected together in exact operation order under normal budget.
    fx.orchestrator.shutdown().await.unwrap();
    drop(fx);

    let mut fx = open_fixture(
        data_dir.path(),
        workspace_dir.path(),
        Duration::from_secs(60),
        None,
    )
    .await;
    fx.orchestrator.ignore_attention(ids[2]).await.unwrap();
    fx.orchestrator.ignore_attention(ids[3]).await.unwrap();

    *fx.model.tag_mode.lock().unwrap() = Some(vec!["order-check".into()]);
    let req_order =
        complete_user_turn(&fx.orchestrator, &mut fx.main_turns, "顺序检查", "好的").await;
    let injected_order = ignored_events_in_request(&req_order);
    assert_eq!(injected_order.len(), 2);
    assert_eq!(injected_order[0]["id"], json!(ids[2]));
    assert_eq!(injected_order[0]["title"], "事项三");
    assert_eq!(injected_order[1]["id"], json!(ids[3]));
    assert_eq!(injected_order[1]["title"], "事项四");
    assert_eq!(pending_injection_count(data_dir.path()), 0);

    fx.orchestrator.shutdown().await.unwrap();
}


#[tokio::test]
async fn coprocessing_coalesces_triggers_for_memory_and_attention_recheck_independently() {
    let data_dir = tempfile::tempdir().unwrap();
    let workspace_dir = tempfile::tempdir().unwrap();
    let delay = Duration::from_millis(120);
    let mut fx = open_fixture(data_dir.path(), workspace_dir.path(), delay, None).await;
    let mut events = fx.orchestrator.subscribe();

    // Complete 10 user turns to start MemoryReview #1 (and hold it in-flight).
    for index in 1..=REVIEW_INTERVAL_TURNS {
        complete_user_turn(
            &fx.orchestrator,
            &mut fx.main_turns,
            &format!("记忆轮次 {index}"),
            &format!("记忆回复 {index}"),
        )
        .await;
    }
    let review_1 = next(&mut fx.review_turns).await;

    // While MemoryReview #1 is still running, complete 10 more turns (11..=20).
    // Triggers must coalesce and NOT start a concurrent MemoryReview.
    for index in 11..=20 {
        complete_user_turn(
            &fx.orchestrator,
            &mut fx.main_turns,
            &format!("记忆轮次 {index}"),
            &format!("记忆回复 {index}"),
        )
        .await;
    }
    assert!(fx.review_turns.try_recv().is_err());

    // Meanwhile, AttentionMaintenance is an independent kind and can still trigger after silence!
    let attention_1 = next(&mut fx.attention_turns).await;
    // Complete turn 21 + wait silence while attention_1 is STILL in-flight -> coalesces attention recheck!
    complete_user_turn(
        &fx.orchestrator,
        &mut fx.main_turns,
        "关注轮次 21",
        "关注回复 21",
    )
    .await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(
        fx.attention_turns.try_recv().is_err(),
        "same-kind attention tasks must stay mutually exclusive"
    );

    // Finish attention_1 -> coalesced recheck runs attention_2 automatically for turn 21!
    attention_1.answer(
        &json!({
            "add": [{"title": "跟进首批任务", "progress": "已整理前 20 轮"}],
            "update": [],
            "complete": []
        })
        .to_string(),
    );
    wait_event_kind(&mut events, "attention_changed").await;

    let attention_2 = next(&mut fx.attention_turns).await;
    let att2_payload = serde_json::to_string(&attention_2.request.messages).unwrap();
    assert!(att2_payload.contains("关注轮次 21"));
    attention_2.answer(r#"{"add":[],"update":[],"complete":[]}"#);

    // Finish MemoryReview #1 -> coalesced recheck runs MemoryReview #2 automatically for turns 11..=20!
    review_1.answer(r#"{"style_preferences":["偏好一"],"pitfalls":[],"skills":[]}"#);
    let review_2 = next(&mut fx.review_turns).await;
    let rev2_payload = serde_json::to_string(&review_2.request.messages).unwrap();
    assert!(rev2_payload.contains("记忆轮次 11"));
    assert!(rev2_payload.contains("记忆轮次 20"));
    review_2.answer(r#"{"style_preferences":["偏好二"],"pitfalls":[],"skills":[]}"#);

    support::until(|| {
        rusqlite::Connection::open(data_dir.path().join("configuration.sqlite3"))
            .ok()
            .and_then(|db| {
                db.query_row(
                    "SELECT count(*) FROM memory_review_turns WHERE reviewed = 0",
                    [],
                    |r| r.get::<_, i64>(0),
                )
                .ok()
            })
            == Some(0)
    })
    .await;

    fx.orchestrator.shutdown().await.unwrap();
}


#[tokio::test]
async fn attention_batch_skips_full_page_of_unusable_messages_and_reaches_later_valid_dialogue() {
    let data_dir = tempfile::tempdir().unwrap();
    let workspace_dir = tempfile::tempdir().unwrap();
    let delay = Duration::from_millis(120);
    let fx = open_fixture(data_dir.path(), workspace_dir.path(), delay, None).await;

    // Seed 90 unusable Complete messages (45 whitespace-only user inputs + 45 tool-call-only
    // execution results) so even after SQL ToolCall filtering, more than a full page (40) of
    // unusable rows precedes the real dialogue.
    {
        let db = rusqlite::Connection::open(data_dir.path().join("configuration.sqlite3")).unwrap();
        for seq in 1..=90_i64 {
            let id = Uuid::new_v4();
            let doc = if seq % 2 == 0 {
                json!({
                    "category": "user_input",
                    "route": "direct",
                    "tags": ["noise"],
                    "id": id,
                    "source_message_id": null,
                    "sequence": seq,
                    "role": "User",
                    "source": "UserText",
                    "content": {"Model": {"User": "   \n\t  "}},
                    "state": "Complete",
                    "created_at_ms": 1000 + seq,
                    "updated_at_ms": 1000 + seq
                })
            } else {
                json!({
                    "category": "execution_result",
                    "route": null,
                    "tags": ["noise"],
                    "id": id,
                    "source_message_id": null,
                    "sequence": seq,
                    "role": "Assistant",
                    "source": {"Model": {"source": "test"}},
                    "content": {"Model": {"Assistant": {
                        "content": [{"ToolCall": {"call_id": format!("c{seq}"), "name": "list_directory", "arguments": {"path": "."}}}],
                        "continuation": null
                    }}},
                    "state": "Complete",
                    "created_at_ms": 1000 + seq,
                    "updated_at_ms": 1000 + seq
                })
            };
            db.execute(
                "INSERT INTO messages(id, sequence, document) VALUES(?1, ?2, ?3)",
                rusqlite::params![id.to_string(), seq, doc.to_string()],
            )
            .unwrap();
            if seq % 2 == 0 {
                db.execute(
                    "INSERT INTO main_inputs(message_id, state) VALUES(?1, 'consumed')",
                    [id.to_string()],
                )
                .unwrap();
            }
        }
    }

    // Reopen so Conversation picks up the latest sequence, then complete a real turn after the 90 unusable rows.
    fx.orchestrator.shutdown().await.unwrap();
    drop(fx);

    let mut fx = open_fixture(data_dir.path(), workspace_dir.path(), delay, None).await;
    let mut events = fx.orchestrator.subscribe();

    // Sitting silent over the 90 unusable messages must NOT call the model.
    tokio::time::sleep(Duration::from_millis(240)).await;
    assert!(fx.attention_turns.try_recv().is_err());

    // Complete a real dialogue turn (sequence > 90): attention maintenance MUST paginate past the
    // full page of unusable messages and reach the real dialogue.
    complete_user_turn(
        &fx.orchestrator,
        &mut fx.main_turns,
        "穿过空白和工具页后的真实目标",
        "已收到，准备跟进这个真实目标。",
    )
    .await;

    let run = next(&mut fx.attention_turns).await;
    let payload = serde_json::to_string(&run.request.messages).unwrap();
    assert!(payload.contains("穿过空白和工具页后的真实目标"));
    assert!(payload.contains("已收到，准备跟进这个真实目标"));
    run.answer(
        &json!({
            "add": [{"title": "真实目标", "progress": "已跳过无效页并识别成功"}],
            "update": [],
            "complete": []
        })
        .to_string(),
    );
    wait_event_kind(&mut events, "attention_changed").await;
    let items = fx.orchestrator.attention_items().await.unwrap();
    assert_eq!(items.as_array().unwrap().len(), 1);
    assert_eq!(items[0]["title"], "真实目标");
    assert!(attention_cursor(data_dir.path()) > 90);

    fx.orchestrator.shutdown().await.unwrap();
}

#[tokio::test]
async fn stale_attention_recheck_is_cancelled_by_new_user_input_until_next_full_silence() {
    let data_dir = tempfile::tempdir().unwrap();
    let workspace_dir = tempfile::tempdir().unwrap();
    let delay = Duration::from_millis(250);
    let mut fx = open_fixture(data_dir.path(), workspace_dir.path(), delay, None).await;

    // Turn 1 -> silence triggers attention #1 (hold in-flight).
    complete_user_turn(&fx.orchestrator, &mut fx.main_turns, "初始轮次", "初始回复").await;
    let attention_1 = next(&mut fx.attention_turns).await;

    // Turn 2 completes and sits idle past delay -> coalesces a pending recheck while attention_1 runs.
    complete_user_turn(&fx.orchestrator, &mut fx.main_turns, "中间轮次", "中间回复").await;
    tokio::time::sleep(Duration::from_millis(320)).await;
    assert!(fx.attention_turns.try_recv().is_err());

    // Turn 3 arrives BEFORE attention_1 completes -> invalidates the stale pending recheck and starts a fresh 250ms timer!
    complete_user_turn(&fx.orchestrator, &mut fx.main_turns, "最新轮次", "最新回复").await;

    // Now finish attention_1 immediately: MUST NOT trigger attention_2 prematurely before the new 250ms silence!
    attention_1.answer(r#"{"add":[],"update":[],"complete":[]}"#);
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(
        fx.attention_turns.try_recv().is_err(),
        "new activity must clear stale coalesced recheck until the new silence completes"
    );

    // After the new full silence completes, attention_2 fires ONCE and sees both Turn 2 and Turn 3.
    let attention_2 = next(&mut fx.attention_turns).await;
    let payload = serde_json::to_string(&attention_2.request.messages).unwrap();
    assert!(payload.contains("中间轮次"));
    assert!(payload.contains("最新轮次"));
    attention_2.answer(r#"{"add":[],"update":[],"complete":[]}"#);

    // Continued silence must not fire again.
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert!(fx.attention_turns.try_recv().is_err());

    fx.orchestrator.shutdown().await.unwrap();
}
