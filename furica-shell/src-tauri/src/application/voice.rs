use super::{ShellState, orchestrator_error};
use crate::platform::MacAudio;
use furica_orchestrator::Orchestrator;
use serde_json::json;
use std::{sync::Arc, time::Duration};
use tauri::{AppHandle, Emitter};
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

impl ShellState {
    pub(super) async fn stop_voice(&self) -> Result<(), String> {
        if let Some((stop, task)) = self.voice.lock().await.take() {
            stop.cancel();
            return task.await.map_err(|e| e.to_string())?;
        }
        Ok(())
    }

    pub(super) async fn start_voice(&self, app: AppHandle) -> Result<(), String> {
        self.stop_voice().await?;
        if self.orchestrator.health().await["voice_available"] != true {
            return Err("请先配置语音模型、VAD 与 STT".into());
        }
        let audio = tokio::task::spawn_blocking(MacAudio::start)
            .await
            .map_err(|e| e.to_string())??;
        let opened = self
            .orchestrator
            .open_voice_input("macos-shell".into())
            .await
            .map_err(orchestrator_error)?;
        let id: Uuid = opened["channel_id"]
            .as_str()
            .ok_or("缺少语音通道 ID")?
            .parse()
            .map_err(|_| "无效的语音通道 ID")?;
        let token = opened["voice_token"]
            .as_str()
            .ok_or("缺少语音令牌")?
            .to_owned();
        let (mut chunks, mut playback, closed) =
            match self.orchestrator.take_audio(id, &token).await {
                Ok(value) => value,
                Err(error) => {
                    let _ = self.orchestrator.close_voice(id, &token).await;
                    return Err(orchestrator_error(error));
                }
            };
        let orchestrator = self.orchestrator.clone();
        let stop = CancellationToken::new();
        let cancel = stop.clone();
        let task = tokio::spawn(async move {
            let input = capture(&orchestrator, &audio, id, &token);
            let output = async {
                let mut generation = playback.borrow_and_update().generation;
                audio.generation(generation);
                let mut buffered_ms = 0_u32;
                let mut played = std::collections::HashMap::<String, u32>::new();
                let mut tick = tokio::time::interval(Duration::from_millis(20));
                loop {
                    tokio::select! {
                        biased;
                        changed = playback.changed() => {
                            changed.map_err(|_| "播放状态已关闭")?;
                            generation = playback.borrow_and_update().generation;
                            audio.generation(generation);
                            buffered_ms = 0;
                            played.clear();
                        }
                        _ = tick.tick() => {
                            while let Some((report_generation, position)) = audio.report()? {
                                if report_generation == generation {
                                    let previous = played.entry(position.item_id.clone()).or_default();
                                    buffered_ms = buffered_ms.saturating_sub(position.played_ms.saturating_sub(*previous));
                                    *previous = (*previous).max(position.played_ms);
                                }
                                orchestrator.playback(id, &token, report_generation, position).await.map_err(orchestrator_error)?;
                            }
                        }
                        // Leave excess audio in Orchestrator's bounded queue instead of
                        // exhausting the native device's three-second playback buffer.
                        chunk = chunks.recv(), if buffered_ms < 1000 => {
                            let chunk = chunk.ok_or("音频交付已关闭")?;
                            let current = playback.borrow_and_update().generation;
                            audio.generation(current);
                            if chunk.generation == current {
                                audio.play(&chunk)?;
                                buffered_ms += (chunk.samples.len() as u64 * 1000 / u64::from(chunk.sample_rate)) as u32;
                            }
                        }
                    }
                }
                #[allow(unreachable_code)]
                Ok::<(), String>(())
            };
            let heartbeat = async {
                let mut tick = tokio::time::interval(Duration::from_secs(5));
                loop {
                    tick.tick().await;
                    orchestrator
                        .heartbeat(id, &token)
                        .await
                        .map_err(orchestrator_error)?;
                }
                #[allow(unreachable_code)]
                Ok::<(), String>(())
            };
            let outcome = tokio::select! {
                biased;
                _ = cancel.cancelled() => Ok(()),
                _ = closed.cancelled() => Ok(()),
                result = async { tokio::try_join!(input, output, heartbeat).map(|_| ()) } => result,
            };
            // Release physical resources before waiting on Orchestrator's backend cleanup.
            drop(audio);
            // Orchestrator cancellation already owns channel teardown (including hot reload).
            // Re-entering close during an update would report an unrelated error.
            let cleanup = if closed.is_cancelled() {
                Ok(())
            } else {
                orchestrator.close_voice(id, &token).await
            };
            let cleanup = match cleanup {
                Err(error) if error.code == "voice_closed" => Ok(()),
                other => other.map_err(orchestrator_error),
            };
            if let Err(error) = &outcome {
                let _ = app.emit("shell-error", error);
            }
            let _ = app.emit("orchestrator-event", json!({"kind":"resync"}));
            // A previously reported device error must not prevent reopening a fresh channel.
            cleanup
        });
        *self.voice.lock().await = Some((stop, task));
        Ok(())
    }
}

async fn capture(
    orchestrator: &Arc<Orchestrator>,
    audio: &MacAudio,
    id: Uuid,
    token: &str,
) -> Result<(), String> {
    let config = orchestrator.config();
    let mut sequence = 0_u64;
    let mut tick = tokio::time::interval(Duration::from_millis(100));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        tick.tick().await;
        let pcm = audio.capture()?;
        if pcm.is_empty() {
            continue;
        }
        let start = Instant::now();
        let mut retries = 0;
        loop {
            match orchestrator.upload(id, token, sequence, pcm.clone()).await {
                Ok(_) => {
                    sequence = sequence.checked_add(1).ok_or("音频序号耗尽")?;
                    break;
                }
                Err(error)
                    if error.code == "backpressure"
                        && retries < config.limits.upload_retry_limit
                        && start.elapsed()
                            < Duration::from_millis(config.limits.upload_retry_window_ms) =>
                {
                    retries += 1;
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
                Err(error) => return Err(orchestrator_error(error)),
            }
        }
    }
}
