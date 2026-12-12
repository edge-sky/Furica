use super::{Router, domain::Purpose};
use crate::Result;
use furica_executor::conversation::JournalData;
use furica_executor::tasks::{AcpOperation, TaskResult};
use serde_json::Value;

impl Router {
    pub async fn agent_history(self: &std::sync::Arc<Self>, id: uuid::Uuid) -> Result<Vec<Value>> {
        self.accepting()?;
        let task = self
            .submit_acp(AcpOperation::History { run_id: id }, Purpose::History)
            .await?;
        match self.wait_routed_task(task).await {
            Ok(TaskResult::AgentHistory { updates, .. }) => Ok(updates),
            _ => Err(crate::Error::retryable(
                "agent_history_unavailable",
                "无法从原 Agent 读取记录，请检查 Agent 是否可用、支持 session/load 且仍保留该记录",
            )),
        }
    }

    pub async fn page(
        &self,
        tag: Option<String>,
        resource: String,
        offset: usize,
        limit: usize,
    ) -> Result<Value> {
        self.flush().await?;
        self.database(move |store| store.page(tag, &resource, offset, limit))
            .await
    }
    pub async fn query(&self) -> Result<JournalData> {
        self.flush().await?;
        self.database(|store| store.context()).await
    }
}
