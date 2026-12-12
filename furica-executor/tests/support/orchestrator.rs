use furica_executor::{
    Result,
    conversation::{Conversation, Run},
};

pub trait OrchestratorExecution {
    fn prepare_start(&self, key: &str, prompt: String) -> Result<Run>;
    fn start(&self, key: &str, prompt: String) -> Result<Run>;
}
impl OrchestratorExecution for Conversation {
    fn prepare_start(&self, key: &str, prompt: String) -> Result<Run> {
        submit_run(self, key, prompt)
    }
    fn start(&self, key: &str, prompt: String) -> Result<Run> {
        let run = self.prepare_start(key, prompt)?;
        self.snapshot()?.validate()?;
        acknowledge_all(self)?;
        self.run(run.id)
    }
}
#[path = "observations.rs"]
mod observations;
pub use observations::*;

pub fn acknowledge_all(manager: &Conversation) -> Result<()> {
    while let Some((sequence, _)) = manager.pending_messages()? {
        manager.acknowledge_messages(sequence)?;
    }
    Ok(())
}
