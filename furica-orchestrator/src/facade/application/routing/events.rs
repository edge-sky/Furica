//! Background completion is a Router input. Background tasks never own user output.
use super::*;
use furica_executor::{
    sessions::{MessageSource, MessageState, SessionState},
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
    ) -> Result<Uuid> {
        self.accepting()?;
        let manager = self.routed_context(owner).await?;
        let mut context = complete_context(manager.main_history(owner)?);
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
            )
            .await?;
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
            if orchestrator.route_subtask_event(event).await.is_err() && !cancelled.is_cancelled() {
                orchestrator
                    .emit(json!({"kind":"error","code":"subtask_routing_failed","task_id":id}));
            }
        });
        Ok(id)
    }

    async fn route_subtask_event(self: &Arc<Self>, event: SubtaskCompleted) -> Result<()> {
        self.accepting()?;
        let owner = event.session_id;
        let manager = self.routed_context(owner).await?;
        let event = serde_json::to_value(event).map_err(|_| Error::conflict())?;
        manager.append_message(
            owner,
            MessageSource::System,
            ModelMessage::ExecutionContext(json!({"subtask_completed":event})),
            MessageState::Complete,
        )?;
        self.receive_messages(&manager).await?;
        self.emit(json!({"kind":"subtask_completed","event":event}));
        if manager.session(owner)?.state != SessionState::Active {
            return Ok(());
        }
        let mut context = complete_context(manager.main_history(owner)?);
        let current = self.primary_task()?;
        context.push(ModelMessage::ExecutionContext(json!({"event":event,
            "primary_task":current.as_ref().map(|p| json!({"task_id":p.task_id.get(),"session_id":p.owner}))})));
        let decision = self.internal("event", context).await?;
        let decision: Value = serde_json::from_str(decision.trim()).map_err(|_| invalid_event())?;
        let action = decision
            .get("action")
            .and_then(Value::as_str)
            .ok_or_else(invalid_event)?;
        if action == "ignore" && decision.as_object().is_some_and(|o| o.len() == 1) {
            return Ok(());
        }
        if !matches!(action, "steer" | "reply") || decision.as_object().is_none_or(|o| o.len() != 2)
        {
            return Err(invalid_event());
        }
        let instruction = decision
            .get("instruction")
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty() && s.len() <= 65536)
            .ok_or_else(invalid_event)?;
        let _admission = self.routing.ingress.lock().await;
        self.accepting()?;
        let supplement = json!({"subtask_completed":event,"router_instruction":instruction});
        if let Some(primary) = self.primary_task()? {
            let id = *primary.task_id.get().ok_or_else(Error::conflict)?;
            match self.routing.scheduler.steer_context(id, supplement.clone()) {
                Ok(()) => {
                    self.emit(json!({"kind":"event_routed","task_id":event["task_id"],"action":"steer","primary_task_id":id}));
                    return Ok(());
                }
                Err(furica_executor::Error::State(_) | furica_executor::Error::NotFound(_)) => {
                    let _ = self.wait_routed_task(id, Some(primary.owner)).await;
                }
                Err(error) => return Err(error.into()),
            }
        }
        self.interrupt_output().await?;
        let serial = self
            .routing
            .locks
            .lock()
            .await
            .entry(owner)
            .or_insert_with(|| Arc::new(Mutex::new(())))
            .clone();
        let guard = serial.lock_owned().await;
        if manager.session(owner)?.state != SessionState::Active {
            return Ok(());
        }
        let mut context = complete_context(manager.main_history(owner)?);
        context.push(ModelMessage::ExecutionContext(supplement));
        let temporary = self
            .database(move |store| store.routing_sessions())
            .await?
            .iter()
            .any(|(s, _, temp)| s.id == owner && *temp);
        let purpose = if temporary { "clarify" } else { "reply" };
        let instructions = if temporary {
            Some(self.router_prompt("clarify").await?)
        } else {
            self.components.current().instructions.clone()
        };
        let id = self
            .submit_model_task(Some(owner), purpose, context, instructions, Some(manager))
            .await?;
        self.observe_primary(id, owner, temporary, guard);
        Ok(())
    }
}

fn invalid_event() -> Error {
    Error::new(
        503,
        "invalid_event_decision",
        "router returned an invalid event decision",
    )
}
