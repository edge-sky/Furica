//! A bounded queue retained by Orchestrator even after its sole consumer is claimed.
use furica_executor::{Error, Result, playback::PlaybackChunk};
use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
};
use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;

pub(crate) struct AudioQueue {
    pending: Mutex<(u64, VecDeque<PlaybackChunk>)>,
    capacity: usize,
    available: Notify,
    space: Notify,
    closed: CancellationToken,
}

/// The platform consumes audio; Orchestrator keeps ownership of clearing the queue.
pub struct AudioReceiver(Arc<AudioQueue>);

impl AudioQueue {
    pub(crate) fn new(capacity: usize, generation: u64) -> (Arc<Self>, AudioReceiver) {
        let queue = Arc::new(Self {
            pending: Mutex::new((generation, VecDeque::new())),
            capacity,
            available: Notify::new(),
            space: Notify::new(),
            closed: CancellationToken::new(),
        });
        (queue.clone(), AudioReceiver(queue))
    }

    pub(crate) fn clear(&self, generation: u64) {
        if let Ok(mut pending) = self.pending.lock() {
            pending.1.clear();
            pending.0 = generation;
        }
        self.space.notify_waiters();
    }

    pub(crate) fn close(&self) {
        self.closed.cancel();
        self.clear(0);
    }

    pub(crate) async fn send(&self, chunk: PlaybackChunk) -> Result<()> {
        let mut chunk = Some(chunk);
        loop {
            let space = self.space.notified();
            tokio::pin!(space);
            space.as_mut().enable();
            {
                let mut pending = self.pending.lock().map_err(|_| Error::Closed)?;
                if self.closed.is_cancelled() {
                    return Err(Error::Closed);
                }
                if chunk.as_ref().unwrap().generation != pending.0 {
                    return Ok(());
                }
                if pending.1.len() < self.capacity {
                    pending.1.push_back(chunk.take().unwrap());
                    self.available.notify_one();
                    return Ok(());
                }
            }
            tokio::select! { biased;
                _ = self.closed.cancelled() => return Err(Error::Closed),
                _ = &mut space => (),
            }
        }
    }
}

impl AudioReceiver {
    pub async fn recv(&mut self) -> Option<PlaybackChunk> {
        loop {
            let available = self.0.available.notified();
            tokio::pin!(available);
            available.as_mut().enable();
            {
                let mut pending = self.0.pending.lock().ok()?;
                if let Some(chunk) = pending.1.pop_front() {
                    self.0.space.notify_one();
                    return Some(chunk);
                }
                if self.0.closed.is_cancelled() {
                    return None;
                }
            }
            tokio::select! { biased;
                _ = self.0.closed.cancelled() => return None,
                _ = &mut available => (),
            }
        }
    }
}

impl Drop for AudioReceiver {
    fn drop(&mut self) {
        self.0.close();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use furica_executor::playback::PlaybackPosition;

    fn chunk(generation: u64) -> PlaybackChunk {
        PlaybackChunk {
            generation,
            position: PlaybackPosition {
                item_id: "speech".into(),
                content_index: 0,
                played_ms: 200,
            },
            sample_rate: 16000,
            samples: vec![1; 3200],
        }
    }

    #[tokio::test]
    async fn clear_drops_buffered_and_blocked_old_audio_then_accepts_new_generation() {
        let (queue, mut receiver) = AudioQueue::new(1, 1);
        queue.send(chunk(1)).await.unwrap();
        let blocked = queue.send(chunk(1));
        tokio::pin!(blocked);
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(10), &mut blocked)
                .await
                .is_err()
        );
        queue.clear(2);
        blocked.await.unwrap();
        queue.send(chunk(2)).await.unwrap();
        assert_eq!(receiver.recv().await.unwrap().generation, 2);
        queue.close();
        assert!(receiver.recv().await.is_none());
    }
}
