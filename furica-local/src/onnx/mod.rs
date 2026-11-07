//! Shared CPU ONNX loading for local adapters. Model-specific tensor contracts,
//! preprocessing, cancellation and decoding remain with each capability.
pub use ort;
pub use ort::session::Session;
use ort::{execution_providers::CPUExecutionProvider, session::builder::SessionBuilder};
use std::path::Path;

fn builder(intra_threads: usize) -> ort::Result<SessionBuilder> {
    if !(1..=64).contains(&intra_threads) {
        return Err(ort::Error::new(
            "ONNX intra_threads must be between 1 and 64",
        ));
    }
    Session::builder()?
        .with_execution_providers([CPUExecutionProvider::default().build()])?
        .with_intra_threads(intra_threads)?
        .with_inter_threads(1)
}

/// Load a local model without downloading any model assets.
pub fn load_file(path: impl AsRef<Path>, intra_threads: usize) -> ort::Result<Session> {
    builder(intra_threads)?.commit_from_file(path)
}

/// Load bundled model bytes. The returned session owns its model state.
pub fn load_bytes(bytes: &[u8], intra_threads: usize) -> ort::Result<Session> {
    builder(intra_threads)?.commit_from_memory(bytes)
}
