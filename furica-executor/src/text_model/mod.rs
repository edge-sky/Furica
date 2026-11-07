//! Text generation contracts, validated streaming and complete-result collection.
mod application;
mod domain;
mod ports;
pub(crate) use application::validate_request;
pub use application::{generate, generate_stream, generate_with_events};
pub use domain::*;
pub(crate) use domain::{json_size, message_size};
pub use ports::{ModelRequest, ModelStream, TextModel};
