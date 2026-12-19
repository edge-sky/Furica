use furica_executor::conversation::{AgentLimits, Conversation, JournalEvent};
use std::time::Duration;
use tokio::sync::broadcast;
use uuid::Uuid;

pub fn limits() -> AgentLimits {
    AgentLimits {
        max_agent_connections: 2,
        max_runs: 8,
        question_timeout: Duration::from_secs(5),
    }
}

pub async fn wait_run(manager: &Conversation, run_id: Uuid) -> furica_executor::conversation::Run {
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            let run = manager.run(run_id).unwrap();
            if run.state.is_terminal() {
                return run;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("run reaches a terminal state")
}

pub async fn wait_until(mut condition: impl FnMut() -> bool) {
    tokio::time::timeout(Duration::from_secs(3), async {
        while !condition() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("condition becomes true")
}

pub async fn next_matching(
    events: &mut broadcast::Receiver<JournalEvent>,
    predicate: impl Fn(&JournalEvent) -> bool,
) -> JournalEvent {
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            let event = events.recv().await.expect("task event stream");
            if predicate(&event) {
                return event;
            }
        }
    })
    .await
    .expect("matching task event")
}

pub fn submit_run(
    manager: &Conversation,
    key: &str,
    prompt: String,
) -> furica_executor::Result<furica_executor::conversation::Run> {
    use furica_executor::tasks::*;
    struct Sink;
    #[async_trait::async_trait]
    impl TaskCallback for Sink {
        async fn event(&self, _id: Uuid, _event: TaskEvent) -> furica_executor::Result<()> {
            Ok(())
        }
    }
    let agent = &manager.agents()[0];
    let id = TaskScheduler::new(1)?.submit(
        TaskRequest::Acp {
            conversation: manager.clone(),
            operation: AcpOperation::Run {
                request_key: key.to_owned(),
                agent_id: agent.id.clone(),
                workspace_id: agent.workspaces[0].id.clone(),
                prompt,
                tags: Default::default(),
            },
        },
        std::sync::Arc::new(Sink),
    )?;
    manager.run(id)
}
