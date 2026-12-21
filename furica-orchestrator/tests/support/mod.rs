#![allow(dead_code)]
use async_trait::async_trait;
use furica_executor::{
    Result,
    conversation::{
        AgentInvocation, ExecutionEvent, ExecutionInput, Executor, JournalData, RunOutcome,
        RunState,
    },
    stt::{Stt, Utterance},
    text_model::{FinishReason, ModelEvent, ModelRequest, ModelStream, TextModel},
    tts::{Tts, TtsStream},
};
use furica_orchestrator::{
    Components, Orchestrator, configuration::application::OrchestratorConfig,
};
use serde_json::json;
use std::{
    collections::VecDeque,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::Duration,
};
use tokio::sync::{Notify, mpsc};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

pub fn timed_input(prompt: &str) -> (jiff::Zoned, &str) {
    let (time, text) = prompt.split_once('\n').expect("missing user input time");
    let local = time
        .strip_prefix("用户输入时间：")
        .unwrap()
        .parse::<jiff::Zoned>()
        .unwrap();
    (local, text)
}

pub fn input_text(prompt: &str) -> &str {
    timed_input(prompt).1
}

pub fn config(dir: &Path) -> OrchestratorConfig {
    serde_json::from_value(json!({
        "workspace":dir,"models":{"providers":[{"id":"test","name":"Test provider","protocol":"openai_compatible",
        "base_url":"http://127.0.0.1:1234/v1","api_key":"fixture-api-key","connect_timeout_ms":1000,
        "models":[{"id":"test","max_tokens_field":"max_tokens"}]}],
        "default":{"provider":"test","model":"test"},"overrides":{}},
        "speech":null,"acp":{"command":"/test/agent","agent_id":"test-agent","args":[],"auth_method":null,
        "handshake_timeout_ms":1000,"run_timeout_ms":1000,"cancel_timeout_ms":1000,"idle_timeout_ms":1000},"limits":{}
    })).unwrap()
}

