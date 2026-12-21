use super::TaskState;
use crate::{
    Result,
    text_model::{ModelEvent, ModelMessage, ModelRequest, ModelResponse, TextModel, ToolCall},
};
use async_trait::async_trait;
use serde_json::Value;
use std::{sync::Arc, time::Duration};
use uuid::Uuid;

pub enum AcpOperation {
    Run {
        request_key: String,
        agent_id: String,
        workspace_id: String,
        prompt: String,
        tags: crate::conversation::TopicTags,
    },
    Status {
        run_id: Uuid,
    },
    /// Only the Agent's public text can enter a model-facing task or its durable receipt.
    PublicHistory {
        run_id: Uuid,
    },
    History {
        run_id: Uuid,
    },
}

/// A text task may resolve additional messages through its callback at execution time.
pub enum TaskRequest {
    Acp {
        conversation: crate::conversation::Conversation,
        operation: AcpOperation,
    },
    Generate {
        request: ModelRequest,
        model: Arc<dyn TextModel>,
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
    Acp {
        run_id: Uuid,
        state: crate::conversation::RunState,
        summary: String,
        error: Option<String>,
    },
    AcpStatus {
        run_id: Uuid,
        state: crate::conversation::RunState,
    },
    AgentReply {
        run_id: Uuid,
        text: String,
    },
    AgentHistory {
        run_id: Uuid,
        /// Raw history belongs to its requesting client and is never journaled.
        #[serde(skip)]
        updates: Vec<Value>,
    },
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
    Acp(crate::conversation::AcpUpdate),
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
    /// Called once after terminal delivery, including when a terminal callback failed.
    fn settled(&self, _task_id: Uuid, _snapshot: &super::TaskSnapshot) {}
    /// Submit a tool request to the Router. The current exchange receives the tool result.
    async fn tool_request(
        &self,
        _task_id: Uuid,
        _call: ToolCall,
        _history: &[ModelMessage],
    ) -> Result<Value> {
        Err(crate::Error::State("no tool request receiver".into()))
    }
    /// Resolve an input at execution time. None denotes the initial input.
    /// Return history followed by the target, or no messages for self-contained tasks and withdrawn inputs.
    async fn load_context(
        &self,
        _input: Option<Uuid>,
        _available_messages: usize,
        _available_bytes: usize,
    ) -> Result<Vec<ModelMessage>> {
        Ok(Vec::new())
    }
    /// Format direct user steering for the model while keeping the recorded text intact.
    fn steering_prompt(&self, text: String, _created_at_ms: u64) -> Result<String> {
        Ok(text)
    }
    /// Let the caller assemble newly available context at the steering boundary.
    async fn steering_context(&self, _task_id: Uuid) -> Result<Option<Value>> {
        Ok(None)
    }
}
