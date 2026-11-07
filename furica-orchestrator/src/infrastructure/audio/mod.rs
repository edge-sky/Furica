//! Bounded PCM segmentation for the Orchestrator audio ingress.
mod output;
use furica_executor::{Error, Result};
use furica_local::vad::{FRAME_SAMPLES, SileroVad, VadConfig, VadEvent};
pub(crate) use output::AudioQueue;
pub use output::AudioReceiver;
use std::collections::VecDeque;

pub(crate) enum Boundary {
    Started,
    Ended(Vec<i16>),
}

pub(crate) struct Segmenter {
    vad: SileroVad,
    pending: Vec<i16>,
    retained: VecDeque<i16>,
    base: u64,
    position: u64,
    start: Option<u64>,
    max_samples: usize,
    onset_samples: u64,
    endpoint_samples: usize,
}

impl Segmenter {
    pub(crate) fn new(max_samples: usize, config: VadConfig) -> Result<Self> {
        let frame_samples = |duration: std::time::Duration| {
            (duration.as_nanos() * 16_000).div_ceil(1_000_000_000 * FRAME_SAMPLES as u128) as usize
                * FRAME_SAMPLES
        };
        let onset_samples = frame_samples(config.min_speech) as u64;
        let endpoint_samples = frame_samples(config.min_silence);
        let vad = SileroVad::builtin(config)
            .map_err(|_| Error::Config("unable to load Silero VAD".into()))?;
        Ok(Self {
            vad,
            pending: Vec::new(),
            retained: VecDeque::new(),
            base: 0,
            position: 0,
            start: None,
            max_samples,
            onset_samples,
            endpoint_samples,
        })
    }
    pub(crate) fn process(&mut self, samples: &[i16]) -> Result<Vec<Boundary>> {
        let mut output = Vec::new();
        for &sample in samples {
            self.pending.push(sample);
            if self.pending.len() != FRAME_SAMPLES {
                continue;
            }
            self.retained.extend(self.pending.iter().copied());
            let boundary = self
                .vad
                .process(&self.pending)
                .map_err(|_| Error::Protocol("VAD inference failed".into()))?
                .event;
            self.pending.clear();
            self.position = self
                .position
                .checked_add(FRAME_SAMPLES as u64)
                .ok_or_else(|| Error::Audio("VAD position exhausted".into()))?;
            match boundary {
                Some(VadEvent::SpeechStarted { start_sample }) => {
                    if start_sample < self.base {
                        return Err(Error::Protocol("VAD onset no longer buffered".into()));
                    }
                    self.start = Some(start_sample);
                    output.push(Boundary::Started);
                }
                Some(VadEvent::SpeechEnded { end_sample }) => {
                    let start = self
                        .start
                        .take()
                        .ok_or_else(|| Error::Protocol("VAD endpoint without onset".into()))?;
                    if start < self.base || end_sample <= start || end_sample > self.position {
                        return Err(Error::Protocol("invalid VAD offsets".into()));
                    }
                    let pcm = self
                        .retained
                        .iter()
                        .skip((start - self.base) as usize)
                        .take((end_sample - start) as usize)
                        .copied()
                        .collect();
                    output.push(Boundary::Ended(pcm));
                }
                None => (),
            }
            let keep_from = self
                .start
                .unwrap_or(self.position.saturating_sub(self.onset_samples));
            while self.base < keep_from {
                self.retained.pop_front();
                self.base += 1;
            }
            // Confirmation buffers follow the configured durations, including
            // onset candidates and trailing silence beyond the utterance limit.
            if self.retained.len()
                > (self.max_samples + self.endpoint_samples).max(self.onset_samples as usize)
            {
                return Err(Error::Busy("VAD utterance limit"));
            }
        }
        Ok(output)
    }
}

#[cfg(test)]
mod tests;
