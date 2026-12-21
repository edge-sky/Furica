mod support;
use furica_executor::{conversation::MessageCategory, text_model::ModelMessage};
use furica_orchestrator::{
    Components, Orchestrator,
    infrastructure::sqlite::{ConfigStore, JournalStore},
};
use std::sync::Arc;
use support::*;

async fn orchestrator(dir: &std::path::Path, model: Arc<Model>) -> Arc<Orchestrator> {
    let config = config(dir);
    let path = dir.join("configuration.sqlite3");
    ConfigStore::open(&path, Some(&config)).unwrap();
    Orchestrator::new(
        Components::new(
            config,
            Some("business".into()),
            Some(model),
            None,
            None,
            vec![],
        ),
        path,
    )
    .await
    .unwrap()
}
#[tokio::test]
async fn result_inherits_input_tags_and_receives_secondary_tags() {
    let dir = tempfile::tempdir().unwrap();
    let model = Arc::new(Model::default());
    model.script.lock().unwrap().extend([
        answer(r#"{"tags":["sql","memory","sql"],"action":"ignore"}"#),
        answer("reply"),
        answer(r#"{"tags":["index"],"action":"main"}"#),
    ]);
    let host = orchestrator(dir.path(), model.clone()).await;
    host.input("first".into()).await.unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(3), async {
        loop {
            let data = host.query().await.unwrap();
            if let Some(result) = data.messages.iter().find(|m| {
                m.category == MessageCategory::ExecutionResult && m.tags.contains("index")
            }) {
                assert_eq!(
                    result.tags.iter().map(String::as_str).collect::<Vec<_>>(),
                    ["index", "memory", "sql"]
                );
                let input = data
                    .messages
                    .iter()
                    .find(|m| m.category == MessageCategory::UserInput)
                    .unwrap();
                assert_eq!(
                    input.route,
                    Some(furica_executor::conversation::MessageRoute::Direct)
                );
                assert!(result.route.is_none());
                assert_eq!(input.tags.len(), 2);
                assert!(!input.tags.contains("index"));
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert_eq!(model.calls.lock().unwrap().len(), 3);
    let tasks = host.task_page(0, 10).await.unwrap();
    assert_eq!(
        tasks
            .as_array()
            .unwrap()
            .iter()
            .filter(|t| t["purpose"] == "route")
            .count(),
        2
    );
    assert_eq!(
        tasks
            .as_array()
            .unwrap()
            .iter()
            .filter(|t| t["purpose"] == "reply")
            .count(),
        1
    );
    host.shutdown().await.unwrap();
}

#[tokio::test]
async fn audio_is_recognized_as_a_executor_task_and_capture_continues_during_playback() {
    use furica_executor::{conversation::MessageSource, tasks::TaskState};
    use std::time::Duration;
    let dir = tempfile::tempdir().unwrap();
    let mut config = config(dir.path());
    config.speech = Some(
        furica_orchestrator::configuration::application::SpeechConfig {
            stt: None,
            tts: None,
            vad: Default::default(),
        },
    );
    struct Capture(std::sync::Mutex<Vec<Vec<i16>>>);
    #[async_trait::async_trait]
    impl furica_executor::stt::Stt for Capture {
        async fn transcribe(
            &self,
            utterance: furica_executor::stt::Utterance,
            _: tokio_util::sync::CancellationToken,
        ) -> furica_executor::Result<String> {
            let mut captured = self.0.lock().unwrap();
            captured.push(
                utterance
                    .frames
                    .into_iter()
                    .flat_map(|frame| frame.samples)
                    .collect(),
            );
            Ok(if captured.len() == 1 {
                "呃……额。"
            } else {
                "呃，recognized speech"
            }
            .into())
        }
    }
    let capture = Arc::new(Capture(std::sync::Mutex::new(Vec::new())));
    let model = Arc::new(Model::default());
    model.script.lock().unwrap().extend([
        answer(r#"{"tags":["voice"],"action":"ignore"}"#),
        tool(
            "speak",
            "speech-call",
            serde_json::json!({"text":"audible reply"}),
        ),
        answer("display reply"),
        answer(r#"{"tags":["voice"]}"#),
    ]);
    let path = dir.path().join("configuration.sqlite3");
    ConfigStore::open(&path, Some(&config)).unwrap();
    let orchestrator = Orchestrator::new(
        Components::new(
            config,
            Some("business".into()),
            Some(model.clone()),
            Some(capture.clone()),
            Some(Arc::new(Speech)),
            vec![],
        ),
        path,
    )
    .await
    .unwrap();
    let lease = orchestrator.open_voice_input("test".into()).await.unwrap();
    assert!(lease.get("session_id").is_none());
    let id = serde_json::from_value(lease["channel_id"].clone()).unwrap();
    let token = lease["voice_token"].as_str().unwrap();
    let (mut audio, _, _) = orchestrator.take_audio(id, token).await.unwrap();
    let wav = include_bytes!("../../furica-local/tests/fixtures/sensevoice-zh.wav");
    let start = wav.windows(4).position(|bytes| bytes == b"data").unwrap() + 8;
    let mut pcm = vec![0i16; 16000];
    pcm.extend(
        wav[start..]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|s| i16::from_le_bytes([s[0], s[1]])),
    );
    pcm.extend(vec![0; 16000]);
    let mut sequence = 0;
    // A filler-only recognition must never consume the router script or create
    // a user message; the following real request is still handled normally.
    for _ in 0..2 {
        for batch in pcm.chunks(1600) {
            orchestrator
                .upload(
                    id,
                    token,
                    sequence,
                    batch.iter().flat_map(|s| s.to_le_bytes()).collect(),
                )
                .await
                .unwrap();
            sequence += 1;
            tokio::task::yield_now().await;
        }
    }
    let chunk = tokio::time::timeout(Duration::from_secs(3), audio.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(model.calls.lock().unwrap()[1].messages.last(),
        Some(ModelMessage::User(s)) if input_text(s) == "recognized speech"));
    let recognized = capture.0.lock().unwrap()[0].clone();
    assert!(recognized.len() > 512);
    assert!(
        pcm.windows(recognized.len())
            .any(|window| window == recognized)
    );
    let task = uuid::Uuid::parse_str(&chunk.position.item_id).unwrap();
    assert_eq!(orchestrator.task(task).unwrap().state, TaskState::Running);
    // Capture remains live while the independent speech task awaits real playback.
    orchestrator
        .upload(id, token, sequence, vec![0; 3200])
        .await
        .unwrap();
    orchestrator
        .playback(id, token, chunk.generation, chunk.position)
        .await
        .unwrap();
    until(|| orchestrator.task(task).unwrap().state == TaskState::Completed).await;
    orchestrator.flush().await.unwrap();
    let store = JournalStore::new(dir.path().join("configuration.sqlite3"), 64 * 1024 * 1024);
    assert!(
        store
            .context()
            .unwrap()
            .messages
            .iter()
            .any(|m| matches!(m.source, MessageSource::UserVoice { .. }))
    );
    assert!(store.context().unwrap().messages.iter().any(|m| {
        matches!(&m.content, furica_executor::conversation::MessageContent::Model(ModelMessage::User(text)) if text == "recognized speech")
    }));
    assert_eq!(
        store
            .context()
            .unwrap()
            .messages
            .iter()
            .filter(|m| matches!(
                &m.content,
                furica_executor::conversation::MessageContent::Model(ModelMessage::User(_))
            ))
            .count(),
        1
    );
    assert!(
        orchestrator
            .task_page(0, 50)
            .await
            .unwrap()
            .as_array()
            .unwrap()
            .iter()
            .any(|t| t["purpose"] == "recognition")
    );
    orchestrator.close_voice(id, token).await.unwrap();
    orchestrator.shutdown().await.unwrap();
    // Finished task records remain queryable independently of the in-memory scheduler.
    assert_eq!(store.task(task).unwrap().state, TaskState::Completed);
}

#[tokio::test]
async fn invalid_tags_leave_input_visible_and_do_not_start_main() {
    let dir = tempfile::tempdir().unwrap();
    let model = Arc::new(Model::default());
    model
        .script
        .lock()
        .unwrap()
        .push_back(answer(r#"{"tags":[" "]}"#));
    let host = orchestrator(dir.path(), model).await;
    assert_eq!(
        host.input("request".into()).await.unwrap_err().code,
        "invalid_tags"
    );
    assert!(host.health().await["primary_task_id"].is_null());
    assert!(host.query().await.unwrap().messages[0].tags.is_empty());
    host.shutdown().await.unwrap();
}

#[tokio::test]
async fn tag_template_edits_apply_at_the_next_input() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("router-prompts.toml");
    std::fs::write(
        &path,
        "tag = 'Assign topic tags in {{language}} within {{workspace}}'",
    )
    .unwrap();
    let model = Arc::new(Model::default());
    let host = orchestrator(dir.path(), model.clone()).await;
    host.input("literal {{workspace}}".into()).await.unwrap();
    until(|| model.calls.lock().unwrap().len() == 3).await;
    let first = model.calls.lock().unwrap()[0].clone();
    assert!(
        first
            .instructions
            .unwrap()
            .contains(dir.path().to_str().unwrap())
    );
    assert!(
        matches!(first.messages.last(),Some(ModelMessage::ExecutionContext(v)) if input_text(v["target"]["User"].as_str().unwrap())=="literal {{workspace}}")
    );
    std::fs::write(&path, "tag = '{{unknown}}'").unwrap();
    assert_eq!(
        host.input("bad prompt".into()).await.unwrap_err().code,
        "invalid_prompt"
    );
    host.shutdown().await.unwrap();
}

#[tokio::test]
async fn tag_reply_and_recall_keep_the_original_input_time() {
    let dir = tempfile::tempdir().unwrap();
    let model = Arc::new(Model::default());
    let host = orchestrator(dir.path(), model.clone()).await;
    host.input("first".into()).await.unwrap();
    until(|| model.calls.lock().unwrap().len() == 3).await;
    let original = host.query().await.unwrap().messages[0].created_at_ms;
    host.input("second".into()).await.unwrap();
    until(|| model.calls.lock().unwrap().len() == 6).await;
    let calls = model.calls.lock().unwrap().clone();
    let ModelMessage::User(first) = &calls[1].messages[0] else {
        panic!("missing user input");
    };
    let (local, text) = timed_input(first);
    assert_eq!(text, "first");
    assert_eq!(local.timestamp().as_millisecond() as u64, original);
    assert!(
        matches!(&calls[0].messages[0], ModelMessage::ExecutionContext(v)
        if v["target"]["User"] == first.as_str())
    );
    assert_eq!(calls[4].messages[0], calls[1].messages[0]);
    host.shutdown().await.unwrap();
}

#[tokio::test]
async fn tag_task_reads_only_the_ten_messages_before_its_target() {
    let dir = tempfile::tempdir().unwrap();
    let model = Arc::new(Model::default());
    let host = orchestrator(dir.path(), model.clone()).await;
    for n in 0..7 {
        host.input(format!("input {n}")).await.unwrap();
        until(|| model.calls.lock().unwrap().len() >= (n + 1) * 3).await;
    }
    let calls = model.calls.lock().unwrap().clone();
    let target = &calls[18].messages;
    assert_eq!(target.len(), 11);
    assert!(
        matches!(&target[0],ModelMessage::ExecutionContext(v) if input_text(v["history"]["User"].as_str().unwrap())=="input 1")
    );
    assert!(
        matches!(target.last(),Some(ModelMessage::ExecutionContext(v)) if input_text(v["target"]["User"].as_str().unwrap())=="input 6")
    );
    host.shutdown().await.unwrap();
}

#[tokio::test]
async fn failed_result_tag_task_preserves_inherited_retrievable_memory() {
    let dir = tempfile::tempdir().unwrap();
    let model = Arc::new(Model::default());
    model.script.lock().unwrap().extend([
        answer(r#"{"tags":["sqlite"]}"#),
        answer("saved answer"),
        answer(r#"{"tags":[]}"#),
    ]);
    let host = orchestrator(dir.path(), model.clone()).await;
    let mut events = host.subscribe();
    host.input("save".into()).await.unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(3), async {
        while events.recv().await.unwrap()["kind"] != "maintenance_failed" {}
    })
    .await
    .unwrap();
    model
        .script
        .lock()
        .unwrap()
        .extend([answer(r#"{"tags":["sqlite"]}"#), answer("read answer")]);
    host.input("read".into()).await.unwrap();
    until(|| model.calls.lock().unwrap().len() >= 5).await;
    assert!(
        model.calls.lock().unwrap()[4]
            .messages
            .iter()
            .any(|m| matches!(m,ModelMessage::Assistant(a) if a.text()=="saved answer"))
    );
    host.shutdown().await.unwrap();
}
