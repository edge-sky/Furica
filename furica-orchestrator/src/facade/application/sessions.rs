use crate::{Orchestrator, Result};
use furica_executor::sessions::{Session, SessionData};
use serde_json::Value;
use uuid::Uuid;

impl Orchestrator {
    pub(super) async fn create_session(&self) -> Result<Session> {
        self.accepting()?;
        let state = self.state.lock().await;
        self.usable(&state)?;
        let session = self.database(|store| store.create_session()).await?;
        self.emit(serde_json::json!({"kind":"sessions_changed"}));
        Ok(session)
    }
    pub async fn session_status(&self, id: Uuid) -> Result<Value> {
        self.flush().await?;
        let session = self.database(move |store| store.session(id)).await?;
        Ok(serde_json::json!({"session":session}))
    }
    pub async fn page(
        &self,
        owner: Option<Uuid>,
        resource: String,
        offset: usize,
        limit: usize,
    ) -> Result<Value> {
        // A read observes all business messages already produced by the current runtime.
        self.flush().await?;
        self.database(move |store| store.page(owner, &resource, offset, limit))
            .await
    }
    /// Explicit diagnostic/export query. HTTP pagination never loads this full value.
    pub async fn query(&self) -> Result<SessionData> {
        self.flush().await?;
        let data = self
            .database(|store| {
                let mut data = SessionData::default();
                for id in store.session_ids()? {
                    let mut context = store.context(id)?;
                    data.sessions.append(&mut context.sessions);
                    data.messages.append(&mut context.messages);
                    data.acp_sessions.append(&mut context.acp_sessions);
                    data.runs.append(&mut context.runs);
                    data.tool_calls.append(&mut context.tool_calls);
                    data.questions.append(&mut context.questions);
                }
                Ok(data)
            })
            .await?;
        Ok(data)
    }
}