#[derive(Default)]
pub struct Model {
    pub calls: Mutex<Vec<ModelRequest>>,
    pub script: Mutex<VecDeque<Vec<ModelEvent>>>,
}
#[async_trait]
impl TextModel for Model {
    fn continuation_source(&self) -> &str {
        "test-model"
    }
    async fn generate_stream(
        &self,
        request: ModelRequest,
        _: CancellationToken,
    ) -> Result<ModelStream> {
        self.calls.lock().unwrap().push(request.clone());
        let instruction = request.instructions.as_deref().unwrap_or("").to_owned();
        let mut script = self.script.lock().unwrap();
        let next_text = script
            .front()
            .and_then(|events| {
                events.iter().find_map(|event| match event {
                    ModelEvent::TextDelta { text, .. } => Some(text.as_str()),
                    _ => None,
                })
            })
            .unwrap_or("");
        let events = if instruction.starts_with("Assign topic tags") && !next_text.starts_with("{")
        {
            if instruction.contains("boolean retain") {
                answer(r#"{"tags":["fixture"],"retain":false}"#)
            } else {
                answer(r#"{"tags":["fixture"]}"#)
            }
        } else {
            script.pop_front().unwrap_or_else(|| answer("done"))
        };
        Ok(Box::pin(futures_util::stream::iter(
            events.into_iter().map(Ok),
        )))
    }
}
pub fn answer(text: &str) -> Vec<ModelEvent> {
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
pub fn tool(name: &str, call_id: &str, mut arguments: serde_json::Value) -> Vec<ModelEvent> {
    if name == "prepare_run" {
        arguments["agent_id"] = json!("test-agent");
        arguments["workspace_id"] = json!("default");
    }
    vec![
        ModelEvent::ToolStart {
            index: 0,
            call_id: call_id.into(),
            name: name.into(),
        },
        ModelEvent::ToolArgumentsDelta {
            index: 0,
            json: arguments.to_string(),
        },
        ModelEvent::ContentEnd { index: 0 },
        ModelEvent::Finished {
            reason: FinishReason::ToolCalls,
            usage: None,
            continuation: None,
        },
    ]
}

pub struct Execution {
    pub path: PathBuf,
    pub opened: AtomicUsize,
    pub prompts: AtomicUsize,
    pub hold: AtomicBool,
    pub ask: AtomicBool,
    pub release: Notify,
    pub saved_prepared: AtomicBool,
}
impl Execution {
    pub fn new(path: PathBuf) -> Self {
        Self {
            path,
            opened: AtomicUsize::new(0),
            prompts: AtomicUsize::new(0),
            hold: AtomicBool::new(false),
            ask: AtomicBool::new(false),
            release: Notify::new(),
            saved_prepared: AtomicBool::new(false),
        }
    }
}
#[async_trait]
impl Executor for Execution {
    fn agent_id(&self) -> &str {
        "test-agent"
    }
    async fn load_history(
        &self,
        agent_id: &str,
        _: &std::path::Path,
        session_id: &str,
    ) -> Result<Vec<serde_json::Value>> {
        assert_eq!(agent_id, "test-agent");
        Ok(vec![
            json!({"sessionId":session_id,"text":"only from history"}),
        ])
    }
    async fn execute_run(
        &self,
        session: AgentInvocation,
        mut input: mpsc::UnboundedReceiver<ExecutionInput>,
        events: mpsc::Sender<ExecutionEvent>,
        cancel: CancellationToken,
    ) -> Result<()> {
        self.opened.fetch_add(1, Ordering::AcqRel);
        let saved: JournalData = furica_orchestrator::infrastructure::sqlite::JournalStore::new(
            &self.path,
            64 * 1024 * 1024,
        )
        .context()
        .unwrap();
        self.saved_prepared.store(
            // Queued can already be committed by the delivery worker before this future is polled.
            saved.runs.iter().any(|run| {
                run.id == session.id
                    && matches!(run.state, RunState::Prepared | RunState::Queued)
                    && run.session_id.is_none()
            }),
            Ordering::Release,
        );
        events
            .send(ExecutionEvent::Opened {
                session_id: format!("remote-{}", session.id),
                agent_id: session.agent_id.clone(),
            })
            .await
            .map_err(|_| furica_executor::Error::Closed)?;
        loop {
            let command = tokio::select! {biased;_=cancel.cancelled()=>return Ok(()),command=input.recv()=>command};
            match command {
                Some(ExecutionInput::Prompt { run_id, .. }) => {
                    self.prompts.fetch_add(1, Ordering::AcqRel);
                    if self.ask.load(Ordering::Acquire) {
                        events.send(ExecutionEvent::QuestionAsked {question:furica_executor::conversation::QuestionDraft {
                            id:Uuid::new_v4(),run_id,source_tool_call_id:None,
                            kind:furica_executor::conversation::QuestionKind::Elicitation {message:"confirm task".into(),schema:json!({"type":"object","properties":{"ok":{"type":"boolean"}},"required":["ok"]})}
                        }}).await.map_err(|_|furica_executor::Error::Closed)?;
                    }
                    while self.hold.load(Ordering::Acquire) {
                        tokio::select! {biased;_=cancel.cancelled()=>return Ok(()),_=self.release.notified()=>()}
                    }
                    events
                        .send(ExecutionEvent::RunFinished {
                            run_id,
                            outcome: RunOutcome {
                                state: RunState::Completed,
                                summary: "task completed".into(),
                                stop_reason: None,
                                error: None,
                            },
                        })
                        .await
                        .map_err(|_| furica_executor::Error::Closed)?;
                }
                Some(ExecutionInput::Close) | None => return Ok(()),
                _ => (),
            }
        }
    }
}

pub struct Speech;
#[async_trait]
impl Stt for Speech {
    async fn transcribe(&self, _: Utterance, _: CancellationToken) -> Result<String> {
        Ok("recognized speech".into())
    }
}
#[async_trait]
impl Tts for Speech {
    async fn synthesize_stream(&self, _: String, _: CancellationToken) -> Result<TtsStream> {
        Ok(Box::pin(futures_util::stream::iter([Ok(
            furica_executor::tts::SynthesizedAudio {
                sample_rate: 16000,
                samples: vec![42; 1600],
            },
        )])))
    }
}

pub async fn model_orchestrator(
    dir: &Path,
    mut config: OrchestratorConfig,
    model: Arc<dyn TextModel>,
    executor: Arc<dyn Executor>,
    voice: bool,
) -> Arc<Orchestrator> {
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
    furica_orchestrator::infrastructure::sqlite::ConfigStore::open(&path, Some(&config)).unwrap();
    Orchestrator::new(
        Components::new(
            config,
            Some("business".into()),
            Some(model),
            voice.then(|| Arc::new(Speech) as Arc<dyn Stt>),
            voice.then(|| Arc::new(Speech) as Arc<dyn Tts>),
            vec![furica_executor::conversation::AgentBinding {
                id: "test-agent".into(),
                description: "Test agent".into(),
                executor,
                workspaces: vec![furica_executor::conversation::WorkspaceOption {
                    id: "default".into(),
                    description: "Test workspace".into(),
                    path: dir.into(),
                }],
            }],
        ),
        path,
    )
    .await
    .unwrap()
}

pub async fn until(mut check: impl FnMut() -> bool) {
    tokio::time::timeout(Duration::from_secs(5), async {
        while !check() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("condition did not become true");
}

// Protocol fixtures reply to routing/maintenance requests without consuming business scripts.
pub fn internal_answer(request: &serde_json::Value) -> Option<String> {
    let instructions = request["messages"].as_array()?.first()?["content"].as_str()?;
    if instructions.starts_with("Assign topic tags") {
        let mut reply = json!({"tags":["fixture"]});
        if instructions.contains("boolean retain") {
            reply["retain"] = json!(true);
        }
        return Some(reply.to_string());
    }
    None
}
pub async fn write_answer(socket: &mut tokio::net::TcpStream, text: &str) {
    use tokio::io::AsyncWriteExt;
    let body = format!(
        "data: {}\n\ndata: {}\n\ndata: [DONE]\n\n",
        json!({"choices":[{"index":0,"delta":{"role":"assistant","content":text},"finish_reason":null}]}),
        json!({"choices":[{"index":0,"delta":{},"finish_reason":"stop"}]})
    );
    socket.write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len()).as_bytes()).await.unwrap();
}
