use crate::{Error, Result};

/// Sequence numbers must increase within the submitted audio stream.
/// Callers must apply AEC and resample before passing frames to the executor.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AudioFrame {
    pub sequence: u64,
    pub sample_rate: u32,
    pub samples: Vec<i16>,
}

impl AudioFrame {
    pub fn validate(&self, sample_rate: u32) -> Result<()> {
        if self.sample_rate != sample_rate {
            return Err(Error::Audio(
                "sample rate does not match the executor".into(),
            ));
        }
        if self.samples.is_empty() || self.samples.len() > sample_rate as usize / 5 {
            return Err(Error::Audio(
                "frames must contain 0–200 ms of nonempty PCM".into(),
            ));
        }
        Ok(())
    }

    pub fn pcm_bytes(&self) -> Vec<u8> {
        self.samples
            .iter()
            .flat_map(|sample| sample.to_le_bytes())
            .collect()
    }
}
