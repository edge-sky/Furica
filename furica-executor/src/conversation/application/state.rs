//! Canonical conversation records and coalesced change notifications.
use super::super::domain::*;
use super::data::JournalData;
use crate::{Error, Result, text_model::ModelMessage};
use serde_json::Value;
use std::{
    collections::{HashSet, VecDeque},
    sync::{Mutex, MutexGuard},
};
use tokio::sync::watch;
use uuid::Uuid;

pub(super) struct Memory {
    data: Mutex<JournalData>,
    changes: watch::Sender<u64>,
    // Ordered, acknowledged delivery is separate from lossy UI notifications.
    pending: Mutex<DeliveryQueue>,
}
struct DeliveryQueue {
    generated: u64,
    acknowledged: u64,
    groups: VecDeque<(u64, Vec<JournalEvent>)>,
}
impl Memory {
    pub fn new(mut data: JournalData) -> Result<Self> {
        data.validate()?;
        // Imported records do not recreate process handles or execution effects.
        for r in &mut data.runs {
            if !r.state.is_terminal() {
                r.interrupt("execution is not attached; reconcile effects before retrying".into());
            }
        }
        for m in &mut data.messages {
            if m.state == MessageState::Streaming {
                m.state = MessageState::Interrupted;
                m.updated_at_ms = now_ms();
            }
        }
        for t in &mut data.tool_calls {
            if !t.state.is_terminal() {
                t.state = ToolCallState::Interrupted;
                t.updated_at_ms = now_ms();
            }
        }
        // Complete orphaned main-model tool exchanges with an explicit failure,
        // never by replaying their side effects.
        let missing: Vec<_> = data
            .tool_calls
            .iter()
            .filter(|t| {
                !data
                    .messages
                    .iter()
                    .any(|m| matches!(m.content,MessageContent::ToolResult(id) if id==t.id))
            })
            .map(|t| t.id)
            .collect();
        for id in missing {
            let t = data
                .tool_calls
                .iter_mut()
                .find(|t| t.id == id)
                .expect("known call");
            if t.output.is_none() {
                t.output = Some(
                    serde_json::json!({"error":"tool result unavailable after context import"}),
                );
            }
            push_message(
                &mut data,
                None,
                MessageRole::Tool,
                MessageSource::Tool { name: None },
                MessageContent::ToolResult(id),
                MessageState::Complete,
                (MessageCategory::Record, TopicTags::default()),
            )?;
        }
        let initial = context_messages(&data);
        let mut pending = VecDeque::new();
        let sequence = u64::from(!initial.is_empty());
        if sequence != 0 {
            pending.push_back((sequence, initial));
        }
        let (changes, _) = watch::channel(sequence);
        Ok(Self {
            data: Mutex::new(data),
            changes,
            pending: Mutex::new(DeliveryQueue {
                generated: sequence,
                acknowledged: 0,
                groups: pending,
            }),
        })
    }
    fn lock(&self) -> Result<MutexGuard<'_, JournalData>> {
        self.data
            .lock()
            .map_err(|_| Error::State("conversation journal lock poisoned".into()))
    }
    #[cfg(test)]
    pub fn snapshot(&self) -> Result<JournalData> {
        Ok(self.lock()?.clone())
    }
    pub fn pending_messages(&self) -> Result<Option<(u64, Vec<JournalEvent>)>> {
        Ok(self
            .pending
            .lock()
            .map_err(|_| Error::State("message delivery lock poisoned".into()))?
            .groups
            .front()
            .cloned())
    }
    pub fn acknowledge_messages(&self, sequence: u64) -> Result<()> {
        let mut pending = self
            .pending
            .lock()
            .map_err(|_| Error::State("message delivery lock poisoned".into()))?;
        if sequence <= pending.acknowledged {
            return Ok(());
        }
        if pending.groups.front().map(|v| v.0) != Some(sequence) {
            return Err(Error::State(
                "message acknowledgement is out of order".into(),
            ));
        }
        pending.groups.pop_front();
        pending.acknowledged = sequence;
        Ok(())
    }
    pub fn subscribe(&self) -> watch::Receiver<u64> {
        self.changes.subscribe()
    }
    pub fn change<T>(
        &self,
        f: impl FnOnce(&mut JournalData, &mut Vec<JournalEvent>) -> Result<T>,
    ) -> Result<T> {
        let mut pending = self
            .pending
            .lock()
            .map_err(|_| Error::State("message delivery lock poisoned".into()))?;
        // Never evict unacknowledged messages. Orchestrator must continuously receive this queue.
        let sequence = pending
            .generated
            .checked_add(1)
            .ok_or_else(|| Error::State("delivery sequence exhausted".into()))?;
        let mut data = self.lock()?;
        let mut events = Vec::new();
        let result = f(&mut data, &mut events)?;
        if !events.is_empty() {
            pending.generated = sequence;
            pending.groups.push_back((sequence, events));
            self.changes.send_replace(sequence);
        }
        Ok(result)
    }
    pub fn get_run(&self, id: Uuid) -> Result<Run> {
        self.lock()?
            .runs
            .iter()
            .find(|s| s.id == id)
            .cloned()
            .ok_or_else(|| missing(id))
    }
    pub fn find_run_by_request(&self, key: &str) -> Result<Option<Run>> {
        Ok(self
            .lock()?
            .runs
            .iter()
            .find(|r| r.request_key == key)
            .cloned())
    }
    pub fn recent_runs(&self, limit: usize) -> Result<Vec<Run>> {
        if limit == 0 || limit > 1000 {
            return Err(Error::Config("invalid run limit".into()));
        }
        Ok(self
            .lock()?
            .runs
            .iter()
            .rev()
            .take(limit)
            .cloned()
            .collect())
    }
    pub fn update_run(&self, id: Uuid, f: impl FnOnce(&mut Run)) -> Result<Run> {
        self.change(|d, events| {
            let r = d
                .runs
                .iter_mut()
                .find(|r| r.id == id)
                .ok_or_else(|| missing(id))?;
            f(r);
            r.updated_at_ms = now_ms();
            let result = r.clone();

            events.push(JournalEvent::RunChanged {
                run: result.clone(),
            });

            Ok(result)
        })
    }
    pub fn main_history(&self) -> Result<Vec<ModelMessage>> {
        let d = self.lock()?;
        let mut records: Vec<_> = d
            .messages
            .iter()
            .filter(|m| m.state == MessageState::Complete)
            .collect();
        records.sort_by_key(|m| m.sequence);
        let mut out = Vec::new();
        for m in records {
            match &m.content {
                MessageContent::Model(v) => out.push(v.clone()),
                MessageContent::ToolResult(id) => {
                    let t = d
                        .tool_calls
                        .iter()
                        .find(|t| t.id == *id)
                        .ok_or_else(|| missing(*id))?;
                    out.push(ModelMessage::ToolResult {
                        call_id: t.source_call_id.clone(),
                        result: t.output.clone().unwrap_or(Value::Null),
                    });
                }
                _ => {}
            }
        }
        Ok(out)
    }
    pub fn append_model(
        &self,
        source: MessageSource,
        message: ModelMessage,
        state: MessageState,
        source_id: Option<String>,
        tags: TopicTags,
        category: MessageCategory,
    ) -> Result<Message> {
        if crate::text_model::message_size(&message) > MAX_MESSAGE_BYTES {
            return Err(Error::Busy("message content"));
        }
        self.change(|d, events| {
            next_sequence(d)?;
            if let ModelMessage::Assistant(a) = &message {
                let mut ids = HashSet::new();
                for call in a.tool_calls() {
                    if !ids.insert(&call.call_id)
                        || d.tool_calls.iter().any(|t| {
                            t.source_call_id == call.call_id
                                && t.output.is_none()
                                && !t.state.is_terminal()
                        })
                    {
                        return Err(Error::Protocol("duplicate main-context tool call".into()));
                    }
                }
            }
            let role = model_role(&message);
            let content = match message {
                ModelMessage::Assistant(a) => {
                    let first_tool = d.tool_calls.len();
                    for c in a.tool_calls() {
                        let now = now_ms();
                        d.tool_calls.push(ToolCall {
                            id: Uuid::new_v4(),
                            source_call_id: c.call_id.clone(),
                            name: Some(c.name.clone()),
                            title: None,
                            kind: None,
                            input: Some(c.arguments.clone()),
                            output: None,
                            content: vec![],
                            locations: vec![],
                            state: ToolCallState::Pending,
                            created_at_ms: now,
                            updated_at_ms: now,
                        });
                    }
                    events.extend(
                        d.tool_calls[first_tool..]
                            .iter()
                            .cloned()
                            .map(JournalEvent::ToolCallRecorded),
                    );
                    MessageContent::Model(ModelMessage::Assistant(a))
                }
                ModelMessage::ToolResult { call_id, result } => {
                    let t = d
                        .tool_calls
                        .iter_mut()
                        .rev()
                        .find(|t| t.source_call_id == call_id && t.output.is_none())
                        .ok_or_else(|| {
                            Error::Protocol("unknown main-context tool result".into())
                        })?;
                    t.state = if result.get("error").is_some() {
                        ToolCallState::Failed
                    } else {
                        ToolCallState::Completed
                    };
                    t.output = Some(result);
                    t.updated_at_ms = now_ms();
                    events.push(JournalEvent::ToolCallRecorded(t.clone()));
                    MessageContent::ToolResult(t.id)
                }
                other => MessageContent::Model(other),
            };
            let message =
                push_message(d, source_id, role, source, content, state, (category, tags))?;
            events.push(JournalEvent::MessageRecorded(message.clone()));

            Ok(message)
        })
    }
    pub fn annotate_message(
        &self,
        id: Uuid,
        category: MessageCategory,
        tags: std::collections::BTreeSet<String>,
    ) -> Result<()> {
        self.label_message(id, category, tags, None)
    }
    pub fn label_message(
        &self,
        id: Uuid,
        category: MessageCategory,
        tags: TopicTags,
        route: Option<MessageRoute>,
    ) -> Result<()> {
        self.change(|data, events| {
            let message = data
                .messages
                .iter_mut()
                .find(|m| m.id == id)
                .ok_or_else(|| missing(id))?;
            if message.route.is_some() && message.route != route {
                return Err(Error::State("message already routed".into()));
            }
            message.route = route;
            message.category = category;
            if route == Some(MessageRoute::Ignore) && category == MessageCategory::Event {
                // Keep only the routing receipt so replay cannot resurrect the discarded event.
                message.content =
                    MessageContent::Model(ModelMessage::ExecutionContext(Value::Null));
                message.tags.clear();
            } else {
                message.tags.extend(tags);
            }
            events.push(JournalEvent::MessageRecorded(message.clone()));
            Ok(())
        })
    }
}

