//! Orchestrator playback contract and actual playback completion calculation.

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlaybackPosition {
    pub item_id: String,
    pub content_index: u32,
    pub played_ms: u32,
}

#[derive(Clone, Debug)]
pub struct PlaybackChunk {
    pub generation: u64,
    pub position: PlaybackPosition,
    pub sample_rate: u32,
    pub samples: Vec<i16>,
}

/// Orchestrators must clear playback when this generation changes and ignore chunks from
/// previous generations, even if their event subscriber has lagged.
#[derive(Clone, Copy, Debug)]
pub struct PlaybackState {
    pub generation: u64,
    pub active: bool,
}
