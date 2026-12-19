//! Orchestrator data values and relationship validation; no storage or migration code.
use super::super::domain::*;
use super::state::model_role;
use crate::{Error, Result};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use uuid::Uuid;

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct JournalData {
    pub messages: Vec<Message>,
    pub runs: Vec<Run>,
    pub tool_calls: Vec<ToolCall>,
}

impl JournalData {
    pub fn validate(&self) -> Result<()> {
        fn unique(ids: impl Iterator<Item = Uuid>) -> Result<()> {
            let mut seen = HashSet::new();
            for id in ids {
                if id.is_nil() || !seen.insert(id) {
                    return Err(Error::Config("nil or duplicate data id".into()));
                }
            }
            Ok(())
        }
        unique(self.messages.iter().map(|x| x.id))?;
        unique(self.runs.iter().map(|x| x.id))?;
        unique(self.tool_calls.iter().map(|x| x.id))?;

        let mut sequences = HashSet::new();
        for m in &self.messages {
            let bytes = match &m.content {
                MessageContent::Model(message) => crate::text_model::message_size(message),
                MessageContent::System(text) => text.len(),
                _ => 0,
            };
            if bytes > MAX_MESSAGE_BYTES {
                return Err(Error::Config(
                    "message content exceeds the local limit".into(),
                ));
            }
            if m.sequence == 0 || !sequences.insert(m.sequence) {
                return Err(Error::Config("invalid global message sequence".into()));
            }
            let valid = match &m.content {
                MessageContent::Model(v) => m.role == model_role(v),
                MessageContent::System(_) => m.role == MessageRole::System,
                MessageContent::ToolResult(id) => {
                    m.role == MessageRole::Tool && self.tool_calls.iter().any(|t| t.id == *id)
                }
            };
            if !valid {
                return Err(Error::Config(
                    "message role or content does not match its context".into(),
                ));
            }
        }
        let mut requests = HashSet::new();
        for r in &self.runs {
            if r.agent_id.is_empty()
                || !r.workspace.is_absolute()
                || !requests.insert(&r.request_key)
                || r.request_key.is_empty()
                || r.session_id.as_ref().is_some_and(|id| id.trim().is_empty())
            {
                return Err(Error::Config("invalid agent invocation metadata".into()));
            }
        }
        for t in &self.tool_calls {
            if t.source_call_id.is_empty() {
                return Err(Error::Config("invalid main tool call".into()));
            }
        }
        Ok(())
    }
}
