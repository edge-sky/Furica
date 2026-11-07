//! Continuous orchestrator audio ingress. Each VAD segment is recognized by a Executor task;
//! recognition and reply tasks never block capture or playback delivery.
use super::*;
use crate::infrastructure::audio::{Boundary, Segmenter};
use furica_executor::{
    audio::AudioFrame,
    stt::Utterance,
    tasks::{TaskRequest, TaskResult},
};
use tokio::sync::mpsc;

impl Orchestrator {
    pub async fn open_voice_input(self: &Arc<Self>, owner: String) -> Result<Value> {
        self.accepting()?;
        if owner.trim().is_empty() || owner.len() > 128 {
            return Err(Error::new(
                400,
                "invalid_owner",
                "owner must contain 1–128 bytes",
            ));
        }
        let mut state = self.state.lock().await;
        self.usable(&state)?;
        if state.voice.is_some() {
            return Err(Error::new(
                409,
                "voice_occupied",
                "another voice channel is active",
            ));
        }
        let components = self.components.current();
        if !components.voice_available() {
            return Err(Error::new(
                503,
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
        let (input_tx, mut input_rx) =
            mpsc::channel::<AudioFrame>(components.config.limits.channel_capacity);
        let (utterance_tx, mut utterance_rx) = mpsc::channel(8);
        let lease = VoiceLease::new(owner, audio_rx, input_tx);
        let cancel = lease.cancelled.clone();
        let response = json!({"channel_id":lease.id,"voice_token":lease.token,"sample_rate":16000,"channels":1,"encoding":"pcm_s16le","next_sequence":0,"heartbeat_interval_ms":5000,"heartbeat_timeout_ms":components.config.limits.heartbeat_timeout_ms});
        *self.delivery.lock().map_err(|_| Error::conflict())? =
            Some((lease.id, audio_tx, cancel.clone()));
        state.voice = Some(lease);
        self.routing.playback.send_modify(|state| {
            state.active = false;
        });
        let orchestrator = Arc::downgrade(self);
        let stop = cancel.clone();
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
                            if utterance_tx.try_send(utterance).is_err() {
                                stop.cancel();
                                break;
                            }
                        }
                    }
                }
            }
        });
        let orchestrator = Arc::downgrade(self);
        tokio::spawn(async move {
            loop {
                let utterance = tokio::select! { biased; _ = cancel.cancelled() => break, item = utterance_rx.recv() => match item {Some(item) => item, None => break} };
                let Some(orchestrator) = orchestrator.upgrade() else {
                    break;
                };
                let components = orchestrator.components.current();
                let Some(model) = components.stt.clone() else {
                    cancel.cancel();
                    break;
                };
                let limits = &components.config.limits;
                let request = TaskRequest::Transcribe {
                    utterance,
                    model,
                    max_utterance: Duration::from_millis(limits.max_utterance_ms),
                    max_text_bytes: limits.max_context_bytes,
                    timeout: Duration::from_millis(limits.inference_timeout_ms),
                };
                let id = match orchestrator
                    .submit_routed_task(request, None, "recognition", None)
                    .await
                {
                    Ok(id) => id,
                    Err(_) => {
                        cancel.cancel();
                        break;
                    }
                };
                let result = tokio::select! { biased; _ = cancel.cancelled() => { let _ = orchestrator.cancel_task(id); break; }, result = orchestrator.wait_routed_task(id,None) => result };
                match result {
                    Ok(TaskResult::Transcript(text)) => {
                        let text = crate::voice::domain::normalize_transcript(&text);
                        if text.is_empty() {
                            continue;
                        }
                        if orchestrator
                            .input_from(
                                text,
                                furica_executor::sessions::MessageSource::UserVoice {
                                    stt: components
                                        .stt
                                        .as_ref()
                                        .and_then(|model| model.source())
                                        .map(str::to_owned),
                                },
                            )
                            .await
                            .is_err()
                        {
                            orchestrator
                                .emit(json!({"kind":"error","code":"voice_routing_failed"}));
                        }
                    }
                    Ok(_) => (),
                    Err(_) => {
                        orchestrator.emit(json!({"kind":"error","code":"recognition_failed"}));
                    }
                }
            }
        });
        Ok(response)
    }
    pub(super) async fn speak_task(
        self: &Arc<Self>,
        answer: Arc<super::output::AnswerOutput>,
        text: String,
    ) -> Result<Uuid> {
        let state = self.state.lock().await;
        self.usable(&state)?;
        let components = self.components.current();
        let model = components
            .tts
            .clone()
            .ok_or_else(|| Error::new(503, "voice_unavailable", "TTS is unavailable"))?;
        let limits = &components.config.limits;
        self.submit_routed_task_locked(
            TaskRequest::Synthesize {
                text,
                model,
                sample_rate: 16000,
                max_audio: Duration::from_millis(limits.max_generated_audio_ms),
                max_text_bytes: limits.max_context_bytes,
                timeout: Duration::from_millis(limits.inference_timeout_ms),
            },
            Some(answer.owner),
            "speech",
            None,
            Some(answer),
            Arc::new(std::sync::OnceLock::new()),
        )
        .await
    }
}
