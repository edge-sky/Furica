//! Prompt construction used during Orchestrator context assembly, before Executor execution.
//! Callers choose the scene and supply values; this module constructs text only.
pub mod application;
pub mod ports;

pub use application::{TemplateStrategy, render_router, render_system, render_template};
pub use ports::PromptStrategy;
