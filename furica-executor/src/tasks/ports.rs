use super::TaskState;
use crate::{
    Result,
    playback::PlaybackPosition,
    text_model::{ModelEvent, ModelMessage, ModelRequest, ModelResponse, TextModel, ToolCall},
};
use async_trait::async_trait;
use serde_json::Value;
use std::{sync::Arc, time::Duration};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

/// A text task may resolve additional messages through its callback at execution time.
pub enum TaskRequest {
    Generate {
        request: ModelRequest,
        model: Arc<dyn TextModel>,
        tools: Option<Arc<dyn TaskTools>>,
        max_messages: usize,
        max_context_bytes: usize,
        max_rounds: usize,
        timeout: Duration,
    },
    Transcribe {
        utterance: crate::stt::Utterance,
        model: Arc<dyn crate::stt::Stt>,
        max_utterance: Duration,
        max_text_bytes: usize,
        timeout: Duration,
    },
    Synthesize {
        text: String,
        model: Arc<dyn crate::tts::Tts>,
        sample_rate: u32,
        max_audio: Duration,
        max_text_bytes: usize,
        timeout: Duration,
    },
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub enum TaskResult {
    Model(ModelResponse),
    Transcript(String),
    SpeechFinished,
    /// Output was stopped independently of cancellation of the complete request.
    SpeechInterrupted {
        played_ms: u32,
    },
}

#[derive(Clone, Debug)]
pub enum TaskEvent {
    State(TaskState),
    Model(ModelEvent),
    /// Queued steering records were saved; the next model call uses them.
    SteeringApplied,
    /// A complete execution record. Orchestrator must save it and acknowledge its sequence.
    Record {
        sequence: u64,
        message: ModelMessage,
    },
    Audio(crate::tts::SynthesizedAudio),
    Result(TaskResult),
    Error(String),
}

#[async_trait]
pub trait TaskCallback: Send + Sync {
    async fn event(&self, task_id: Uuid, event: TaskEvent) -> Result<()>;
    /// Resolve an input at execution time. None denotes the initial input.
    /// Return optional history followed by the target, or an empty vector for a self-contained task.
    async fn load_context(
        &self,
        _input: Option<Uuid>,
        _available_messages: usize,
        _available_bytes: usize,
    ) -> Result<Vec<ModelMessage>> {
        Ok(Vec::new())
    }
    /// Let the caller assemble newly available context at the steering boundary.
    async fn steering_context(&self, _task_id: Uuid) -> Result<Option<Value>> {
        Ok(None)
    }
}

/// Tool side effects and actual platform feedback belong to the supplied capability.
#[async_trait]
pub trait TaskTools: Send + Sync {
    async fn invoke(&self, call: ToolCall, cancel: CancellationToken) -> Result<Value>;
    async fn invoke_with_context(
        &self,
        call: ToolCall,
        cancel: CancellationToken,
        _history: &[ModelMessage],
    ) -> Result<Value> {
        self.invoke(call, cancel).await
    }
    async fn playback(&self, _position: PlaybackPosition) -> Result<()> {
        Err(crate::Error::State(
            "task has no playback capability".into(),
        ))
    }
}
