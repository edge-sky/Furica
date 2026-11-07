//! ACP adapter fixture using the Orchestrator-facing preparation and acknowledgement contract.
use furica_executor::{
    Error, Result,
    sessions::{AcpSession, Answer, Question, Run, Session, SessionManager},
};
use uuid::Uuid;
#[path = "observations.rs"]
mod observations;
pub use observations::*;

pub struct ExecutionDriver {
    manager: SessionManager,
    session_id: Uuid,
}

impl ExecutionDriver {
    pub async fn connect(manager: SessionManager, session_id: Uuid) -> Result<Self> {
        if manager.session(session_id).is_err() {
            let mut session = Session::new();
            session.id = session_id;
            manager.add_session(session)?;
        }
        Ok(Self {
            manager,
            session_id,
        })
    }
    fn owner(&self, id: Uuid) -> Result<()> {
        if self.session_id == id {
            Ok(())
        } else {
            Err(Error::State("foreign session".into()))
        }
    }
    fn acknowledge(&self) -> Result<()> {
        while let Some((sequence, _)) = self.manager.pending_messages()? {
            self.manager.acknowledge_messages(sequence)?;
        }
        Ok(())
    }
    pub async fn prepare(
        &mut self,
        session_id: Uuid,
        call_id: &str,
        prompt: String,
    ) -> Result<Run> {
        self.owner(session_id)?;
        let agent = &self.manager.agents()[0];
        self.manager.prepare_selected(
            session_id,
            call_id,
            &agent.id,
            &agent.workspaces[0].id,
            prompt,
        )
    }

    pub async fn start(&mut self, session_id: Uuid, call_id: &str, prompt: String) -> Result<Run> {
        let run = self.prepare(session_id, call_id, prompt).await?;
        while let Some((sequence, _)) = self.manager.pending_messages()? {
            self.manager.acknowledge_messages(sequence)?;
        }
        self.manager.run(run.id)
    }
    pub async fn continue_task(
        &mut self,
        session_id: Uuid,
        call_id: &str,
        acp_id: Uuid,
        prompt: String,
    ) -> Result<Run> {
        self.owner(session_id)?;
        let run = self
            .manager
            .prepare_continue(session_id, call_id, acp_id, prompt)?;
        self.acknowledge()?;
        self.manager.run(run.id)
    }
    pub async fn answer(
        &mut self,
        session_id: Uuid,
        question_id: Uuid,
        answer: Answer,
    ) -> Result<Question> {
        self.owner(session_id)?;
        self.manager.answer(session_id, question_id, answer)
    }
    pub async fn cancel(&mut self, session_id: Uuid, acp_id: Uuid) -> Result<Run> {
        self.owner(session_id)?;
        self.manager.cancel_run(session_id, acp_id)
    }
    pub async fn close(&mut self, session_id: Uuid, acp_id: Uuid) -> Result<AcpSession> {
        self.owner(session_id)?;
        self.manager.close(session_id, acp_id)
    }
}
