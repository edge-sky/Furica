//! Business orchestration, context assembly and persistence for Furica.
pub mod attention;
pub mod bootstrap;
pub mod configuration;
pub mod facade;
pub mod infrastructure;
pub mod memory;
pub mod prompts;
mod router;
mod voice;
mod workspace;

pub use facade::application::Orchestrator;
pub use infrastructure::components::Components;

pub use facade::error::{Error, Result};
