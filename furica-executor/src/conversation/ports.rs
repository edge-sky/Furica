//! The ACP adapter owns protocol framing and transport cleanup.
//! A scheduled task drives a single invocation and returns its updates to the Router.

use async_trait::async_trait;
use serde_json::Value;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use super::domain::{AgentInvocation, Answer, QuestionDraft, QuestionState, RunOutcome};

use crate::Result;

#[derive(Clone, Debug)]
pub enum ExecutionInput {
    /// Start the single run after its protocol handshake.
    Prompt { run_id: Uuid, prompt: String },
    /// Answer one agent request on its original JSON-RPC request.
    Answer { question_id: Uuid, answer: Answer },
    /// Cancel the round, never the session.
    CancelRun { run_id: Uuid },
    /// Close the session after confirming an in-flight round is stopped.
    Close,
}

#[derive(Clone, Debug)]
pub enum ExecutionEvent {
    /// Remote cleanup failed; the connection is draining before process cleanup.
    CloseFailed {
        error: String,
    },
    Opened {
        session_id: String,
        agent_id: String,
    },
    Update {
        run_id: Uuid,
        update: Value,
    },
    RunFinished {
        run_id: Uuid,
        outcome: RunOutcome,
    },
    QuestionAsked {
        question: QuestionDraft,
    },
    QuestionResolved {
        question_id: Uuid,
        state: QuestionState,
    },
}

/// Live, run-scoped events. Raw Agent updates stay in the adapter's history.
#[derive(Clone, Debug)]
pub enum AcpUpdate {
    Progress,
    Question(Box<super::Question>),
    Resolved { question_id: Uuid },
}

/// Open a fresh agent invocation, deliver answers through the original request handles
/// and close the remote context when the run ends. Implementations may share processes.
/// Dropping the future initiates cleanup. Cancellation after dispatch requires agent confirmation.
#[async_trait]
pub trait Executor: Send + Sync {
    fn agent_id(&self) -> &str;
    /// A configured alternate may have opened a session requested from this binding.
    fn has_fallback(&self, _agent_id: &str) -> bool {
        false
    }

    /// Program shutdown only. Stop accepting work and await all owned processes.
    /// Conversation shutdown deliberately does not call this method.
    async fn shutdown(&self) -> Result<()> {
        Ok(())
    }

    /// Read agent-owned history without submitting a prompt.
    async fn load_history(
        &self,
        _agent_id: &str,
        _workspace: &std::path::Path,
        _session_id: &str,
    ) -> Result<Vec<Value>> {
        Err(crate::Error::Protocol(
            "agent does not support session/load".into(),
        ))
    }

    async fn execute_run(
        &self,
        session: AgentInvocation,
        inputs: mpsc::UnboundedReceiver<ExecutionInput>,
        events: mpsc::Sender<ExecutionEvent>,
        cancel: CancellationToken,
    ) -> Result<()>;
}
