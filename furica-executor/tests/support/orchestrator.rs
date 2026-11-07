use furica_executor::{
    Result,
    sessions::{Run, Session, SessionManager},
};
use uuid::Uuid;

// Internal use-case fixture. Adapter protocol tests use the public execution capability.
pub trait OrchestratorExecution {
    fn start(&self, session_id: Uuid, call_id: &str, prompt: String) -> Result<Run>;
    fn continue_task(
        &self,
        session_id: Uuid,
        call_id: &str,
        acp_id: Uuid,
        prompt: String,
    ) -> Result<Run>;
}
impl OrchestratorExecution for SessionManager {
    fn start(&self, session_id: Uuid, call_id: &str, prompt: String) -> Result<Run> {
        if self.session(session_id).is_err() {
            let mut s = Session::new();
            s.id = session_id;
            self.add_session(s)?;
        }
        let r = self.prepare_start(session_id, call_id, prompt)?;
        let saved = self.snapshot()?;
        saved.validate()?;
        acknowledge_all(self)?;
        self.run(r.id)
    }
    fn continue_task(
        &self,
        session_id: Uuid,
        call_id: &str,
        acp_id: Uuid,
        prompt: String,
    ) -> Result<Run> {
        let r = self.prepare_continue(session_id, call_id, acp_id, prompt)?;
        let saved = self.snapshot()?;
        saved.validate()?;
        acknowledge_all(self)?;
        self.run(r.id)
    }
}
#[path = "observations.rs"]
mod observations;
pub use observations::*;

pub fn acknowledge_all(manager: &SessionManager) -> Result<()> {
    while let Some((sequence, _)) = manager.pending_messages()? {
        manager.acknowledge_messages(sequence)?;
    }
    Ok(())
}
