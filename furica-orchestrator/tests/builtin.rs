mod support;

use async_trait::async_trait;
use furica_executor::{
    tasks::TaskState,
    text_model::{ModelEvent, ModelMessage, ModelRequest, ModelStream, TextModel},
};
use furica_orchestrator::{
    Components, Orchestrator, configuration::application::ModelReference,
    infrastructure::sqlite::ConfigStore,
};
use serde_json::{Value, json};
use std::{
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{sync::mpsc, task::JoinHandle};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

const BUILTIN: &[&str] = &[
    "list_config",
    "read_config",
    "edit_config",
    "list_directory",
    "read_file",
    "search_files",
];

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
        let instructions = request.instructions.as_deref().unwrap_or("");
        if instructions.starts_with("Assign topic tags") {
            let answer = if instructions.contains("boolean retain") {
                json!({"tags":["fixture"],"retain":true}).to_string()
            } else if instructions.contains("one action") {
                json!({"tags":["fixture"],"action":"main"}).to_string()
            } else {
                json!({"tags":["fixture"]}).to_string()
            };
            return Ok(Box::pin(futures_util::stream::iter(
                support::answer(&answer).into_iter().map(Ok),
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

async fn fixture(
    dir: &std::path::Path,
    base_url: Option<&str>,
) -> (Arc<Orchestrator>, mpsc::UnboundedReceiver<Turn>) {
    start(dir, base_url, &["fast"]).await
}

async fn start(
    dir: &std::path::Path,
    base_url: Option<&str>,
    model_ids: &[&str],
) -> (Arc<Orchestrator>, mpsc::UnboundedReceiver<Turn>) {
    let mut config = support::config(dir);
    config.acp = None;
    config.limits.channel_capacity = 256;
    for id in model_ids {
        let mut model = config.models.providers[0].models[0].clone();
        model.id = (*id).into();
        config.models.providers[0].models.push(model);
    }
    if let Some(base_url) = base_url {
        config.models.providers[0].base_url = base_url.to_owned();
    }
    let path = dir.join("configuration.sqlite3");
    ConfigStore::open(&path, (!path.exists()).then_some(&config)).unwrap();
    let (turns, receiver) = mpsc::unbounded_channel();
    let orchestrator = Orchestrator::new(
        Components::new(
            config,
            Some("business".into()),
            Some(Arc::new(Controlled { turns })),
            None,
            None,
            vec![],
        ),
        path,
    )
    .await
    .unwrap();
    (orchestrator, receiver)
}

async fn next(turns: &mut mpsc::UnboundedReceiver<Turn>) -> Turn {
    tokio::time::timeout(Duration::from_secs(5), turns.recv())
        .await
        .unwrap()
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

fn result_of(request: &ModelRequest, call_id: &str) -> Value {
    request
        .messages
        .iter()
        .find_map(|message| match message {
            ModelMessage::ToolResult {
                call_id: id,
                result,
            } if id == call_id => Some(result.clone()),
            _ => None,
        })
        .unwrap_or_else(|| panic!("missing tool result {call_id}"))
}

fn has_tool(request: &ModelRequest, name: &str) -> bool {
    request.tools.iter().any(|tool| tool.name == name)
}

async fn provider() -> (
    String,
    mpsc::UnboundedReceiver<Value>,
    CancellationToken,
    JoinHandle<()>,
) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base_url = format!("http://{}/v1", listener.local_addr().unwrap());
    let (tx, rx) = mpsc::unbounded_channel();
    let stopped = CancellationToken::new();
    let stop = stopped.clone();
    let task = tokio::spawn(async move {
        loop {
            let accepted = tokio::select! {
                _ = stop.cancelled() => break,
                accepted = listener.accept() => accepted.unwrap(),
            };
            let (mut socket, _) = accepted;
            let tx = tx.clone();
            tokio::spawn(async move {
                let request = read_request(&mut socket).await;
                tx.send(request.clone()).unwrap();
                if let Some(answer) = support::internal_answer(&request) {
                    support::write_answer(&mut socket, &answer).await;
                } else {
                    support::write_answer(&mut socket, "reply").await;
                }
            });
        }
    });
    (base_url, rx, stopped, task)
}

async fn read_request(socket: &mut tokio::net::TcpStream) -> Value {
    use tokio::io::AsyncReadExt;
    let mut bytes = Vec::new();
    let mut buffer = [0; 4096];
    loop {
        let read = socket.read(&mut buffer).await.unwrap();
        assert_ne!(read, 0);
        bytes.extend_from_slice(&buffer[..read]);
        if let Some(end) = bytes.windows(4).position(|window| window == b"\r\n\r\n") {
            let headers = std::str::from_utf8(&bytes[..end]).unwrap();
            let length: usize = headers
                .lines()
                .find_map(|line| {
                    line.to_ascii_lowercase()
                        .strip_prefix("content-length: ")
                        .map(str::to_owned)
                })
                .unwrap()
                .parse()
                .unwrap();
            if bytes.len() >= end + 4 + length {
                return serde_json::from_slice(&bytes[end + 4..end + 4 + length]).unwrap();
            }
        }
    }
}

fn record(seen: &Mutex<Vec<Value>>, kind: &str) -> Vec<Value> {
    seen.lock()
        .unwrap()
        .iter()
        .filter(|event| event["kind"] == kind)
        .cloned()
        .collect()
}

#[tokio::test]
async fn main_rounds_edit_models_and_recover_workspace_reads() {
    let dir = tempfile::tempdir().unwrap();
    let (base_url, mut requests, stop, server) = provider().await;
    std::fs::write(
        dir.path().join("system-prompt.toml"),
        "system = 'builtin'\n",
    )
    .unwrap();
    let notes = dir.path().join("笔记");
    std::fs::create_dir(&notes).unwrap();
    std::fs::write(notes.join("说明.txt"), "第一行\n第二行\n第三行\n").unwrap();
    let (orchestrator, mut turns) = fixture(dir.path(), Some(&base_url)).await;
    let seen = Arc::new(Mutex::new(Vec::new()));
    let collect = seen.clone();
    let mut events = orchestrator.subscribe();
    tokio::spawn(async move {
        loop {
            match events.recv().await {
                Ok(event) => collect.lock().unwrap().push(event),
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                Err(_) => break,
            }
        }
    });

    orchestrator.input("查看配置".into()).await.unwrap();
    let id = primary(&orchestrator).await;
    let first = next(&mut turns).await;
    assert!(BUILTIN.iter().all(|name| has_tool(&first.request, name)));
    assert!(has_tool(&first.request, "create_subtask"));
    assert!(!has_tool(&first.request, "speak"));
    assert!(!has_tool(&first.request, "prepare_run"));
    first.send(support::tool("list_config", "list", json!({})));

    let listed = next(&mut turns).await;
    let list = result_of(&listed.request, "list");
    let text = list.to_string();
    assert!(text.contains("reply_model") && text.contains("route_model"));
    assert!(text.contains("\"model\":\"fast\"") || text.contains("\"model\": \"fast\""));
    assert!(!text.contains("fixture-api-key"));
    assert!(!text.contains("Test provider"));
    listed.send(support::tool(
        "read_config",
        "read",
        json!({"key":"reply_model"}),
    ));

    let read = next(&mut turns).await;
    assert_eq!(
        result_of(&read.request, "read")["value"],
        json!({"provider":"test","model":"test"})
    );
    read.send(support::tool(
        "edit_config",
        "reject",
        json!({"key":"reply_model","value":{"provider":"test","model":"missing","name":"hidden"}}),
    ));

    let rejected = next(&mut turns).await;
    let rejection = result_of(&rejected.request, "reject");
    assert_eq!(rejection["code"], "invalid_tool");
    assert!(!rejection.to_string().contains("fixture-api-key"));
    assert!(record(&seen, "builtin_config").is_empty());
    assert!(record(&seen, "configuration_changed").is_empty());
    rejected.send(support::tool(
        "read_config",
        "still",
        json!({"key":"reply_model"}),
    ));

    let unchanged = next(&mut turns).await;
    assert_eq!(
        result_of(&unchanged.request, "still")["value"]["model"],
        "test"
    );
    unchanged.send(support::tool(
        "edit_config",
        "reply",
        json!({"key":"reply_model","value":{"provider":"test","model":"fast"}}),
    ));

    let reply = next(&mut turns).await;
    assert_eq!(
        result_of(&reply.request, "reply")["value"],
        json!({"provider":"test","model":"fast"})
    );
    assert!(
        requests.try_recv().is_err(),
        "the running task kept its model"
    );
    support::until(|| {
        record(&seen, "builtin_config").is_empty()
            && record(&seen, "configuration_changed").len() == 1
    })
    .await;
    reply.send(support::tool(
        "edit_config",
        "route",
        json!({"key":"route_model","value":{"provider":"test","model":"test"}}),
    ));

    let route = next(&mut turns).await;
    assert_eq!(result_of(&route.request, "route")["value"]["model"], "test");
    support::until(|| record(&seen, "configuration_changed").len() == 2).await;
    let saved = orchestrator.saved_configuration().await.unwrap();
    assert_eq!(saved.models.overrides["reply"].model, "fast");
    assert_eq!(saved.models.overrides["route"].model, "test");
    assert_eq!(
        orchestrator
            .config()
            .models
            .selected("reply")
            .unwrap()
            .model,
        "fast"
    );
    assert_eq!(
        orchestrator
            .config()
            .models
            .selected("route")
            .unwrap()
            .model,
        "test"
    );
    route.send(support::tool("list_directory", "dir", json!({"path":"."})));

    let directory = next(&mut turns).await;
    let names = result_of(&directory.request, "dir")["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| entry["name"].as_str().unwrap().to_owned())
        .collect::<Vec<_>>();
    assert!(names.contains(&"笔记".to_owned()));
    assert!(names.iter().all(|name| !name.contains("sqlite")));
    directory.send(support::tool(
        "search_files",
        "found",
        json!({"pattern":"*.txt"}),
    ));

    let found = next(&mut turns).await;
    let found_text = result_of(&found.request, "found").to_string();
    assert!(found_text.contains("笔记/说明.txt"));
    assert!(!found_text.contains("configuration.sqlite3"));
    found.send(support::tool(
        "read_file",
        "bad",
        json!({"path":"../secret.txt"}),
    ));

    let bad = next(&mut turns).await;
    assert_eq!(result_of(&bad.request, "bad")["code"], "invalid_path");
    bad.send(support::tool(
        "read_file",
        "page",
        json!({"path":"笔记/说明.txt","offset":1,"limit":1}),
    ));

    let page_turn = next(&mut turns).await;
    let page = result_of(&page_turn.request, "page");
    assert_eq!(page["lines"][0], "第二行");
    assert_eq!(page["truncated"], true);
    std::fs::write(dir.path().join("config-items.toml"), "not toml [[[").unwrap();
    page_turn.send(support::tool("list_config", "broken", json!({})));

    let broken = next(&mut turns).await;
    assert_eq!(
        result_of(&broken.request, "broken")["code"],
        "invalid_configuration"
    );
    assert_eq!(
        orchestrator
            .saved_configuration()
            .await
            .unwrap()
            .models
            .overrides["reply"]
            .model,
        "fast"
    );
    broken.answer("kept");
    terminal(&orchestrator, id).await;
    assert_eq!(orchestrator.task(id).unwrap().state, TaskState::Completed);
    let retag = tokio::time::timeout(Duration::from_secs(5), requests.recv())
        .await
        .expect("finished main did not retag with the saved route model")
        .unwrap();
    assert_eq!(retag["model"], "test");
    assert!(retag.to_string().contains("Assign topic tags"));

    orchestrator.input("next".into()).await.unwrap();
    let mut saw_route = false;
    let mut main = None;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(8);
    while main.is_none() {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        let request = tokio::time::timeout(remaining, requests.recv())
            .await
            .expect("later task did not reach the edited model")
            .unwrap();
        if request.to_string().contains("Assign topic tags") {
            assert_eq!(request["model"], "test");
            saw_route = true;
        } else {
            main = Some(request);
        }
    }
    let main = main.unwrap();
    assert!(saw_route);
    assert_eq!(main["model"], "fast");
    let body = main.to_string();
    assert!(body.contains("next"));
    assert!(body.contains("list_config"));
    assert!(!body.contains("fixture-api-key"));

    orchestrator.shutdown().await.unwrap();
    stop.cancel();
    server.abort();
}

#[tokio::test]
async fn subtasks_still_return_receipts_without_builtin_tools() {
    let dir = tempfile::tempdir().unwrap();
    let (orchestrator, mut turns) = fixture(dir.path(), None).await;
    let mut events = orchestrator.subscribe();
    orchestrator.input("delegate".into()).await.unwrap();
    let id = primary(&orchestrator).await;
    let parent = next(&mut turns).await;
    assert!(BUILTIN.iter().all(|name| has_tool(&parent.request, name)));
    assert!(has_tool(&parent.request, "create_subtask"));
    parent.send(support::tool(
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
    assert!(child.request.tools.iter().all(|tool| {
        tool.name != "speak"
            && tool.name != "create_subtask"
            && !BUILTIN.contains(&tool.name.as_str())
    }));
    let receipt = result_of(&parent.request, "child");
    assert_eq!(receipt["accepted"], true);
    let child_id: Uuid = serde_json::from_value(receipt["task_id"].clone()).unwrap();
    child.answer("child result");
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            match events.recv().await {
                Ok(event) if event["kind"] == "event_routed" => {
                    assert_eq!(event["primary_task_id"], id.to_string());
                    break;
                }
                Ok(_) | Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
                Err(error) => panic!("{error}"),
            }
        }
    })
    .await
    .unwrap();
    assert_eq!(
        orchestrator.task(child_id).unwrap().state,
        TaskState::Completed
    );
    parent.answer("parent step");
    let continued = next(&mut turns).await;
    assert_eq!(primary(&orchestrator).await, id);
    assert!(continued.request.messages.iter().any(|message| {
        matches!(message, ModelMessage::ExecutionContext(value)
            if value["subtask_completed"]["task_id"] == child_id.to_string())
    }));
    continued.answer("combined");
    terminal(&orchestrator, id).await;
    assert_eq!(orchestrator.task(id).unwrap().state, TaskState::Completed);
    orchestrator.shutdown().await.unwrap();
}

#[tokio::test]
async fn main_uses_a_static_model_whitelist_until_the_catalog_changes() {
    let dir = tempfile::tempdir().unwrap();
    let (base_url, mut requests, stop, server) = provider().await;
    std::fs::write(
        dir.path().join("system-prompt.toml"),
        "system = 'builtin'\n",
    )
    .unwrap();
    std::fs::write(
        dir.path().join("config-items.toml"),
        r#"
[[item]]
key = "reply_model"
description = "回复模型"
edit = "select"
options = [{provider = "test", model = "fast"}, {provider = "test", model = "extra"}]

[[item]]
key = "route_model"
description = "分流模型"
edit = "select"
options_from = "models"
"#,
    )
    .unwrap();
    let (orchestrator, mut turns) = start(dir.path(), Some(&base_url), &["fast", "extra"]).await;
    orchestrator.input("静态白名单".into()).await.unwrap();
    let id = primary(&orchestrator).await;
    let first = next(&mut turns).await;
    first.send(support::tool("list_config", "list", json!({})));

    let listed = next(&mut turns).await;
    let list = result_of(&listed.request, "list");
    assert!(!list.to_string().contains("fixture-api-key"));
    assert!(!list.to_string().contains("Test provider"));
    let reply = list["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["key"] == "reply_model")
        .unwrap();
    assert!(reply.get("options_from").is_none());
    assert_eq!(
        reply["options"]
            .as_array()
            .unwrap()
            .iter()
            .map(|option| option["model"].as_str().unwrap())
            .collect::<Vec<_>>(),
        ["fast", "extra"]
    );
    listed.send(support::tool(
        "edit_config",
        "reject",
        json!({"key":"reply_model","value":{"provider":"test","model":"test"}}),
    ));

    let rejected = next(&mut turns).await;
    assert_eq!(
        result_of(&rejected.request, "reject")["code"],
        "invalid_tool"
    );
    rejected.send(support::tool(
        "edit_config",
        "save",
        json!({"key":"reply_model","value":{"provider":"test","model":"fast"}}),
    ));

    let saved = next(&mut turns).await;
    assert_eq!(
        result_of(&saved.request, "save")["value"],
        json!({"provider":"test","model":"fast"})
    );
    saved.send(support::tool(
        "read_config",
        "read",
        json!({"key":"reply_model"}),
    ));

    let read = next(&mut turns).await;
    assert_eq!(
        result_of(&read.request, "read")["value"],
        json!({"provider":"test","model":"fast"})
    );
    let mut config = orchestrator.config();
    config.models.providers[0]
        .models
        .retain(|model| model.id != "fast");
    config.models.overrides.insert(
        "reply".into(),
        ModelReference {
            provider: "test".into(),
            model: "extra".into(),
        },
    );
    orchestrator.update_configuration(config).await.unwrap();
    read.send(support::tool("list_config", "again", json!({})));

    let again = next(&mut turns).await;
    let reply = result_of(&again.request, "again")["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["key"] == "reply_model")
        .unwrap()
        .clone();
    assert_eq!(
        reply["options"],
        json!([{"provider":"test","model":"extra"}])
    );
    again.send(support::tool(
        "edit_config",
        "stale",
        json!({"key":"reply_model","value":{"provider":"test","model":"fast"}}),
    ));

    let stale = next(&mut turns).await;
    assert_eq!(result_of(&stale.request, "stale")["code"], "invalid_tool");
    stale.send(support::tool(
        "read_config",
        "current",
        json!({"key":"reply_model"}),
    ));
    let current = next(&mut turns).await;
    assert_eq!(
        result_of(&current.request, "current")["value"],
        json!({"provider":"test","model":"extra"})
    );
    current.answer("kept");
    terminal(&orchestrator, id).await;
    let retag = tokio::time::timeout(Duration::from_secs(5), requests.recv())
        .await
        .expect("finished main did not retag")
        .unwrap();
    assert_eq!(retag["model"], "test");
    orchestrator.shutdown().await.unwrap();
    stop.cancel();
    server.abort();
}
