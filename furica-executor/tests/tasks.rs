use async_trait::async_trait;
use furica_executor::{
    Result,
    audio::AudioFrame,
    playback::PlaybackPosition,
    stt::{Stt, Utterance},
    tasks::*,
    text_model::*,
    tts::{SynthesizedAudio, Tts, TtsStream},
};
use std::{sync::Arc, time::Duration};
use tokio::sync::{mpsc, oneshot};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

struct Model(mpsc::UnboundedSender<(ModelRequest, oneshot::Sender<Vec<ModelEvent>>)>);
#[async_trait]
impl TextModel for Model {
    fn continuation_source(&self) -> &str {
        "task-test"
    }
    async fn generate_stream(
        &self,
        request: ModelRequest,
        _: CancellationToken,
    ) -> Result<ModelStream> {
        let (tx, rx) = oneshot::channel();
        self.0.send((request, tx)).unwrap();
        Ok(Box::pin(futures_util::stream::iter(
            rx.await.unwrap().into_iter().map(Ok),
        )))
    }
}
fn answer(text: &str) -> Vec<ModelEvent> {
    vec![
        ModelEvent::TextStart { index: 0 },
        ModelEvent::TextDelta {
            index: 0,
            text: text.into(),
        },
        ModelEvent::ContentEnd { index: 0 },
        ModelEvent::Finished {
            reason: FinishReason::Complete,
            usage: None,
            continuation: None,
        },
    ]
}
struct Callback {
    scheduler: TaskScheduler,
    events: mpsc::UnboundedSender<(Uuid, TaskEvent)>,
    ack: bool,
    invoked: Option<mpsc::UnboundedSender<()>>,
}
#[async_trait]
impl TaskCallback for Callback {
    async fn tool_request(
        &self,
        id: Uuid,
        call: ToolCall,
        history: &[ModelMessage],
    ) -> Result<serde_json::Value> {
        assert_eq!(call.call_id, "call");
        assert!(self.scheduler.query(id).is_ok());
        assert!(matches!(history.last(), Some(ModelMessage::Assistant(_))));
        self.invoked.as_ref().unwrap().send(()).unwrap();
        Ok(serde_json::json!({"accepted":true}))
    }
    async fn event(&self, id: Uuid, event: TaskEvent) -> Result<()> {
        if self.ack
            && let TaskEvent::Record { sequence, .. } = &event
        {
            self.scheduler.acknowledge(id, *sequence)?;
        }
        let _ = self.events.send((id, event));
        Ok(())
    }
}
fn request(model: Arc<dyn TextModel>) -> TaskRequest {
    TaskRequest::Generate {
        request: ModelRequest {
            messages: vec![ModelMessage::User("request".into())],
            tools: vec![],
            instructions: None,
            max_output_tokens: 64,
            reasoning: None,
        },
        model,
        max_messages: 64,
        max_context_bytes: 65536,
        max_rounds: 8,
        timeout: Duration::from_secs(3),
    }
}
async fn done(s: &TaskScheduler, id: Uuid) -> TaskSnapshot {
    tokio::time::timeout(Duration::from_secs(4), async {
        let mut state = s.subscribe(id).unwrap();
        loop {
            let snapshot = state.borrow_and_update().clone();
            if snapshot.state.is_terminal() {
                return snapshot;
            }
            state.changed().await.unwrap();
        }
    })
    .await
    .unwrap()
}
#[tokio::test]
async fn concurrency_cancellation_and_steering_are_isolated() {
    let scheduler = TaskScheduler::new(4).unwrap();
    let (calls, mut requests) = mpsc::unbounded_channel();
    let model = Arc::new(Model(calls));
    let (events, _) = mpsc::unbounded_channel();
    let callback = Arc::new(Callback {
        scheduler: scheduler.clone(),
        events,
        ack: true,
        invoked: None,
    });
    let a = scheduler
        .submit(request(model.clone()), callback.clone())
        .unwrap();
    let (_, first) = requests.recv().await.unwrap();
    scheduler.steer(a, "additional instruction".into()).unwrap();
    let b = scheduler.submit(request(model), callback).unwrap();
    let (_, second) = requests.recv().await.unwrap();
    assert_eq!(scheduler.query(a).unwrap().state, TaskState::Running);
    scheduler.cancel(b).unwrap();
    assert_eq!(done(&scheduler, b).await.state, TaskState::Cancelled);
    assert!(second.send(answer("discarded")).is_err());
    first.send(answer("initial answer")).unwrap();
    let (continued, third) = requests.recv().await.unwrap();
    assert!(
        matches!(continued.messages.last(),Some(ModelMessage::User(text)) if text=="additional instruction")
    );
    third.send(answer("final answer")).unwrap();
    let result = done(&scheduler, a).await;
    assert_eq!(result.state, TaskState::Completed);
    assert!(matches!(result.result,Some(TaskResult::Model(r)) if r.message.text()=="final answer"));
    assert!(scheduler.steer(a, "too late".into()).is_err());
}
#[tokio::test]
async fn complete_request_keeps_tool_rounds_and_waits_for_saved_records() {
    let scheduler = TaskScheduler::new(2).unwrap();
    let (calls, mut requests) = mpsc::unbounded_channel();
    let (events, mut received) = mpsc::unbounded_channel();
    let (invoked, mut invocations) = mpsc::unbounded_channel();
    let mut task = request(Arc::new(Model(calls)));
    if let TaskRequest::Generate { request, .. } = &mut task {
        request.tools.push(ToolDefinition {
            name: "tool".into(),
            description: None,
            parameters: serde_json::json!({"type":"object"}),
        });
    }
    let id = scheduler
        .submit(
            task,
            Arc::new(Callback {
                scheduler: scheduler.clone(),
                events,
                ack: false,
                invoked: Some(invoked),
            }),
        )
        .unwrap();
    let (_, reply) = requests.recv().await.unwrap();
    reply
        .send(vec![
            ModelEvent::ToolStart {
                index: 0,
                call_id: "call".into(),
                name: "tool".into(),
            },
            ModelEvent::ToolArgumentsDelta {
                index: 0,
                json: "{}".into(),
            },
            ModelEvent::ContentEnd { index: 0 },
            ModelEvent::Finished {
                reason: FinishReason::ToolCalls,
                usage: None,
                continuation: None,
            },
        ])
        .unwrap();
    loop {
        if let (_, TaskEvent::Record { sequence: 1, .. }) = received.recv().await.unwrap() {
            break;
        }
    }
    assert!(invocations.try_recv().is_err());
    assert!(scheduler.acknowledge(id, 2).is_err());
    scheduler.acknowledge(id, 1).unwrap();
    invocations.recv().await.unwrap();
    loop {
        if let (_, TaskEvent::Record { sequence: 2, .. }) = received.recv().await.unwrap() {
            break;
        }
    }
    assert!(requests.try_recv().is_err());
    scheduler.acknowledge(id, 2).unwrap();
    let (continued, reply) = requests.recv().await.unwrap();
    assert!(
        matches!(continued.messages.last(),Some(ModelMessage::ToolResult {call_id,..}) if call_id=="call")
    );
    reply.send(answer("done")).unwrap();
    loop {
        if let (_, TaskEvent::Record { sequence: 3, .. }) = received.recv().await.unwrap() {
            break;
        }
    }
    scheduler.acknowledge(id, 3).unwrap();
    assert_eq!(done(&scheduler, id).await.state, TaskState::Completed);
}
struct Speech;
#[async_trait]
impl Stt for Speech {
    async fn transcribe(&self, _: Utterance, _: CancellationToken) -> Result<String> {
        Ok("recognized request".into())
    }
}
#[async_trait]
impl Tts for Speech {
    async fn synthesize_stream(&self, _: String, _: CancellationToken) -> Result<TtsStream> {
        Ok(Box::pin(futures_util::stream::iter([Ok(
            SynthesizedAudio {
                sample_rate: 16000,
                samples: vec![1; 160],
            },
        )])))
    }
}
#[tokio::test]
async fn speech_uses_same_scheduler_and_synthesis_waits_for_actual_playback() {
    let scheduler = TaskScheduler::new(4).unwrap();
    let (events, mut received) = mpsc::unbounded_channel();
    let callback = Arc::new(Callback {
        scheduler: scheduler.clone(),
        events,
        ack: true,
        invoked: None,
    });
    let recognition = scheduler
        .submit(
            TaskRequest::Transcribe {
                utterance: Utterance {
                    sample_rate: 16000,
                    frames: vec![AudioFrame {
                        sequence: 0,
                        sample_rate: 16000,
                        samples: vec![0; 160],
                    }],
                },
                model: Arc::new(Speech),
                max_utterance: Duration::from_secs(1),
                max_text_bytes: 128,
                timeout: Duration::from_secs(1),
            },
            callback.clone(),
        )
        .unwrap();
    assert!(
        matches!(done(&scheduler,recognition).await.result,Some(TaskResult::Transcript(t)) if t=="recognized request")
    );
    let synthesis = scheduler
        .submit(
            TaskRequest::Synthesize {
                text: "reply".into(),
                model: Arc::new(Speech),
                sample_rate: 16000,
                max_audio: Duration::from_secs(1),
                max_text_bytes: 128,
                timeout: Duration::from_secs(3),
            },
            callback,
        )
        .unwrap();
    loop {
        if let (id, TaskEvent::Audio(_)) = received.recv().await.unwrap() {
            assert_eq!(id, synthesis);
            break;
        }
    }
    assert_eq!(
        scheduler.query(synthesis).unwrap().state,
        TaskState::Running
    );
    assert!(
        scheduler
            .playback(
                synthesis,
                PlaybackPosition {
                    item_id: synthesis.to_string(),
                    content_index: 0,
                    played_ms: 11
                }
            )
            .await
            .is_err()
    );
    scheduler
        .playback(
            synthesis,
            PlaybackPosition {
                item_id: synthesis.to_string(),
                content_index: 0,
                played_ms: 10,
            },
        )
        .await
        .unwrap();
    assert_eq!(
        done(&scheduler, synthesis).await.state,
        TaskState::Completed
    );
}

