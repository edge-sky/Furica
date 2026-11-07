//! Business orchestration, context assembly and persistence for Furica.
//! Embedded clients and the loopback HTTP facade share the same application use cases.
pub mod bootstrap;
pub mod configuration;
pub mod facade;
pub mod infrastructure;
pub mod prompts;
mod voice;

pub use facade::application::Orchestrator;
pub use infrastructure::components::Components;

pub use facade::error::{Error, Result};
