//! ACP adapter fixture using the Orchestrator-facing preparation and acknowledgement contract.
use furica_executor::{
    Result,
    conversation::{Answer, Conversation, Question, Run},
};
use uuid::Uuid;
#[path = "observations.rs"]
mod observations;
pub use observations::*;

pub struct ExecutionDriver {
    manager: Conversation,
}

impl ExecutionDriver {
    pub fn new(manager: Conversation) -> Self {
        Self { manager }
    }
    pub async fn prepare(&mut self, call_id: &str, prompt: String) -> Result<Run> {
        submit_run(&self.manager, call_id, prompt)
    }

    pub async fn start(&mut self, call_id: &str, prompt: String) -> Result<Run> {
        let run = self.prepare(call_id, prompt).await?;
        while let Some((sequence, _)) = self.manager.pending_messages()? {
            self.manager.acknowledge_messages(sequence)?;
        }
        self.manager.run(run.id)
    }
    pub async fn answer(&mut self, question_id: Uuid, answer: Answer) -> Result<Question> {
        self.manager.answer(question_id, answer)
    }
    pub async fn cancel(&mut self, acp_id: Uuid) -> Result<Run> {
        self.manager.cancel_run(acp_id)
    }
}