#[tokio::test]
async fn unsaved_record_times_out_and_terminal_snapshots_do_not_exhaust_capacity() {
    let scheduler = TaskScheduler::new(1).unwrap();
    let (calls, mut requests) = mpsc::unbounded_channel();
    let (events, _) = mpsc::unbounded_channel();
    let mut task = request(Arc::new(Model(calls)));
    if let TaskRequest::Generate { timeout, .. } = &mut task {
        *timeout = Duration::from_millis(20);
    }
    let callback = Arc::new(Callback {
        scheduler: scheduler.clone(),
        events,
        ack: false,
        invoked: None,
    });
    let first = scheduler.submit(task, callback.clone()).unwrap();
    let (_, reply) = requests.recv().await.unwrap();
    reply.send(answer("not saved")).unwrap();
    assert_eq!(done(&scheduler, first).await.state, TaskState::Failed);
    let next = scheduler
        .submit(
            TaskRequest::Transcribe {
                utterance: Utterance {
                    sample_rate: 16000,
                    frames: vec![AudioFrame {
                        sequence: 0,
                        sample_rate: 16000,
                        samples: vec![0; 160],
                    }],
                },
                model: Arc::new(Speech),
                max_utterance: Duration::from_secs(1),
                max_text_bytes: 128,
                timeout: Duration::from_secs(1),
            },
            callback,
        )
        .unwrap();
    assert_eq!(done(&scheduler, next).await.state, TaskState::Completed);
    assert!(scheduler.query(first).is_err());
}

