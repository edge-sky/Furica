//! Continuous orchestrator audio ingress. Each VAD segment is recognized by a Executor task;
//! recognition and reply tasks never block capture or playback delivery.
use super::*;
use crate::infrastructure::audio::{Boundary, Segmenter};
use furica_executor::{audio::AudioFrame, stt::Utterance};
use tokio::sync::mpsc;

impl Orchestrator {
    pub async fn open_voice_input(self: &Arc<Self>, owner: String) -> Result<Value> {
        self.accepting()?;
        if owner.trim().is_empty() || owner.len() > 128 {
            return Err(Error::new(
                "invalid_owner",
                "owner must contain 1–128 bytes",
            ));
        }
        let mut state = self.state.lock().await;
        self.usable(&state)?;
        if state.voice.is_some() {
            return Err(Error::new(
                "voice_occupied",
                "another voice channel is active",
            ));
        }
        let components = self.components.current();
        if !components.voice_available() {
            return Err(Error::retryable(
                "voice_unavailable",
                "speech capabilities are not configured",
            ));
        }
        let max_samples = (components.config.limits.max_utterance_ms * 16) as usize;
        let vad = components
            .config
            .speech
            .as_ref()
            .map(|s| s.vad.config())
            .unwrap_or_default();
        let segmenter = tokio::task::spawn_blocking(move || Segmenter::new(max_samples, vad))
            .await
            .map_err(|_| Error::config())??;
        let segmenter = Arc::new(StdMutex::new(segmenter));
        let generation = self.routing.playback.borrow().generation;
        let (audio_tx, audio_rx) = crate::infrastructure::audio::AudioQueue::new(
            components.config.limits.channel_capacity,
            generation,
        );
        let (input_tx, input_rx) =
            mpsc::channel::<AudioFrame>(components.config.limits.channel_capacity);
        let lease = VoiceLease::new(owner, audio_rx, input_tx);
        let cancel = lease.cancelled.clone();
        let response = json!({"channel_id":lease.id,"voice_token":lease.token,"sample_rate":16000,"channels":1,"encoding":"pcm_s16le","next_sequence":0,"heartbeat_interval_ms":5000,"heartbeat_timeout_ms":components.config.limits.heartbeat_timeout_ms});
        *self.delivery.lock().map_err(|_| Error::conflict())? =
            Some((lease.id, audio_tx, cancel.clone()));
        state.voice = Some(lease);
        self.routing.playback.send_modify(|state| {
            state.active = false;
        });
        let recognition = self.recognition_channel(cancel.clone(), Self::accept_voice_transcript);
        start_capture(
            Arc::downgrade(self),
            segmenter,
            input_rx,
            cancel,
            move |segment| recognition.try_send(segment),
        );
        Ok(response)
    }
}

fn start_capture(
    orchestrator: std::sync::Weak<Orchestrator>,
    segmenter: Arc<StdMutex<Segmenter>>,
    mut input_rx: mpsc::Receiver<AudioFrame>,
    stop: CancellationToken,
    on_segment: impl Fn(Utterance) -> std::result::Result<(), mpsc::error::TrySendError<Utterance>>
    + Send
    + 'static,
) {
    tokio::spawn(async move {
        let mut sequence = 0u64;
        loop {
            let frame = tokio::select! { biased; _ = stop.cancelled() => break, frame = input_rx.recv() => match frame { Some(frame) => frame, None => break } };
            let segmenter = segmenter.clone();
            let boundaries = tokio::task::spawn_blocking(move || {
                segmenter
                    .lock()
                    .map_err(|_| furica_executor::Error::Closed)?
                    .process(&frame.samples)
            })
            .await;
            let Ok(Ok(boundaries)) = boundaries else {
                stop.cancel();
                break;
            };
            for boundary in boundaries {
                match boundary {
                    Boundary::Started => {
                        if let Some(orchestrator) = orchestrator.upgrade() {
                            if orchestrator.interrupt().await.is_err() {
                                stop.cancel();
                                break;
                            }
                            orchestrator.emit(json!({"kind":"speech_started"}));
                        }
                    }
                    Boundary::Ended(samples) => {
                        // STT accepts bounded audio frames with monotone capture sequence.
                        let frames = samples
                            .chunks(3200)
                            .map(|samples| {
                                let frame = AudioFrame {
                                    sequence,
                                    sample_rate: 16000,
                                    samples: samples.to_vec(),
                                };
                                sequence += 1;
                                frame
                            })
                            .collect();
                        let utterance = Utterance {
                            sample_rate: 16000,
                            frames,
                        };
                        if deliver(&on_segment, utterance).is_err() {
                            stop.cancel();
                            break;
                        }
                    }
                }
            }
        }
    });
}
