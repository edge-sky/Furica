//! Main conversation records and one-shot agent execution.
mod application;
pub mod domain;
pub mod ports;
pub use application::{AgentBinding, AgentLimits, Conversation, JournalData, WorkspaceOption};
pub use domain::*;
pub use ports::{AcpUpdate, ExecutionEvent, ExecutionInput, Executor};
