//! Background completion is a Router input. Background tasks never own user output.
use super::*;
use furica_executor::{
    conversation::{MessageCategory, MessageSource, TopicTags},
    tasks::{TaskSnapshot, TaskState},
    text_model::ModelMessage,
};

#[derive(serde::Serialize)]
struct BackgroundCompleted {
    parent_task_id: Uuid,
    task_tags: TopicTags,
    task_id: Uuid,
    #[serde(skip_serializing_if = "Option::is_none")]
    run_id: Option<Uuid>,
    state: TaskState,
    result: Value,
    error: Option<String>,
}

/// Exclude incomplete tool exchanges while retaining later user requests and context.
/// The full execution journal remains in storage.
pub(super) fn complete_context(history: Vec<ModelMessage>) -> Vec<ModelMessage> {
    let mut pending = std::collections::HashSet::new();
    let mut batch = Vec::new();
    let mut excluded = std::collections::HashSet::new();
    for (index, message) in history.iter().enumerate() {
        if matches!(message, ModelMessage::User(_) | ModelMessage::Assistant(_))
            && !pending.is_empty()
        {
            excluded.extend(batch.drain(..));
            pending.clear();
        }
        match message {
            ModelMessage::Assistant(assistant) => {
                for call in assistant.tool_calls() {
                    if pending.is_empty() {
                        batch.push(index);
                    }
                    pending.insert(call.call_id.as_str());
                }
            }
            ModelMessage::ToolResult { call_id, .. } => {
                if pending.remove(call_id.as_str()) {
                    batch.push(index);
                    if pending.is_empty() {
                        batch.clear();
                    }
                } else {
                    excluded.insert(index);
                }
            }
            _ => (),
        }
    }
    excluded.extend(batch);
    history
        .into_iter()
        .enumerate()
        .filter_map(|(index, message)| (!excluded.contains(&index)).then_some(message))
        .collect()
}

impl Router {
    pub(super) async fn create_subtask(
        self: &Arc<Self>,
        parent: Uuid,
        prompt: String,
        title: Option<String>,
        mut context: Vec<ModelMessage>,
        tags: TopicTags,
    ) -> Result<Uuid> {
        self.accepting()?;
        let manager = self.main_context().await?;
        context.push(ModelMessage::User(prompt));
        let instructions = format!(
            "{}\nThis is a background subtask. Return its result to the parent through completion routing. Do not address the user directly.",
            self.components
                .current()
                .instructions
                .as_deref()
                .unwrap_or("")
        );
        let task = self
            .submit_model_task_with_title(
                Purpose::Subtask { parent },
                context,
                Some(instructions),
                Some((manager, tags)),
                None,
                title,
            )
            .await?;
        Ok(task.id)
    }

    pub(super) async fn background_completed(
        self: &Arc<Self>,
        purpose: Purpose,
        id: Uuid,
        snapshot: TaskSnapshot,
        task_tags: TopicTags,
    ) -> Result<()> {
        let (key, parent, run_id) = match purpose {
            Purpose::Subtask { parent } => ("subtask_completed", parent, None),
            Purpose::Acp { parent } => ("acp_completed", parent, Some(id)),
            Purpose::Query { parent, run_id } => ("acp_query_completed", parent, Some(run_id)),
            _ => return Err(Error::conflict()),
        };
        let event = BackgroundCompleted {
            parent_task_id: parent,
            task_tags,
            task_id: id,
            run_id,
            state: snapshot.state,
            result: public_result(&snapshot),
            error: snapshot.error,
        };
        self.accept_message(
            MessageSource::System,
            MessageCategory::Event,
            ModelMessage::ExecutionContext(json!({(key):event})),
            None,
            None,
        )
        .await
    }
}
