mod configuration;
mod delivery;
mod interaction;
mod lifecycle;
pub mod projection;
mod routing;
mod sessions;
mod voice;
mod voice_lease;

use crate::{
    Error, Result,
    configuration::application::OrchestratorConfig,
    infrastructure::{
        components::{ComponentManager, Components},
        sqlite::{ConfigStore, SessionStore},
    },
};
use furica_executor::{
    playback::{PlaybackChunk, PlaybackState},
    sessions::SessionManager,
};
use serde_json::{Value, json};
use std::{
    path::PathBuf,
    sync::{
        Arc, Mutex as StdMutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use tokio::{
    sync::{Mutex, broadcast, watch},
    task::JoinHandle,
};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;
use voice_lease::VoiceLease;

type Delivery = Arc<
    StdMutex<
        Option<(
            Uuid,
            Arc<crate::infrastructure::audio::AudioQueue>,
            CancellationToken,
        )>,
    >,
>;

pub struct Orchestrator {
    routing: routing::Routing,
    state: Mutex<OrchestratorState>,
    components: ComponentManager,
    config_store: ConfigStore,
    updating: AtomicBool,
    store: Arc<SessionStore>,
    receiver_serial: Arc<Mutex<()>>,
    delivery: Delivery,
    events: broadcast::Sender<Value>,
    storage_healthy: Arc<AtomicBool>,
    stopped: AtomicBool,
    lifetime: CancellationToken,
}

struct OrchestratorState {
    directory_lock: Option<rusqlite::Connection>,
    voice: Option<VoiceLease>,
    ready: bool,
}

impl Orchestrator {
    /// Assemble application state using a database initialized by ConfigStore::open.
    pub async fn new(components: Components, database_path: PathBuf) -> Result<Arc<Self>> {
        components.validate()?;
        let config = &components.config;
        let config_store = ConfigStore::at(database_path.clone());
        let store = Arc::new(SessionStore::new(
            database_path,
            config.limits.context_max_bytes,
        ));
        let receiver_serial = Arc::new(Mutex::new(()));
        let ids = tokio::task::spawn_blocking({
            let store = store.clone();
            move || store.session_ids()
        })
        .await
        .map_err(|_| Error::storage())??;
        // Normalize orchestrator-loaded contexts before serving requests. Old work is never replayed.
        for id in ids {
            let data = tokio::task::spawn_blocking({
                let store = store.clone();
                move || store.context(id)
            })
            .await
            .map_err(|_| Error::storage())??;
            let manager = SessionManager::with_agents(
                data,
                components.agents.clone(),
                config.session_limits(),
            )?;
            delivery::receive(&manager, store.clone(), receiver_serial.clone()).await?;
            tokio::task::spawn_blocking({
                let store = store.clone();
                let stream = manager.delivery_id();
                move || store.finish_delivery(stream)
            })
            .await
            .map_err(|_| Error::storage())??;
        }
        let (events, _) = broadcast::channel(config.limits.channel_capacity);
        store.initialize_routing()?;
        let recent = tokio::task::spawn_blocking({
            let store = store.clone();
            move || store.recent_visible(20)
        })
        .await
        .map_err(|_| Error::storage())??;
        let routing = routing::Routing::new(config.limits.channel_capacity)?;
        routing.recent.lock().await.extend(recent);
        let orchestrator = Arc::new(Self {
            routing,
            components: ComponentManager::new(components),
            config_store,
            updating: AtomicBool::new(false),
            store,
            receiver_serial,
            delivery: Arc::new(StdMutex::new(None)),
            events,
            storage_healthy: Arc::new(AtomicBool::new(true)),
            stopped: AtomicBool::new(false),
            lifetime: CancellationToken::new(),
            state: Mutex::new(OrchestratorState {
                directory_lock: None,
                voice: None,
                ready: true,
            }),
        });
        let weak = Arc::downgrade(&orchestrator);
        let lifetime = orchestrator.lifetime.clone();
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(Duration::from_millis(100));
            loop {
                tokio::select! { biased; _ = lifetime.cancelled() => break, _ = tick.tick() => () }
                let Some(orchestrator) = weak.upgrade() else {
                    break;
                };
                let mut state = orchestrator.state.lock().await;
                let components = orchestrator.components.current();
                let reason = state.voice.as_ref().and_then(|lease| {
                    if lease.cancelled.is_cancelled() {
                        Some("delivery_failed")
                    } else if lease.last_seen.elapsed()
                        >= Duration::from_millis(components.config.limits.heartbeat_timeout_ms)
                    {
                        Some("heartbeat_timeout")
                    } else if lease.retry_expired(Duration::from_millis(
                        components.config.limits.upload_retry_window_ms,
                    )) {
                        Some("upload_retry_exhausted")
                    } else {
                        None
                    }
                });
                if let Some(reason) = reason {
                    let _ = orchestrator.close_voice_locked(&mut state, reason).await;
                }
            }
        });
        Ok(orchestrator)
    }

    pub(crate) async fn hold_directory_lock(&self, lock: rusqlite::Connection) {
        self.state.lock().await.directory_lock = Some(lock);
    }

    /// The configuration currently applied to capability instances (not pending SQL edits).
    pub fn config(&self) -> OrchestratorConfig {
        self.components.current().config.clone()
    }

    pub fn subscribe(&self) -> broadcast::Receiver<Value> {
        self.events.subscribe()
    }
    fn emit(&self, event: Value) {
        let _ = self.events.send(event);
    }
    fn accepting(&self) -> Result<()> {
        if self.updating.load(Ordering::Acquire) || self.stopped.load(Ordering::Acquire) {
            return Err(Error::new(
                503,
                "orchestrator_not_ready",
                "orchestrator is updating or stopped",
            ));
        }
        Ok(())
    }

    fn usable(&self, state: &OrchestratorState) -> Result<()> {
        self.accepting()?;
        if !state.ready || !self.storage_healthy.load(Ordering::Acquire) {
            return Err(Error::new(
                503,
                "orchestrator_not_ready",
                "orchestrator runtime or persistent storage is unavailable",
            ));
        }
        Ok(())
    }
    pub async fn health(&self) -> Value {
        if self.updating.load(Ordering::Acquire) {
            return json!({"ready":false,"updating":true});
        }
        let state = self.state.lock().await;
        let updating = self.updating.load(Ordering::Acquire);
        let components = self.components.current();
        let playback = *self.routing.playback.borrow();
        let primary_task_id = self
            .primary_task()
            .ok()
            .flatten()
            .and_then(|p| p.task_id.get().copied());
        json!({"updating":updating,"ready":!updating && state.ready && !self.stopped.load(Ordering::Acquire) && self.storage_healthy.load(Ordering::Acquire),
            "storage":if self.storage_healthy.load(Ordering::Acquire) {"healthy"} else {"failed"},
            "voice_available":components.voice_available(),
            "text_available":components.model.is_some() || primary_task_id.is_some(), "acp_available":!components.agents.is_empty(),
            "voice_channel_id":state.voice.as_ref().map(|v| v.id),"playback_generation":playback.generation,"playback_active":playback.active,
            "primary_task_id":primary_task_id,
            "sample_rate":16000,"channels":1,"encoding":"pcm_s16le","max_batch_samples":3200,
            "heartbeat_interval_ms":5000,"heartbeat_timeout_ms":components.config.limits.heartbeat_timeout_ms,
            "upload_retry_limit":components.config.limits.upload_retry_limit,"upload_retry_window_ms":components.config.limits.upload_retry_window_ms})
    }
}

impl Drop for Orchestrator {
    fn drop(&mut self) {
        self.lifetime.cancel();
        let state = self.state.get_mut();
        if let Some(voice) = state.voice.take() {
            voice.cancelled.cancel();
        }
    }
}
