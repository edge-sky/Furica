//! Orchestrator-owned routing, context assembly and task-to-business association.
mod router;
mod tasks;
mod tools;
mod voice;

use super::*;
use furica_executor::tasks::TaskScheduler;
use std::collections::{HashMap, VecDeque};

pub(super) struct Routing {
    pub playback: watch::Sender<PlaybackState>,
    pub speech: Arc<Mutex<()>>,
    pub scheduler: TaskScheduler,
    pub ingress: Mutex<()>,
    pub receivers: Mutex<Vec<(CancellationToken, JoinHandle<()>)>>,
    pub contexts: Mutex<HashMap<Uuid, SessionManager>>,
    pub locks: Mutex<HashMap<Uuid, Arc<Mutex<()>>>>,
    pub recent: Mutex<VecDeque<furica_executor::text_model::ModelMessage>>,
    pub associations: StdMutex<HashMap<Uuid, (Option<Uuid>, &'static str)>>,
}
impl Routing {
    pub fn new(capacity: usize) -> Result<Self> {
        let (playback, _) = watch::channel(PlaybackState {
            generation: 0,
            active: false,
        });
        Ok(Self {
            playback,
            speech: Arc::new(Mutex::new(())),
            scheduler: TaskScheduler::new(capacity)?,
            ingress: Mutex::new(()),
            receivers: Mutex::new(Vec::new()),
            contexts: Mutex::new(HashMap::new()),
            locks: Mutex::new(HashMap::new()),
            recent: Mutex::new(VecDeque::new()),
            associations: StdMutex::new(HashMap::new()),
        })
    }
}