#[tokio::test]
async fn interrupted_speech_finishes_with_real_progress_without_cancelling_a_model_task() {
    let scheduler = TaskScheduler::new(4).unwrap();
    let (calls, mut requests) = mpsc::unbounded_channel();
    let (events, mut received) = mpsc::unbounded_channel();
    let callback = Arc::new(Callback {
        scheduler: scheduler.clone(),
        events,
        ack: true,
        invoked: None,
    });
    let primary = scheduler
        .submit(request(Arc::new(Model(calls))), callback.clone())
        .unwrap();
    let (_, reply) = requests.recv().await.unwrap();
    let speech = scheduler
        .submit(
            TaskRequest::Synthesize {
                text: "partly heard".into(),
                model: Arc::new(Speech),
                sample_rate: 16000,
                max_audio: Duration::from_secs(1),
                max_text_bytes: 128,
                timeout: Duration::from_secs(3),
            },
            callback,
        )
        .unwrap();
    while !matches!(received.recv().await, Some((id, TaskEvent::Audio(_))) if id == speech) {}
    scheduler
        .playback(
            speech,
            PlaybackPosition {
                item_id: speech.to_string(),
                content_index: 0,
                played_ms: 5,
            },
        )
        .await
        .unwrap();
    scheduler.interrupt_speech(speech).unwrap();
    let result = done(&scheduler, speech).await;
    assert_eq!(result.state, TaskState::Completed);
    assert!(matches!(
        result.result,
        Some(TaskResult::SpeechInterrupted { played_ms: 5 })
    ));
    assert_eq!(scheduler.query(primary).unwrap().state, TaskState::Running);
    reply.send(answer("still running independently")).unwrap();
    assert_eq!(done(&scheduler, primary).await.state, TaskState::Completed);
}

#[tokio::test]
async fn only_the_final_snapshot_is_settled_even_when_terminal_delivery_fails() {
    struct RejectTerminal {
        scheduler: TaskScheduler,
        settled: mpsc::UnboundedSender<(Uuid, TaskSnapshot)>,
    }
    #[async_trait]
    impl TaskCallback for RejectTerminal {
        async fn event(&self, id: Uuid, event: TaskEvent) -> Result<()> {
            match event {
                TaskEvent::Record { sequence, .. } => self.scheduler.acknowledge(id, sequence),
                TaskEvent::State(TaskState::Completed) => Err(furica_executor::Error::Closed),
                _ => Ok(()),
            }
        }
        fn settled(&self, id: Uuid, snapshot: &TaskSnapshot) {
            self.settled.send((id, snapshot.clone())).unwrap();
        }
    }
    let scheduler = TaskScheduler::new(1).unwrap();
    let (calls, mut turns) = mpsc::unbounded_channel();
    let (settled, mut final_states) = mpsc::unbounded_channel();
    let id = scheduler
        .submit(
            request(Arc::new(Model(calls))),
            Arc::new(RejectTerminal {
                scheduler: scheduler.clone(),
                settled,
            }),
        )
        .unwrap();
    turns
        .recv()
        .await
        .unwrap()
        .1
        .send(answer("provisional success"))
        .unwrap();
    let (task, snapshot) = tokio::time::timeout(Duration::from_secs(3), final_states.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(task, id);
    assert_eq!(snapshot.state, TaskState::Failed);
    assert_eq!(scheduler.query(id).unwrap().state, snapshot.state);
    assert_eq!(snapshot.error.as_deref(), Some("terminal callback failed"));
    assert!(snapshot.result.is_none());
    assert!(final_states.recv().await.is_none());
}
