//! Session-independent task execution and provider capability contracts.
//! Orchestrator supplies models, tools, assembled context and callbacks.
#![doc = include_str!("../README.md")]

pub mod audio;
pub mod conversation;
pub mod error;
pub mod playback;
pub mod stt;
pub mod tasks;
pub mod text_model;
pub mod tts;

pub use error::{Error, Result};

// Record and ACP state tests inspect crate-private recovery details.
#[cfg(test)]
extern crate self as furica_executor;
#[cfg(test)]
#[path = "../tests/behavior/mod.rs"]
mod behavior;
