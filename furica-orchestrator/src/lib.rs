//! Business orchestration, context assembly and persistence for Furica.
pub mod bootstrap;
pub mod configuration;
pub mod facade;
pub mod infrastructure;
pub mod prompts;
pub mod router;
mod voice;

pub use facade::application::Orchestrator;
pub use infrastructure::components::Components;

pub use facade::error::{Error, Result};
