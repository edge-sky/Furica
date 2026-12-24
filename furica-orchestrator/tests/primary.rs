mod support;

use async_trait::async_trait;
use furica_executor::{
    conversation::MessageContent,
    playback::PlaybackPosition,
    tasks::{TaskResult, TaskState},
    text_model::{FinishReason, ModelEvent, ModelMessage, ModelRequest, ModelStream, TextModel},
    tts::{SynthesizedAudio, Tts, TtsStream},
};
use furica_orchestrator::{
    Components, Orchestrator,
    infrastructure::sqlite::{ConfigStore, JournalStore},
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
    background: Mutex<Option<Value>>,
    calls: Mutex<Vec<ModelRequest>>,
    turns: mpsc::UnboundedSender<Turn>,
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
        let immediate = if instructions.starts_with("Assign topic tags") {
            let target = request
                .messages
                .last()
                .and_then(|m| {
                    if let ModelMessage::ExecutionContext(v) = m {
                        Some(&v["target"])
                    } else {
                        None
                    }
                })
                .unwrap();
            let tags = match target["User"].as_str().map(support::input_text) {
                Some("queued B") => json!(["shared", "B"]),
                Some("queued C") => json!(["C"]),
                Some("first A") => json!(["A", "shared"]),
                Some("steer A") => json!(["shared", "A", "shared"]),
                _ => json!(["test"]),
            };
            Some(if instructions.contains("boolean retain") {
                self.background
                    .lock()
                    .unwrap()
                    .clone()
                    .unwrap_or_else(|| json!({"tags":tags,"retain":true}))
            } else {
                json!({"tags":tags})
            })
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
    capacity: usize,
) -> (
    Arc<Orchestrator>,
    Arc<Controlled>,
    mpsc::UnboundedReceiver<Turn>,
) {
    let mut config = support::config(dir);
    config.limits.channel_capacity = capacity;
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
    ConfigStore::open(&path, (!path.exists()).then_some(&config)).unwrap();
    let (turns, receiver) = mpsc::unbounded_channel();
    let model = Arc::new(Controlled {
        background: Mutex::new(None),
        calls: Mutex::new(vec![]),
        turns,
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
fn store(dir: &std::path::Path) -> JournalStore {
    JournalStore::new(dir.join("configuration.sqlite3"), 64 * 1024 * 1024)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_input_steers_one_primary_and_interruption_only_suppresses_old_output() {
    let dir = tempfile::tempdir().unwrap();
    let (orchestrator, model, mut turns) = fixture(dir.path(), false, 128).await;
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
    let first_stream = loop {
        let delta = event(&mut events, "transcript").await;
        if delta["user"] == false {
            break delta["stream_id"].as_str().unwrap().to_owned();
        }
    };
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
                .starts_with("Assign topic tags"))
            .count(),
        3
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
                .any(|m| matches!(m,ModelMessage::User(s) if support::input_text(s) == text))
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
    let streamed: Vec<_> = data
        .messages
        .iter()
        .filter_map(|m| m.source_message_id.as_ref())
        .collect();
    assert!(streamed.contains(&&first_stream));
    assert!(streamed.iter().any(|key| **key != first_stream));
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
    let (orchestrator, _, mut turns) = fixture(dir.path(), false, 128).await;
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
    orchestrator
        .steer_task(child_id, "follow up".into())
        .await
        .unwrap();
    child.answer("child step");
    let continued_child = next(&mut turns).await;
    assert!(matches!(continued_child.request.messages.last(),
        Some(ModelMessage::User(s)) if support::input_text(s) == "follow up"));
    continued_child.answer("child result");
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
async fn completed_parent_is_replaced_by_a_main_for_the_child_event() {
    let dir = tempfile::tempdir().unwrap();
    let (orchestrator, _, mut turns) = fixture(dir.path(), false, 128).await;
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

    let reply = next(&mut turns).await;
    let successor = primary(&orchestrator).await;
    assert_ne!(successor, id);
    reply.answer("completion report");
    terminal(&orchestrator, successor).await;

    orchestrator.shutdown().await.unwrap();
}

#[tokio::test]
async fn cancelled_subtask_emits_structured_completion_without_cancelling_parent() {
    let dir = tempfile::tempdir().unwrap();
    let (orchestrator, _, mut turns) = fixture(dir.path(), false, 128).await;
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
    let routed = event(&mut events, "event_routed").await;
    assert_eq!(routed["primary_task_id"], id.to_string());
    parent.answer("parent survives");
    let followup = next(&mut turns).await;
    assert_eq!(followup.request.messages.iter().filter(|m|
        matches!(m,ModelMessage::ExecutionContext(v) if v["subtask_completed"]["task_id"]==child_id.to_string())
    ).count(),1);
    followup.answer("acknowledged cancellation");
    terminal(&orchestrator, id).await;
    orchestrator.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn interruption_clears_audio_and_reconciles_old_progress_without_completing_new_speech() {
    let dir = tempfile::tempdir().unwrap();
    let (orchestrator, _, mut turns) = fixture(dir.path(), true, 128).await;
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
    let data = store(dir.path()).context().unwrap();
    assert!(data.messages.iter().any(|m| matches!(&m.content,MessageContent::Model(ModelMessage::ExecutionContext(v)) if v["interrupted_speech"]["played_ms"]==200 && v["interrupted_speech"]["text"]=="whole spoken passage")));
}

#[tokio::test]
async fn vad_onset_enters_the_same_output_interruption_path_without_cancelling_primary() {
    let dir = tempfile::tempdir().unwrap();
    let (orchestrator, _, mut turns) = fixture(dir.path(), true, 128).await;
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
        let (orchestrator, _, mut turns) = fixture(dir.path(), false, 128).await;
        orchestrator.input("first".into()).await.unwrap();
        let first = next(&mut turns).await;
        let id = primary(&orchestrator).await;
        if fail {
            first.send(support::tool(
                "create_subtask",
                "failed-call",
                json!({"prompt":""}),
            ));
            let rejected = next(&mut turns).await;
            assert!(rejected.request.messages.iter().any(|message| matches!(message,
                ModelMessage::ToolResult {call_id,result} if call_id=="failed-call" && result["code"]=="invalid_tool"
            )));
            // A rejected tool returns its reason. End the next stream before Finished to fail Main.
            drop(rejected);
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
        assert!(successor_turn.request.messages.iter().any(
            |m| matches!(m,ModelMessage::User(text) if support::input_text(text) == "successor")
        ));
        successor_turn.answer("done");
        terminal(&orchestrator, successor).await;
        orchestrator.shutdown().await.unwrap();
    }
}

#[tokio::test]
async fn removing_tag_model_rejects_new_input_and_preserves_the_running_main() {
    let dir = tempfile::tempdir().unwrap();
    let (orchestrator, _, mut turns) = fixture(dir.path(), false, 128).await;
    orchestrator.input("first".into()).await.unwrap();
    let first = next(&mut turns).await;
    let id = primary(&orchestrator).await;
    let mut config = orchestrator.config();
    config.models = Default::default();
    orchestrator.update_configuration(config).await.unwrap();
    assert_eq!(orchestrator.health().await["text_available"], true);
    assert_eq!(
        orchestrator
            .input("supplement".into())
            .await
            .unwrap_err()
            .code,
        "model_unavailable"
    );
    first.answer("completed with original model");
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

#[tokio::test]
async fn exact_tags_steer_past_fifo_and_queued_input_loads_the_new_result() {
    let dir = tempfile::tempdir().unwrap();
    let (host, _, mut turns) = fixture(dir.path(), false, 1).await;
    host.input("first A".into()).await.unwrap();
    let first = next(&mut turns).await;
    let original = primary(&host).await;
    host.steer_task(original, "queued B".into()).await.unwrap();
    host.input("queued C".into()).await.unwrap();
    host.input("steer A".into()).await.unwrap();
    first.answer("before steering");
    let steered = next(&mut turns).await;
    let users = |t: &Turn| {
        t.request
            .messages
            .iter()
            .filter_map(|m| {
                if let ModelMessage::User(s) = m {
                    Some(support::input_text(s).to_owned())
                } else {
                    None
                }
            })
            .collect::<Vec<_>>()
    };
    assert_eq!(users(&steered), ["first A", "steer A"]);
    assert_eq!(primary(&host).await, original);
    steered.answer("A finished after B was queued");
    let b = next(&mut turns).await;
    assert_ne!(primary(&host).await, original);
    assert_eq!(users(&b).last().unwrap(), "queued B");
    assert!(!users(&b).contains(&"queued C".into()));
    assert!(b.request.messages.iter().any(
        |m| matches!(m, ModelMessage::Assistant(a) if a.text()=="A finished after B was queued")
    ));
    b.answer("B done");
    let c = next(&mut turns).await;
    // Recent-10 default loading includes earlier consumed inputs before C's sequence (first A, queued B),
    // while steer A (higher sequence and disjoint tags) stays excluded.
    assert_eq!(users(&c), ["first A", "queued B", "queued C"]);
    let task = primary(&host).await;
    c.answer("C done");
    terminal(&host, task).await;
    host.shutdown().await.unwrap();
}

#[tokio::test]
async fn restart_resumes_waiting_input_without_replaying_consumed_main() {
    let dir = tempfile::tempdir().unwrap();
    let (host, _, mut turns) = fixture(dir.path(), false, 128).await;
    host.input("first A".into()).await.unwrap();
    let _running = next(&mut turns).await;
    host.input("queued B".into()).await.unwrap();
    host.shutdown().await.unwrap();
    drop(host);

    let (host, _, mut turns) = fixture(dir.path(), false, 128).await;
    let resumed = next(&mut turns).await;
    assert!(
        matches!(resumed.request.messages.last(),Some(ModelMessage::User(text)) if support::input_text(text)=="queued B")
    );
    let task = primary(&host).await;
    resumed.answer("resumed");
    terminal(&host, task).await;
    assert_eq!(
        host.query()
            .await
            .unwrap()
            .messages
            .iter()
            .filter(|m| matches!(&m.content, MessageContent::Model(ModelMessage::User(_))))
            .count(),
        2
    );
    host.shutdown().await.unwrap();
}

#[path = "primary/background.rs"]
mod background;

#[path = "primary/acp.rs"]
mod acp;
