mod support;

use async_trait::async_trait;
use furica_executor::{
    playback::PlaybackPosition,
    sessions::MessageContent,
    tasks::{TaskResult, TaskState},
    text_model::{FinishReason, ModelEvent, ModelMessage, ModelRequest, ModelStream, TextModel},
    tts::{SynthesizedAudio, Tts, TtsStream},
};
use furica_orchestrator::{
    Components, Orchestrator,
    infrastructure::sqlite::{ConfigStore, SessionStore},
};
use serde_json::{Value, json};
use std::{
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
    fn send(&self, events: Vec<ModelEvent>) {
        for event in events {
            self.events.send(event).unwrap();
        }
    }
    fn answer(&self, text: &str) {
        self.send(support::answer(text));
    }
}
struct Controlled {
    calls: Mutex<Vec<ModelRequest>>,
    turns: mpsc::UnboundedSender<Turn>,
    event_action: Value,
}
#[async_trait]
impl TextModel for Controlled {
    fn continuation_source(&self) -> &str {
        "controlled"
    }
    async fn generate_stream(
        &self,
        request: ModelRequest,
        _: CancellationToken,
    ) -> furica_executor::Result<ModelStream> {
        self.calls.lock().unwrap().push(request.clone());
        let instructions = request.instructions.as_deref().unwrap_or("");
        let immediate = if instructions.starts_with("Decide which candidate") {
            let owner = request.messages.iter().find_map(|m| match m {
                ModelMessage::ExecutionContext(v) => v["candidates"]
                    .as_array()
                    .and_then(|a| a.first())
                    .and_then(|v| v["id"].as_str()),
                _ => None,
            });
            Some(
                owner
                    .map(|id| json!({"session_id":id}))
                    .unwrap_or(json!({"new":true})),
            )
        } else if instructions.starts_with("Decide whether the session") {
            Some(json!({"update":false}))
        } else if instructions.starts_with("Decide how to handle") {
            Some(self.event_action.clone())
        } else {
            None
        };
        if let Some(answer) = immediate {
            return Ok(Box::pin(futures_util::stream::iter(
                support::answer(&answer.to_string()).into_iter().map(Ok),
            )));
        }
        let (events, receiver) = mpsc::unbounded_channel();
        self.turns
            .send(Turn { request, events })
            .map_err(|_| furica_executor::Error::Closed)?;
        Ok(Box::pin(futures_util::stream::unfold(
            receiver,
            |mut receiver| async { receiver.recv().await.map(|event| (Ok(event), receiver)) },
        )))
    }
}

struct Speech;
#[async_trait]
impl Tts for Speech {
    async fn synthesize_stream(
        &self,
        _: String,
        _: CancellationToken,
    ) -> furica_executor::Result<TtsStream> {
        Ok(Box::pin(futures_util::stream::iter([Ok(
            SynthesizedAudio {
                sample_rate: 16000,
                samples: vec![1; 9600],
            },
        )])))
    }
}

