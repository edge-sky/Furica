#![allow(dead_code)]
use async_trait::async_trait;
use furica_executor::{
    Result,
    sessions::{
        AcpSession, ExecutionEvent, ExecutionInput, Executor, RunOutcome, RunState, SessionData,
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
use tokio::{
    sync::{Notify, mpsc},
    task::JoinHandle,
};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

pub fn config(dir: &Path) -> OrchestratorConfig {
    serde_json::from_value(json!({
        "http":{"listen":"127.0.0.1:0","token":"tttttttttttttttttttttttttttttttt","allowed_origins":["http://localhost:3000"]},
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
        let events = if instruction.starts_with("Decide which candidate")
            && !["session_id", "new", "clarify"]
                .iter()
                .any(|key| next_text.contains(key))
        {
            let owner = request.messages.iter().find_map(|message| match message {
                furica_executor::text_model::ModelMessage::ExecutionContext(v) => v["candidates"]
                    .as_array()
                    .and_then(|c| c.first())
                    .and_then(|c| c["id"].as_str())
                    .map(str::to_owned),
                _ => None,
            });
            answer(
                &owner
                    .map(|id| json!({"session_id":id}).to_string())
                    .unwrap_or_else(|| "{\"new\":true}".into()),
            )
        } else if instruction.starts_with("Decide whether the session")
            && !next_text.contains("update")
        {
            answer("{\"update\":false}")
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
    async fn run_session(
        &self,
        session: AcpSession,
        mut input: mpsc::UnboundedReceiver<ExecutionInput>,
        events: mpsc::Sender<ExecutionEvent>,
        cancel: CancellationToken,
    ) -> Result<()> {
        self.opened.fetch_add(1, Ordering::AcqRel);
        let saved: SessionData = furica_orchestrator::infrastructure::sqlite::SessionStore::new(
            &self.path,
            64 * 1024 * 1024,
        )
        .context(session.session_id)
        .unwrap();
        self.saved_prepared.store(
            saved.runs.iter().any(|r| r.state == RunState::Prepared),
            Ordering::Release,
        );
        events
            .send(ExecutionEvent::Opened {
                remote_session_id: "remote-test".into(),
            })
            .await
            .map_err(|_| furica_executor::Error::Closed)?;
        loop {
            let command = tokio::select! {biased;_=cancel.cancelled()=>return Ok(()),command=input.recv()=>command};
            match command {
                Some(ExecutionInput::Prompt { run_id, .. }) => {
                    self.prompts.fetch_add(1, Ordering::AcqRel);
                    if self.ask.load(Ordering::Acquire) {
                        events.send(ExecutionEvent::QuestionAsked {question:furica_executor::sessions::QuestionDraft {
                            id:Uuid::new_v4(),run_id,source_tool_call_id:None,
                            kind:furica_executor::sessions::QuestionKind::Elicitation {message:"confirm task".into(),schema:json!({"type":"object","properties":{"ok":{"type":"boolean"}},"required":["ok"]})}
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
    model: Arc<Model>,
    executor: Arc<Execution>,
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
            vec![furica_executor::sessions::AgentBinding {
                id: "test-agent".into(),
                description: "Test agent".into(),
                executor,
                workspaces: vec![furica_executor::sessions::WorkspaceOption {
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

pub struct Server {
    pub orchestrator: Arc<Orchestrator>,
    pub base: String,
    pub token: String,
    pub client: reqwest::Client,
    stop: CancellationToken,
    task: JoinHandle<furica_orchestrator::Result<()>>,
}
impl Server {
    pub async fn start(orchestrator: Arc<Orchestrator>, _dir: &Path) -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let token = "t".repeat(32);
        let stop = CancellationToken::new();
        let cancel = stop.clone();
        let task = tokio::spawn(furica_orchestrator::facade::http::serve(
            listener,
            orchestrator.clone(),
            token.clone(),
            async move {
                cancel.cancelled().await;
            },
        ));
        Self {
            orchestrator,
            base,
            token,
            client: reqwest::Client::builder().no_proxy().build().unwrap(),
            stop,
            task,
        }
    }
    pub fn get(&self, path: &str) -> reqwest::RequestBuilder {
        self.client
            .get(format!("{}{path}", self.base))
            .bearer_auth(&self.token)
    }
    pub fn post(&self, path: &str) -> reqwest::RequestBuilder {
        self.client
            .post(format!("{}{path}", self.base))
            .bearer_auth(&self.token)
    }
    pub async fn close(self) {
        self.stop.cancel();
        self.task.await.unwrap().unwrap();
        self.orchestrator.shutdown().await.unwrap();
    }
}

pub fn seed_session(dir: &Path) -> furica_executor::sessions::Session {
    furica_orchestrator::infrastructure::sqlite::SessionStore::new(
        dir.join("configuration.sqlite3"),
        64 * 1024 * 1024,
    )
    .create_session()
    .unwrap()
}

// Protocol fixtures reply to routing/maintenance requests without consuming business scripts.
pub fn internal_answer(request: &serde_json::Value) -> Option<String> {
    let instructions = request["messages"].as_array()?.first()?["content"].as_str()?;
    if instructions.starts_with("Decide which candidate") {
        let owner = request["messages"]
            .as_array()?
            .iter()
            .filter_map(|m| m["content"].as_str())
            .filter_map(|text| serde_json::from_str::<serde_json::Value>(text).ok())
            .find_map(|v| {
                v["task_context"]["candidates"]
                    .as_array()
                    .and_then(|c| c.last())
                    .and_then(|c| c["id"].as_str())
                    .map(str::to_owned)
            });
        return Some(
            owner
                .map(|id| json!({"session_id":id}).to_string())
                .unwrap_or_else(|| "{\"new\":true}".into()),
        );
    }
    if instructions.starts_with("Decide whether the session") {
        return Some("{\"update\":false}".into());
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
