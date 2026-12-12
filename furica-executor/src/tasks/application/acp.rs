//! Drive the Agent on the scheduler worker and forward updates on the same task id.
use super::*;
use crate::conversation::{Conversation, RunState};

pub(super) async fn execute(
    id: Uuid,
    conversation: Conversation,
    operation: AcpOperation,
    callback: &dyn TaskCallback,
) -> Result<TaskResult> {
    match operation {
        AcpOperation::Status { run_id } => Ok(TaskResult::AcpStatus {
            run_id,
            state: conversation.run(run_id)?.state,
        }),
        AcpOperation::PublicHistory { run_id } => {
            let text = conversation
                .agent_history(run_id)
                .await?
                .iter()
                .filter(|v| v["sessionUpdate"] == "agent_message_chunk")
                .filter_map(|v| v["content"]["text"].as_str())
                .flat_map(str::chars)
                .take(8192)
                .collect();
            Ok(TaskResult::AgentReply { run_id, text })
        }
        AcpOperation::History { run_id } => Ok(TaskResult::AgentHistory {
            run_id,
            updates: conversation.agent_history(run_id).await?,
        }),
        AcpOperation::Run { .. } => {
            let (send, mut receive) = tokio::sync::mpsc::unbounded_channel();
            let invocation = conversation.execute_prepared(id, send);
            tokio::pin!(invocation);
            let outcome = loop {
                tokio::select! {
                    biased;
                    Some(update) = receive.recv() => callback.event(id, TaskEvent::Acp(update)).await?,
                    result = &mut invocation => break result?,
                }
            };
            while let Ok(update) = receive.try_recv() {
                callback.event(id, TaskEvent::Acp(update)).await?;
            }
            Ok(TaskResult::Acp {
                run_id: id,
                state: outcome.state,
                summary: outcome.summary,
                error: outcome.error,
            })
        }
    }
}

pub(super) fn terminal(response: TaskResult) -> (TaskState, Option<TaskResult>, Option<String>) {
    let TaskResult::Acp { state, error, .. } = &response else {
        unreachable!()
    };
    let (state, error) = match state {
        RunState::Completed => (TaskState::Completed, None),
        RunState::Cancelled => (TaskState::Cancelled, None),
        _ => (
            TaskState::Failed,
            Some(error.clone().unwrap_or_else(|| "agent task failed".into())),
        ),
    };
    (state, Some(response), error)
}