async fn fixture(
    dir: &std::path::Path,
    voice: bool,
    action: Value,
) -> (
    Arc<Orchestrator>,
    Arc<Controlled>,
    mpsc::UnboundedReceiver<Turn>,
) {
    let mut config = support::config(dir);
    if voice {
        config.speech = Some(
            furica_orchestrator::configuration::application::SpeechConfig {
                stt: None,
                tts: None,
                vad: Default::default(),
            },
        );
    }
    let path = dir.join("configuration.sqlite3");
    ConfigStore::open(&path, Some(&config)).unwrap();
    let (turns, receiver) = mpsc::unbounded_channel();
    let model = Arc::new(Controlled {
        calls: Mutex::new(vec![]),
        turns,
        event_action: action,
    });
    let orchestrator = Orchestrator::new(
        Components::new(
            config,
            Some("business".into()),
            Some(model.clone()),
            voice.then(|| Arc::new(support::Speech) as Arc<dyn furica_executor::stt::Stt>),
            voice.then(|| Arc::new(Speech) as Arc<dyn Tts>),
            vec![],
        ),
        path,
    )
    .await
    .unwrap();
    (orchestrator, model, receiver)
}
async fn next(turns: &mut mpsc::UnboundedReceiver<Turn>) -> Turn {
    tokio::time::timeout(Duration::from_secs(3), turns.recv())
        .await
        .unwrap()
        .unwrap()
}
async fn event(events: &mut broadcast::Receiver<Value>, kind: &str) -> Value {
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            let event = events.recv().await.unwrap();
            if event["kind"] == kind {
                return event;
            }
        }
    })
    .await
    .unwrap()
}
async fn primary(orchestrator: &Orchestrator) -> Uuid {
    serde_json::from_value(orchestrator.health().await["primary_task_id"].clone()).unwrap()
}
async fn terminal(orchestrator: &Orchestrator, id: Uuid) {
    support::until(|| orchestrator.task(id).is_ok_and(|t| t.state.is_terminal())).await;
}
fn store(dir: &std::path::Path) -> SessionStore {
    SessionStore::new(dir.join("configuration.sqlite3"), 64 * 1024 * 1024)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_input_steers_one_primary_and_interruption_only_suppresses_old_output() {
    let dir = tempfile::tempdir().unwrap();
    let (orchestrator, model, mut turns) =
        fixture(dir.path(), false, json!({"action":"ignore"})).await;
    let mut events = orchestrator.subscribe();
    orchestrator.input("first".into()).await.unwrap();
    let first = next(&mut turns).await;
    let id = primary(&orchestrator).await;
    first.send(vec![
        ModelEvent::TextStart { index: 0 },
        ModelEvent::TextDelta {
            index: 0,
            text: "shown".into(),
        },
    ]);
    while event(&mut events, "transcript").await["user"] == true {}
    orchestrator.interrupt().await.unwrap();
    assert_eq!(orchestrator.task(id).unwrap().state, TaskState::Running);
    let (a, b) = tokio::join!(
        orchestrator.input("second".into()),
        orchestrator.input("third".into())
    );
    a.unwrap();
    b.unwrap();
    assert_eq!(primary(&orchestrator).await, id);
    assert_eq!(
        model
            .calls
            .lock()
            .unwrap()
            .iter()
            .filter(|c| c
                .instructions
                .as_deref()
                .unwrap_or("")
                .starts_with("Decide which candidate"))
            .count(),
        1
    );
    first.send(vec![
        ModelEvent::TextDelta {
            index: 0,
            text: "hidden".into(),
        },
        ModelEvent::ContentEnd { index: 0 },
        ModelEvent::Finished {
            reason: FinishReason::Complete,
            usage: None,
            continuation: None,
        },
    ]);
    let continued = next(&mut turns).await;
    for text in ["second", "third"] {
        assert!(
            continued
                .request
                .messages
                .iter()
                .any(|m| matches!(m,ModelMessage::User(s) if s == text))
        );
    }
    continued.answer("new answer");
    terminal(&orchestrator, id).await;
    while let Ok(event) = events.try_recv() {
        assert!(
            !(event["kind"] == "transcript"
                && event["text"].as_str().is_some_and(|s| s.contains("hidden")))
        );
    }
    let data = orchestrator.query().await.unwrap();
    for text in ["first", "second", "third"] {
        assert_eq!(
            data.messages
                .iter()
                .filter(
                    |m| matches!(&m.content,MessageContent::Model(ModelMessage::User(s)) if s==text)
                )
                .count(),
            1
        );
    }
    orchestrator.input("fourth".into()).await.unwrap();
    let successor = primary(&orchestrator).await;
    assert_ne!(successor, id);
    next(&mut turns).await.answer("next task");
    terminal(&orchestrator, successor).await;
    orchestrator.shutdown().await.unwrap();
}

#[tokio::test]
async fn background_completion_is_saved_and_router_steers_the_running_primary() {
    let dir = tempfile::tempdir().unwrap();
    let (orchestrator, _, mut turns) = fixture(
        dir.path(),
        false,
        json!({"action":"steer","instruction":"incorporate the child result"}),
    )
    .await;
    let mut events = orchestrator.subscribe();
    orchestrator.input("do work".into()).await.unwrap();
    let id = primary(&orchestrator).await;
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
    assert!(
        child
            .request
            .tools
            .iter()
            .all(|t| t.name != "speak" && t.name != "create_subtask")
    );
    let child_id: Uuid = parent
        .request
        .messages
        .iter()
        .find_map(|m| match m {
            ModelMessage::ToolResult { call_id, result } if call_id == "child" => {
                serde_json::from_value(result["task_id"].clone()).ok()
            }
            _ => None,
        })
        .unwrap();
    assert_eq!(primary(&orchestrator).await, id);
    child.answer("child result");
    let routed = event(&mut events, "event_routed").await;
    assert_eq!(routed["primary_task_id"], id.to_string());
    assert_eq!(
        orchestrator.task(child_id).unwrap().state,
        TaskState::Completed
    );
    parent.answer("parent step");
    let continued = next(&mut turns).await;
    assert_eq!(primary(&orchestrator).await, id);
    assert!(continued.request.messages.iter().any(|m| matches!(m,ModelMessage::ExecutionContext(v) if v["subtask_completed"]["task_id"] == child_id.to_string())));
    continued.answer("combined result");
    terminal(&orchestrator, id).await;
    assert!(orchestrator.query().await.unwrap().messages.iter().any(|m| matches!(&m.content,MessageContent::Model(ModelMessage::ExecutionContext(v)) if v["subtask_completed"]["parent_task_id"] == id.to_string())));
    while let Ok(event) = events.try_recv() {
        assert!(!(event["kind"] == "transcript" && event["task_id"] == child_id.to_string()));
    }
    orchestrator.shutdown().await.unwrap();
}

#[tokio::test]
async fn completed_parent_is_replaced_only_when_router_requests_a_child_result_reply() {
    for action in ["ignore", "reply", "invalid"] {
        let dir = tempfile::tempdir().unwrap();
        let decision = if action == "ignore" {
            json!({"action":"ignore"})
        } else if action == "invalid" {
            json!({"action":"reply","instruction":"unexpected","extra":true})
        } else {
            json!({"action":"reply","instruction":"report completion"})
        };
        let (orchestrator, model, mut turns) = fixture(dir.path(), false, decision).await;
        let mut events = orchestrator.subscribe();
        orchestrator.input("delegate".into()).await.unwrap();
        let id = primary(&orchestrator).await;
        next(&mut turns).await.send(support::tool(
            "create_subtask",
            "child",
            json!({"prompt":"background"}),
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
        parent.answer("delegated");
        terminal(&orchestrator, id).await;
        child.answer("finished in background");
        if action == "reply" {
            let reply = next(&mut turns).await;
            let successor = primary(&orchestrator).await;
            assert_ne!(successor, id);
            reply.answer("completion report");
            terminal(&orchestrator, successor).await;
        } else {
            if action == "invalid" {
                assert_eq!(
                    event(&mut events, "error").await["code"],
                    "subtask_routing_failed"
                );
            }
            support::until(|| {
                model.calls.lock().unwrap().iter().any(|r| {
                    r.instructions
                        .as_deref()
                        .unwrap_or("")
                        .starts_with("Decide how to handle")
                })
            })
            .await;
            assert!(
                tokio::time::timeout(Duration::from_millis(30), turns.recv())
                    .await
                    .is_err()
            );
        }
        orchestrator.shutdown().await.unwrap();
    }
}

#[tokio::test]
async fn cancelled_subtask_emits_structured_completion_without_cancelling_parent() {
    let dir = tempfile::tempdir().unwrap();
    let (orchestrator, _, mut turns) = fixture(dir.path(), false, json!({"action":"ignore"})).await;
    let mut events = orchestrator.subscribe();
    orchestrator.input("delegate".into()).await.unwrap();
    let id = primary(&orchestrator).await;
    next(&mut turns).await.send(support::tool(
        "create_subtask",
        "child",
        json!({"prompt":"background"}),
    ));
    let a = next(&mut turns).await;
    let b = next(&mut turns).await;
    let (_child, parent) = if a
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
    let child_id: Uuid = parent
        .request
        .messages
        .iter()
        .find_map(|m| match m {
            ModelMessage::ToolResult { call_id, result } if call_id == "child" => {
                serde_json::from_value(result["task_id"].clone()).ok()
            }
            _ => None,
        })
        .unwrap();
    orchestrator.cancel_task(child_id).unwrap();
    let completed = event(&mut events, "subtask_completed").await;
    assert_eq!(completed["event"]["state"], "Cancelled");
    assert_eq!(completed["event"]["parent_task_id"], id.to_string());
    assert_eq!(orchestrator.task(id).unwrap().state, TaskState::Running);
    parent.answer("parent survives");
    terminal(&orchestrator, id).await;
    orchestrator.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn interruption_clears_audio_and_reconciles_old_progress_without_completing_new_speech() {
    let dir = tempfile::tempdir().unwrap();
    let (orchestrator, _, mut turns) = fixture(dir.path(), true, json!({"action":"ignore"})).await;
    let voice = orchestrator.open_voice_input("test".into()).await.unwrap();
    let channel: Uuid = serde_json::from_value(voice["channel_id"].clone()).unwrap();
    let token = voice["voice_token"].as_str().unwrap();
    let (mut audio, _, _) = orchestrator.take_audio(channel, token).await.unwrap();
    orchestrator.input("speak".into()).await.unwrap();
    let id = primary(&orchestrator).await;
    next(&mut turns).await.send(support::tool(
        "speak",
        "speech",
        json!({"text":"whole spoken passage"}),
    ));
    let parent = next(&mut turns).await;
    let first = audio.recv().await.unwrap();
    let speech: Uuid = first.position.item_id.parse().unwrap();
    let position = |played_ms| PlaybackPosition {
        item_id: speech.to_string(),
        content_index: 0,
        played_ms,
    };
    orchestrator
        .playback(channel, token, first.generation, position(40))
        .await
        .unwrap();
    orchestrator.interrupt().await.unwrap();
    terminal(&orchestrator, speech).await;
    assert!(matches!(
        orchestrator.task(speech).unwrap().result,
        Some(TaskResult::SpeechInterrupted { played_ms: 40 })
    ));
    assert_eq!(orchestrator.task(id).unwrap().state, TaskState::Running);
    assert!(
        tokio::time::timeout(Duration::from_millis(20), audio.recv())
            .await
            .is_err()
    );
    orchestrator
        .playback(channel, token, first.generation, position(80))
        .await
        .unwrap();
    orchestrator.input("continue".into()).await.unwrap();
    parent.answer("suppressed old model output");
    let continued = next(&mut turns).await;
    assert!(continued.request.messages.iter().any(|m| matches!(m,ModelMessage::ExecutionContext(v) if v["interrupted_speech"].as_array().is_some_and(|a| a.iter().any(|s| s["played_ms"] == 80)))));
    continued.send(support::tool(
        "speak",
        "new-speech",
        json!({"text":"new passage"}),
    ));
    let final_turn = next(&mut turns).await;
    let chunk = audio.recv().await.unwrap();
    let new_speech: Uuid = chunk.position.item_id.parse().unwrap();
    assert_ne!(chunk.generation, first.generation);
    orchestrator
        .playback(channel, token, first.generation, position(200))
        .await
        .unwrap();
    assert_eq!(
        orchestrator.task(new_speech).unwrap().state,
        TaskState::Running
    );
    let mut last = chunk;
    while last.position.played_ms < 600 {
        last = audio.recv().await.unwrap();
    }
    orchestrator
        .playback(channel, token, last.generation, last.position)
        .await
        .unwrap();
    terminal(&orchestrator, new_speech).await;
    assert!(matches!(
        orchestrator.task(new_speech).unwrap().result,
        Some(TaskResult::SpeechFinished)
    ));
    final_turn.answer("resumed");
    terminal(&orchestrator, id).await;
    orchestrator.close_voice(channel, token).await.unwrap();
    orchestrator.shutdown().await.unwrap();
    let sessions = store(dir.path()).session_ids().unwrap();
    let data = store(dir.path()).context(sessions[0]).unwrap();
    assert!(data.messages.iter().any(|m| matches!(&m.content,MessageContent::Model(ModelMessage::ExecutionContext(v)) if v["interrupted_speech"]["played_ms"]==200 && v["interrupted_speech"]["text"]=="whole spoken passage")));
}

#[tokio::test]
async fn vad_onset_enters_the_same_output_interruption_path_without_cancelling_primary() {
    let dir = tempfile::tempdir().unwrap();
    let (orchestrator, _, mut turns) = fixture(dir.path(), true, json!({"action":"ignore"})).await;
    let voice = orchestrator
        .open_voice_input("vad-test".into())
        .await
        .unwrap();
    let channel: Uuid = serde_json::from_value(voice["channel_id"].clone()).unwrap();
    let token = voice["voice_token"].as_str().unwrap();
    let (_audio, _, _) = orchestrator.take_audio(channel, token).await.unwrap();
    orchestrator.input("keep executing".into()).await.unwrap();
    let _turn = next(&mut turns).await;
    let id = primary(&orchestrator).await;
    let mut events = orchestrator.subscribe();
    let wav = include_bytes!("../../furica-local/tests/fixtures/sensevoice-zh.wav");
    let start = wav.windows(4).position(|b| b == b"data").unwrap() + 8;
    for (sequence, chunk) in wav[start..].chunks(6400).enumerate() {
        orchestrator
            .upload(channel, token, sequence as u64, chunk.to_vec())
            .await
            .unwrap();
    }
    let stopped = event(&mut events, "output_interrupted").await;
    assert_eq!(stopped["task_id"], id.to_string());
    assert_eq!(orchestrator.task(id).unwrap().state, TaskState::Running);
    orchestrator.close_voice(channel, token).await.unwrap();
    orchestrator.cancel_task(id).unwrap();
    terminal(&orchestrator, id).await;
    orchestrator.shutdown().await.unwrap();
}

#[tokio::test]
async fn cancelled_or_failed_primary_does_not_prevent_a_successor() {
    for fail in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let (orchestrator, _, mut turns) =
            fixture(dir.path(), false, json!({"action":"ignore"})).await;
        orchestrator.input("first".into()).await.unwrap();
        let first = next(&mut turns).await;
        let id = primary(&orchestrator).await;
        if fail {
            first.send(support::tool(
                "create_subtask",
                "failed-call",
                json!({"prompt":""}),
            ));
        } else {
            orchestrator.cancel_task(id).unwrap();
        }
        terminal(&orchestrator, id).await;
        assert_eq!(
            orchestrator.task(id).unwrap().state,
            if fail {
                TaskState::Failed
            } else {
                TaskState::Cancelled
            }
        );
        if fail {
            assert!(orchestrator.query().await.unwrap().messages.iter().any(|m| matches!(&m.content,
                MessageContent::Model(ModelMessage::Assistant(a)) if a.tool_calls().any(|c| c.call_id == "failed-call"))));
        }
        orchestrator.input("successor".into()).await.unwrap();
        let successor = primary(&orchestrator).await;
        assert_ne!(successor, id);
        let successor_turn = next(&mut turns).await;
        assert!(
            successor_turn
                .request
                .messages
                .iter()
                .any(|m| matches!(m,ModelMessage::User(text) if text == "successor"))
        );
        successor_turn.answer("done");
        terminal(&orchestrator, successor).await;
        orchestrator.shutdown().await.unwrap();
    }
}

#[tokio::test]
async fn removing_default_model_keeps_steering_on_the_existing_primary_model() {
    let dir = tempfile::tempdir().unwrap();
    let (orchestrator, _, mut turns) = fixture(dir.path(), false, json!({"action":"ignore"})).await;
    orchestrator.input("first".into()).await.unwrap();
    let first = next(&mut turns).await;
    let id = primary(&orchestrator).await;
    let mut config = orchestrator.config();
    config.models = Default::default();
    orchestrator.update_configuration(config).await.unwrap();
    assert_eq!(orchestrator.health().await["text_available"], true);
    orchestrator.input("supplement".into()).await.unwrap();
    assert_eq!(primary(&orchestrator).await, id);
    first.answer("first step");
    let continued = next(&mut turns).await;
    assert!(
        continued
            .request
            .messages
            .iter()
            .any(|m| matches!(m,ModelMessage::User(text) if text == "supplement"))
    );
    continued.answer("completed with original model");
    terminal(&orchestrator, id).await;
    assert_eq!(
        orchestrator
            .input("new task".into())
            .await
            .unwrap_err()
            .code,
        "model_unavailable"
    );
    orchestrator.shutdown().await.unwrap();
}
