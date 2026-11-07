use crate::{Error, Result};
use furica_local::vad::VadConfig;
use serde::{Deserialize, Serialize};
use std::time::Duration;

/// Tuning for the built-in detector, independent of STT provider selection.
#[derive(Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct VadSettings {
    pub speech_threshold: f64,
    pub silence_threshold: f64,
    pub min_speech_ms: u64,
    pub min_silence_ms: u64,
}

impl Default for VadSettings {
    fn default() -> Self {
        let config = VadConfig::default();
        Self {
            speech_threshold: 0.5,
            silence_threshold: 0.35,
            min_speech_ms: config.min_speech.as_millis() as u64,
            min_silence_ms: config.min_silence.as_millis() as u64,
        }
    }
}

impl VadSettings {
    pub(crate) fn validate(&self) -> Result<()> {
        let speech = self.speech_threshold as f32;
        let silence = self.silence_threshold as f32;
        for (valid, field, message) in [
            (
                self.speech_threshold.is_finite() && speech > 0.0 && speech < 1.0,
                "speech.vad.speech_threshold",
                "起声阈值须大于 0 且小于 1。",
            ),
            (
                self.silence_threshold.is_finite() && silence > 0.0 && silence < speech,
                "speech.vad.silence_threshold",
                "结束阈值须大于 0 且小于起声阈值。",
            ),
            (
                (1..=1000).contains(&self.min_speech_ms),
                "speech.vad.min_speech_ms",
                "起声确认须为 1–1000 毫秒。",
            ),
            (
                (1..=5000).contains(&self.min_silence_ms),
                "speech.vad.min_silence_ms",
                "停顿等待须为 1–5000 毫秒。",
            ),
        ] {
            if !valid {
                return Err(Error::new(400, "invalid_vad", message).with_field(field));
            }
        }
        Ok(())
    }

    pub(crate) fn config(&self) -> VadConfig {
        VadConfig {
            speech_threshold: self.speech_threshold as f32,
            silence_threshold: self.silence_threshold as f32,
            min_speech: Duration::from_millis(self.min_speech_ms),
            min_silence: Duration::from_millis(self.min_silence_ms),
        }
    }
}
