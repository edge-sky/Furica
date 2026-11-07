mod support;
use furica_executor::{
    sessions::{MessageContent, SessionState},
    text_model::ModelMessage,
};
use furica_orchestrator::{
    Components, Orchestrator,
    infrastructure::sqlite::{ConfigStore, SessionStore},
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
async fn unbound_input_routes_and_maintains_description_without_recursive_maintenance() {
    let dir = tempfile::tempdir().unwrap();
    let model = Arc::new(Model::default());
    model.script.lock().unwrap().extend([
        answer("{\"new\":true}"),
        answer("reply"),
        answer("{\"update\":true}"),
        answer("session purpose"),
    ]);
    let orchestrator = orchestrator(dir.path(), model.clone()).await;
    orchestrator.input("first request".into()).await.unwrap();
    let store = SessionStore::new(dir.path().join("configuration.sqlite3"), 64 * 1024 * 1024);
    tokio::time::timeout(std::time::Duration::from_secs(3), async {
        loop {
            let sessions = store.routing_sessions().unwrap();
            if sessions.iter().any(|(_, d, _)| d == "session purpose") {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert_eq!(model.calls.lock().unwrap().len(), 4);
    let sessions = store.routing_sessions().unwrap();
    assert_eq!(sessions.len(), 1);
    let data = store.context(sessions[0].0.id).unwrap();
    assert!(data.messages.iter().any(
        |m| matches!(&m.content,MessageContent::Model(ModelMessage::User(t)) if t=="first request")
    ));
    assert!(data.messages.iter().any(|m|matches!(&m.content,MessageContent::Model(ModelMessage::Assistant(a)) if a.text()=="reply")));
    assert!(!data.messages.iter().any(|m|matches!(&m.content,MessageContent::Model(ModelMessage::Assistant(a)) if a.text().contains("update"))));
    orchestrator.shutdown().await.unwrap();
}
#[tokio::test]
async fn temporary_clarification_is_summarized_into_resolved_session_before_execution() {
    let dir = tempfile::tempdir().unwrap();
    let model = Arc::new(Model::default());
    let orchestrator = orchestrator(dir.path(), model.clone()).await;
    let target = seed_session(dir.path());
    model.script.lock().unwrap().extend([
        answer("{\"clarify\":true}"),
        answer("which project?"),
        answer("{\"update\":false}"),
    ]);
    orchestrator
        .input("continue that work".into())
        .await
        .unwrap();
    until(|| model.calls.lock().unwrap().len() == 3).await;
    // Let the internal judgment finish before scripting the next request.
    orchestrator.flush().await.unwrap();
    model.script.lock().unwrap().extend([
        answer(&format!("{{\"session_id\":\"{}\"}}", target.id)),
        answer(
            "Original request: continue work; clarified project A; all work remains unexecuted.",
        ),
        answer("executed"),
        answer("{\"update\":false}"),
    ]);
    orchestrator.input("project A".into()).await.unwrap();
    until(|| model.calls.lock().unwrap().len() == 7).await;
    orchestrator.flush().await.unwrap();
    let store = SessionStore::new(dir.path().join("configuration.sqlite3"), 64 * 1024 * 1024);
    let sessions = store.routing_sessions().unwrap();
    assert!(
        sessions
            .iter()
            .any(|(s, _, temp)| *temp && s.state == SessionState::Archived)
    );
    {
        let calls = model.calls.lock().unwrap();
        assert!(calls[5].messages.iter().any(|m|matches!(m,ModelMessage::ExecutionContext(v) if v["clarified_request"].as_str().is_some_and(|s|s.contains("unexecuted")))));
    }
    orchestrator.shutdown().await.unwrap();
}

#[tokio::test]
async fn audio_is_recognized_as_a_executor_task_and_capture_continues_during_playback() {
    use furica_executor::{sessions::MessageSource, tasks::TaskState};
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
        answer("{\"new\":true}"),
        tool(
            "speak",
            "speech-call",
            serde_json::json!({"text":"audible reply"}),
        ),
        answer("display reply"),
        answer("{\"update\":false}"),
    ]);
    let path = dir.path().join("configuration.sqlite3");
    ConfigStore::open(&path, Some(&config)).unwrap();
    let orchestrator = Orchestrator::new(
        Components::new(
            config,
            Some("business".into()),
            Some(model),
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
    let store = SessionStore::new(dir.path().join("configuration.sqlite3"), 64 * 1024 * 1024);
    let session = store.routing_sessions().unwrap()[0].0.id;
    assert!(
        store
            .context(session)
            .unwrap()
            .messages
            .iter()
            .any(|m| matches!(m.source, MessageSource::UserVoice { .. }))
    );
    assert!(store.context(session).unwrap().messages.iter().any(|m| {
        matches!(&m.content, furica_executor::sessions::MessageContent::Model(ModelMessage::User(text)) if text == "recognized speech")
    }));
    assert_eq!(
        store
            .context(session)
            .unwrap()
            .messages
            .iter()
            .filter(|m| matches!(
                &m.content,
                furica_executor::sessions::MessageContent::Model(ModelMessage::User(_))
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
async fn conflicting_router_results_are_rejected_without_creating_business_sessions() {
    let dir = tempfile::tempdir().unwrap();
    let model = Arc::new(Model::default());
    model
        .script
        .lock()
        .unwrap()
        .push_back(answer("{\"new\":true,\"clarify\":true}"));
    let orchestrator = orchestrator(dir.path(), model).await;
    assert_eq!(
        orchestrator.input("request".into()).await.unwrap_err().code,
        "invalid_route"
    );
    assert!(
        SessionStore::new(dir.path().join("configuration.sqlite3"), 64 * 1024 * 1024)
            .routing_sessions()
            .unwrap()
            .is_empty()
    );
    orchestrator.shutdown().await.unwrap();
}

#[tokio::test]
async fn router_templates_render_runtime_values_and_reread_edits_without_changing_input() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("router-prompts.toml");
    std::fs::write(
        &path,
        "route = 'Decide which candidate session owns input. {{workspace}}; {{language}}; {{timezone}}.'",
    )
    .unwrap();
    let model = Arc::new(Model::default());
    model.script.lock().unwrap().extend([
        answer("{\"new\":true}"),
        answer("first reply"),
        answer("{\"update\":false}"),
    ]);
    let orchestrator = orchestrator(dir.path(), model.clone()).await;
    orchestrator
        .input("literal {{workspace}} input".into())
        .await
        .unwrap();
    until(|| model.calls.lock().unwrap().len() == 3).await;
    orchestrator.flush().await.unwrap();
    {
        let calls = model.calls.lock().unwrap();
        let instructions = calls[0].instructions.as_deref().unwrap();
        assert!(instructions.contains(dir.path().to_str().unwrap()));
        assert!(instructions.contains("简体中文; Asia/Shanghai"));
        assert!(calls[0].messages.iter().any(|message| {
            matches!(message, ModelMessage::User(text) if text == "literal {{workspace}} input")
        }));
        assert!(calls[0].messages.iter().any(|message| {
            matches!(message, ModelMessage::ExecutionContext(value) if value["candidates"].is_array())
        }));
    }
    std::fs::write(
        &path,
        "route = 'Decide which candidate session owns input. Edited {{language}}.'",
    )
    .unwrap();
    model.script.lock().unwrap().extend([
        answer("{\"new\":true}"),
        answer("second reply"),
        answer("{\"update\":false}"),
    ]);
    orchestrator.input("second request".into()).await.unwrap();
    until(|| model.calls.lock().unwrap().len() == 6).await;
    orchestrator.flush().await.unwrap();
    assert_eq!(
        model.calls.lock().unwrap()[3].instructions.as_deref(),
        Some("Decide which candidate session owns input. Edited 简体中文.")
    );
    std::fs::write(&path, "route = '{{unknown}}'").unwrap();
    assert_eq!(
        orchestrator
            .input("rejected".into())
            .await
            .unwrap_err()
            .code,
        "invalid_prompt"
    );
    assert_eq!(model.calls.lock().unwrap().len(), 6);
    orchestrator.shutdown().await.unwrap();
}
