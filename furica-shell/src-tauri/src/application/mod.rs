mod configuration;
mod history;
mod lifecycle;
mod tasks;
#[cfg(test)]
mod tests;
mod voice;

use furica_orchestrator::Orchestrator;
use serde_json::{Value, json};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use tauri::{AppHandle, Emitter, State};
use tokio::{sync::Mutex, task::JoinHandle};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

pub struct ShellState {
    pub orchestrator: Arc<Orchestrator>,
    // Only physical voice resources, configuration replacement and exit share
    // this gate. Orchestrator owns admission and concurrency for its own use cases.
    gate: Mutex<()>,
    #[allow(clippy::type_complexity)]
    voice: Mutex<Option<(CancellationToken, JoinHandle<Result<(), String>>)>>,
    stopping: AtomicBool,
    pub stopped: AtomicBool,
    pub events_stop: CancellationToken,
}

fn orchestrator_error(error: furica_orchestrator::Error) -> String {
    format!("{}: {}", error.code, error.message)
}

fn id(args: &Value, key: &str) -> Result<Uuid, String> {
    text(args, key)?
        .parse()
        .map_err(|_| format!("无效的 {key}"))
}

fn text(args: &Value, key: &str) -> Result<String, String> {
    args[key]
        .as_str()
        .map(str::to_owned)
        .ok_or_else(|| format!("缺少 {key}"))
}

fn pagination(args: &Value) -> Result<(usize, usize), String> {
    let offset = match args.get("offset") {
        None => 0,
        Some(value) => value
            .as_u64()
            .ok_or("无效的分页偏移")?
            .try_into()
            .map_err(|_| "分页偏移过大")?,
    };
    let limit = match args.get("limit") {
        None => 50,
        Some(value) => value
            .as_u64()
            .filter(|n| (1..=200).contains(n))
            .ok_or("每页数量必须为 1–200")? as usize,
    };
    Ok((offset, limit))
}

impl ShellState {
    fn accepting(&self) -> Result<(), String> {
        if self.stopping.load(Ordering::Acquire) {
            Err("客户端正在退出".into())
        } else {
            Ok(())
        }
    }

    /// IPC adapter over Orchestrator use cases. No session attribution or task policy
    /// lives in Shell; query values reuse Orchestrator's existing presentation contract.
    async fn dispatch(&self, operation: &str, args: Value) -> Result<Value, Value> {
        self.accepting()?;
        match operation {
            "health" => {
                let mut health = self.orchestrator.health().await;
                health["voice_input_paused"] = json!(crate::platform::MacAudio::capture_paused());
                Ok(health)
            }
            "pending_questions" => self
                .orchestrator
                .pending_questions()
                .await
                .map_err(orchestrator_error)
                .map_err(Value::String),
            "attention_items" => self
                .orchestrator
                .attention_items()
                .await
                .map_err(orchestrator_error)
                .map_err(Value::String),
            "background_tasks" => self
                .orchestrator
                .background_tasks()
                .await
                .map_err(orchestrator_error)
                .map_err(Value::String),
            "ignore_attention" => {
                self.orchestrator
                    .ignore_attention(id(&args, "id")?)
                    .await
                    .map_err(orchestrator_error)?;
                Ok(Value::Null)
            }
            "answer_question" => {
                let answer = serde_json::from_value(args["answer"].clone())
                    .map_err(|_| "无效的 Agent 答复")?;
                self.orchestrator
                    .answer_question(id(&args, "run_id")?, id(&args, "question_id")?, answer)
                    .await
                    .map_err(orchestrator_error)?;
                Ok(Value::Null)
            }
            "agent_history" => self
                .orchestrator
                .agent_history(id(&args, "run_id")?)
                .await
                .map(Value::Array)
                .map_err(orchestrator_error)
                .map_err(Value::String),
            "messages" | "runs" | "tool-calls" => {
                history::page(&self.orchestrator, operation, &args)
                    .await
                    .map_err(Value::String)
            }
            "tasks" | "task" | "task_cancel" | "task_steering" | "task_forget" => {
                tasks::call(&self.orchestrator, operation, &args)
                    .await
                    .map_err(Value::String)
            }
            "input" => {
                self.orchestrator
                    .input(text(&args, "text")?)
                    .await
                    .map_err(orchestrator_error)?;
                Ok(Value::Null)
            }
            "interrupt" => {
                self.orchestrator
                    .interrupt()
                    .await
                    .map_err(orchestrator_error)?;
                Ok(Value::Null)
            }
            "configuration"
            | "configuration_active"
            | "configuration_save"
            | "configuration_reload" => self.configuration(operation, args).await,
            _ => Err("未知操作".into()),
        }
    }
}

#[tauri::command]
pub async fn orchestrator_call(
    state: State<'_, Arc<ShellState>>,
    app: AppHandle,
    operation: String,
    args: Value,
) -> Result<Value, Value> {
    match operation.as_str() {
        "acp_registry" | "acp_registry_connect" => {
            use crate::platform::acp::registry;
            use tauri::Manager;
            state.accepting()?;
            let root = std::env::var_os("FURICA_DATA_DIR")
                .map(std::path::PathBuf::from)
                .unwrap_or(app.path().app_data_dir().map_err(|e| e.to_string())?)
                .join("acp-agents");
            tokio::task::spawn_blocking(move || {
                if operation == "acp_registry" {
                    registry::list()
                } else {
                    registry::connect(&root, &text(&args, "id")?, &text(&args, "version")?)
                }
            })
            .await
            .map_err(|e| e.to_string())?
            .map_err(|e| Value::String(e.to_string()))
        }
        "voice_pause" | "voice_resume" => {
            let _gate = state.gate.lock().await;
            state.accepting()?;
            let channel = text(&args, "channel_id")?;
            if state.orchestrator.health().await["voice_channel_id"].as_str()
                != Some(channel.as_str())
            {
                return Err("语音通道已变更".into());
            }
            crate::platform::MacAudio::pause_capture(operation == "voice_pause")?;
            Ok(Value::Null)
        }
        "voice_start" | "voice_stop" => {
            let _gate = state.gate.lock().await;
            state.accepting()?;
            if operation == "voice_start" {
                state.start_voice(app).await?;
            } else {
                state.stop_voice().await?;
            }
            Ok(Value::Null)
        }
        _ => state.dispatch(&operation, args).await,
    }
}
