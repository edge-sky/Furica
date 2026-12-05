//! Background completion is a Router input. Background tasks never own user output.
use super::*;
use furica_executor::{
    sessions::{MessageCategory, MessageSource},
    tasks::TaskState,
    text_model::ModelMessage,
};

#[derive(serde::Serialize)]
struct SubtaskCompleted {
    parent_task_id: Uuid,
    task_id: Uuid,
    session_id: Uuid,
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

impl Orchestrator {
    pub(super) async fn create_subtask(
        self: &Arc<Self>,
        parent: Uuid,
        owner: Uuid,
        prompt: String,
        mut context: Vec<ModelMessage>,
    ) -> Result<Uuid> {
        self.accepting()?;
        let manager = self.routed_context(owner).await?;
        context.push(ModelMessage::User(prompt));
        let instructions = format!(
            "{}\nThis is a background subtask. Return its result to the parent through completion routing. Do not address the user directly.",
            self.components
                .current()
                .instructions
                .as_deref()
                .unwrap_or("")
        );
        let id = self
            .submit_model_task(
                Some(owner),
                "subtask",
                context,
                Some(instructions),
                Some(manager),
                None,
            )
            .await?;
        let host = self.clone();
        self.observe_subtask(parent, owner, id, move |event| async move {
            host.route_subtask_event(event).await
        })?;
        Ok(id)
    }

    fn observe_subtask<F>(
        self: &Arc<Self>,
        parent: Uuid,
        owner: Uuid,
        id: Uuid,
        on_complete: impl FnOnce(SubtaskCompleted) -> F + Send + 'static,
    ) -> Result<()>
    where
        F: std::future::Future<Output = Result<()>> + Send,
    {
        let mut status = self.routing.scheduler.subscribe(id)?;
        let orchestrator = self.clone();
        let cancelled = self.components.current().cancelled.clone();
        tokio::spawn(async move {
            let snapshot = loop {
                let snapshot = status.borrow_and_update().clone();
                if snapshot.state.is_terminal() {
                    break snapshot;
                }
                if status.changed().await.is_err() {
                    return;
                }
            };
            if cancelled.is_cancelled() {
                return;
            }
            let public = super::super::projection::task_view(id, &snapshot);
            let event = SubtaskCompleted {
                parent_task_id: parent,
                task_id: id,
                session_id: owner,
                state: snapshot.state,
                result: public["result"].clone(),
                error: snapshot.error,
            };
            if deliver(on_complete, event).await.is_err() && !cancelled.is_cancelled() {
                orchestrator
                    .emit(json!({"kind":"error","code":"subtask_routing_failed","task_id":id}));
            }
        });
        Ok(())
    }

    async fn route_subtask_event(self: &Arc<Self>, event: SubtaskCompleted) -> Result<()> {
        let event = serde_json::to_value(event).map_err(|_| Error::conflict())?;
        self.accept_message(
            MessageSource::System,
            MessageCategory::Event,
            ModelMessage::ExecutionContext(json!({"subtask_completed":event})),
            None,
        )
        .await
    }
}
