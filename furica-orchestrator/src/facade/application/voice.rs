use super::{OrchestratorState, VoiceLease, voice_lease::gone};
use crate::{Error, Orchestrator, Result};
use furica_executor::{
    audio::AudioFrame,
    playback::{PlaybackPosition, PlaybackState},
};
use serde_json::{Value, json};
use std::time::Duration;
use tokio::{
    sync::{mpsc, watch},
    time::Instant,
};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;
impl Orchestrator {
    fn authorize_voice(&self, lease: &VoiceLease, id: Uuid, token: &str) -> Result<()> {
        lease.authorize(id, token)?;
        let components = self.components.current();
        if lease.last_seen.elapsed()
            >= Duration::from_millis(components.config.limits.heartbeat_timeout_ms)
            || lease.retry_expired(Duration::from_millis(
                components.config.limits.upload_retry_window_ms,
            ))
        {
            lease.cancelled.cancel();
            return Err(gone());
        }
        Ok(())
    }
    pub(super) async fn close_voice_locked(
        &self,
        state: &mut OrchestratorState,
        reason: &str,
    ) -> Result<()> {
        let Some(lease) = state.voice.take() else {
            return Ok(());
        };
        let interrupted = self.interrupt_output().await;
        lease.cancelled.cancel();
        {
            self.routing.playback.send_modify(|state| {
                state.generation += 1;
                state.active = false;
            });
            let ids: Vec<_> = self
                .routing
                .associations
                .lock()
                .map_err(|_| Error::conflict())?
                .iter()
                .filter(|(_, (_, purpose))| *purpose == "speech" || *purpose == "recognition")
                .map(|(id, _)| *id)
                .collect();
            for id in ids {
                let _ = self.routing.scheduler.cancel(id);
            }
        }
        if let Ok(mut delivery) = self.delivery.lock() {
            if let Some((_, queue, _)) = delivery.as_ref() {
                queue.close();
            }
            *delivery = None;
        }
        self.emit(json!({"kind":"voice_closed","channel_id":lease.id,"reason":reason}));
        interrupted
    }
    pub async fn close_voice(&self, id: Uuid, token: &str) -> Result<()> {
        self.accepting()?;
        let mut state = self.state.lock().await;
        self.authorize_voice(state.voice.as_ref().ok_or_else(gone)?, id, token)?;
        self.close_voice_locked(&mut state, "closed").await
    }
    pub async fn heartbeat(&self, id: Uuid, token: &str) -> Result<()> {
        self.accepting()?;
        let mut state = self.state.lock().await;
        let lease = state.voice.as_mut().ok_or_else(gone)?;
        self.authorize_voice(lease, id, token)?;
        lease.last_seen = Instant::now();
        Ok(())
    }
    pub async fn upload(
        &self,
        id: Uuid,
        token: &str,
        sequence: u64,
        pcm: Vec<u8>,
    ) -> Result<Value> {
        self.accepting()?;
        let mut state = self.state.lock().await;
        self.usable(&state)?;
        let lease = state.voice.as_ref().ok_or_else(gone)?;
        self.authorize_voice(lease, id, token)?;
        if lease.check(sequence, &pcm)? {
            return Ok(
                json!({"sequence":sequence,"next_sequence":lease.next_sequence,"duplicate":true}),
            );
        }
        let frame = AudioFrame {
            sequence,
            sample_rate: 16000,
            samples: pcm
                .as_chunks::<2>()
                .0
                .iter()
                .map(|s| i16::from_le_bytes([s[0], s[1]]))
                .collect(),
        };
        let components = self.components.current();
        let input = &state.voice.as_ref().ok_or_else(gone)?.input;
        let sent = input.try_send(frame).map_err(|error| match error {
            mpsc::error::TrySendError::Full(_) => furica_executor::Error::Busy("voice input"),
            mpsc::error::TrySendError::Closed(_) => furica_executor::Error::Closed,
        });
        match sent {
            Ok(()) => {
                let lease = state.voice.as_mut().expect("authorized");
                lease.accept(sequence, pcm);
                Ok(
                    json!({"sequence":sequence,"next_sequence":lease.next_sequence,"duplicate":false}),
                )
            }
            Err(furica_executor::Error::Busy(_)) => {
                let exhausted = state.voice.as_mut().expect("authorized").backpressure(
                    sequence,
                    &pcm,
                    components.config.limits.upload_retry_limit,
                    Duration::from_millis(components.config.limits.upload_retry_window_ms),
                );
                if exhausted {
                    self.close_voice_locked(&mut state, "upload_retry_exhausted")
                        .await?;
                    Err(gone())
                } else {
                    Err(Error::new(
                        429,
                        "backpressure",
                        "retry only this batch within the configured budget",
                    ))
                }
            }
            Err(error) => {
                let _ = self.close_voice_locked(&mut state, "input_failed").await;
                Err(error.into())
            }
        }
    }
    pub async fn take_audio(
        &self,
        id: Uuid,
        token: &str,
    ) -> Result<(
        crate::infrastructure::audio::AudioReceiver,
        watch::Receiver<PlaybackState>,
        CancellationToken,
    )> {
        self.accepting()?;
        let mut state = self.state.lock().await;
        let lease = state.voice.as_mut().ok_or_else(gone)?;
        self.authorize_voice(lease, id, token)?;
        let receiver = lease.receiver.take().ok_or_else(|| {
            Error::new(
                409,
                "download_claimed",
                "voice audio already has a consumer",
            )
        })?;
        Ok((
            receiver,
            self.routing.playback.subscribe(),
            lease.cancelled.clone(),
        ))
    }
    pub async fn playback(
        &self,
        id: Uuid,
        token: &str,
        generation: u64,
        position: PlaybackPosition,
    ) -> Result<()> {
        self.accepting()?;
        let state = self.state.lock().await;
        self.authorize_voice(state.voice.as_ref().ok_or_else(gone)?, id, token)?;
        let task_id = Uuid::parse_str(&position.item_id)
            .map_err(|_| Error::new(400, "invalid_playback", "invalid task audio item"))?;
        if self.speech_progress(task_id, generation, &position).await? == Some(false)
            || generation != self.routing.playback.borrow().generation
        {
            return Ok(());
        }
        if matches!(
            self.routing.scheduler.query(task_id),
            Err(furica_executor::Error::NotFound(_))
        ) && self
            .store
            .task(task_id)
            .is_ok_and(|task| task.state.is_terminal())
        {
            return Ok(());
        }
        self.routing
            .scheduler
            .playback(task_id, position)
            .await
            .map_err(Into::into)
    }
}
