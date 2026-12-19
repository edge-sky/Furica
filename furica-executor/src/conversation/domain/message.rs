use crate::text_model::ModelMessage;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

pub type TopicTags = std::collections::BTreeSet<String>;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum MessageRole {
    User,
    Assistant,
    System,
    Tool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum MessageSource {
    UserText,
    UserVoice { stt: Option<String> },
    Model { source: String },
    Tool { name: Option<String> },
    System,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum MessageState {
    Streaming,
    Complete,
    Interrupted,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum MessageContent {
    /// Includes tool arguments and opaque provider continuation data.
    Model(ModelMessage),
    System(String),
    ToolResult(Uuid),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MessageCategory {
    UserInput,
    Event,
    ExecutionResult,
    #[default]
    Record,
}

/// The Router's committed choice. Replaying a journal record must preserve it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MessageRoute {
    // Older journals keep their original queue receipts and already displayed outputs.
    #[serde(alias = "main", alias = "output")]
    Direct,
    Wait,
    Ignore,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Message {
    #[serde(default)]
    pub category: MessageCategory,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub route: Option<MessageRoute>,
    #[serde(default)]
    pub tags: TopicTags,
    pub id: Uuid,
    pub source_message_id: Option<String>,
    /// Global journal order, independent of timestamps.
    pub sequence: u64,
    pub role: MessageRole,
    pub source: MessageSource,
    pub content: MessageContent,
    pub state: MessageState,
    pub created_at_ms: u64,
    pub updated_at_ms: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ToolCallState {
    Pending,
    Running,
    Completed,
    Failed,
    Cancelled,
    Interrupted,
}
impl ToolCallState {
    pub fn is_terminal(self) -> bool {
        matches!(
            self,
            Self::Completed | Self::Failed | Self::Cancelled | Self::Interrupted
        )
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ToolCall {
    pub id: Uuid,
    pub source_call_id: String,
    pub name: Option<String>,
    pub title: Option<String>,
    pub kind: Option<String>,
    pub input: Option<Value>,
    pub output: Option<Value>,
    pub content: Vec<Value>,
    pub locations: Vec<Value>,
    pub state: ToolCallState,
    pub created_at_ms: u64,
    pub updated_at_ms: u64,
}

/// Local memory limit per complete message, independent of protocol chunk sizes.
pub const MAX_MESSAGE_BYTES: usize = 4 * 1024 * 1024;