pub(super) fn model_role(m: &ModelMessage) -> MessageRole {
    match m {
        ModelMessage::User(_) => MessageRole::User,
        ModelMessage::Assistant(_) => MessageRole::Assistant,
        _ => MessageRole::Tool,
    }
}
fn push_message(
    d: &mut JournalData,
    source_id: Option<String>,
    role: MessageRole,
    source: MessageSource,
    content: MessageContent,
    state: MessageState,
    (category, tags): (MessageCategory, TopicTags),
) -> Result<Message> {
    let sequence = next_sequence(d)?;
    let now = now_ms();
    let message = Message {
        category,
        route: None,
        tags,
        id: Uuid::new_v4(),
        source_message_id: source_id,
        sequence,
        role,
        source,
        content,
        state,
        created_at_ms: now,
        updated_at_ms: now,
    };
    d.messages.push(message.clone());

    Ok(message)
}
pub(super) fn missing(id: Uuid) -> Error {
    Error::NotFound(id.to_string())
}

pub(super) fn next_sequence(d: &JournalData) -> Result<u64> {
    d.messages
        .iter()
        .map(|m| m.sequence)
        .max()
        .unwrap_or(0)
        .checked_add(1)
        .ok_or_else(|| Error::State("message sequence exhausted".into()))
}

/// A orchestrator-provided context is emitted once after runtime recovery normalization.
fn context_messages(data: &JournalData) -> Vec<JournalEvent> {
    data.messages
        .iter()
        .cloned()
        .map(JournalEvent::MessageRecorded)
        .chain(
            data.runs
                .iter()
                .cloned()
                .map(|run| JournalEvent::RunChanged { run }),
        )
        .chain(
            data.tool_calls
                .iter()
                .cloned()
                .map(JournalEvent::ToolCallRecorded),
        )
        .collect()
}
