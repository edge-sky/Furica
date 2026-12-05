//! Orchestrator-owned routing, context assembly and task-to-business association.
mod conversation;
mod events;
mod output;
mod recognition;
mod tasks;
mod tools;
mod voice;

use super::*;
use crate::router::deliver;
use furica_executor::tasks::TaskScheduler;
use std::collections::HashMap;

pub(super) struct Routing {
    pub primary: StdMutex<Option<Arc<output::AnswerOutput>>>,
    pub output: StdMutex<Option<Arc<output::AnswerOutput>>>,
    pub output_serial: Mutex<()>,
    pub unheard_serial: Mutex<()>,
    pub speeches: StdMutex<HashMap<Uuid, output::SpeechDelivery>>,
    pub playback: watch::Sender<PlaybackState>,
    pub speech: Arc<Mutex<()>>,
    pub scheduler: TaskScheduler,
    pub ingress: Mutex<()>,
    pub waiting_for_capacity: AtomicBool,
    pub tagging: Mutex<()>,
    pub receivers: Mutex<Vec<(CancellationToken, JoinHandle<()>)>>,
    pub contexts: Mutex<HashMap<Uuid, SessionManager>>,
    pub associations: StdMutex<HashMap<Uuid, (Option<Uuid>, &'static str)>>,
}
impl Routing {
    pub fn new(capacity: usize) -> Result<Self> {
        let (playback, _) = watch::channel(PlaybackState {
            generation: 0,
            active: false,
        });
        Ok(Self {
            primary: StdMutex::new(None),
            output: StdMutex::new(None),
            output_serial: Mutex::new(()),
            unheard_serial: Mutex::new(()),
            speeches: StdMutex::new(HashMap::new()),
            playback,
            speech: Arc::new(Mutex::new(())),
            scheduler: TaskScheduler::new(capacity)?,
            ingress: Mutex::new(()),
            waiting_for_capacity: AtomicBool::new(false),
            tagging: Mutex::new(()),
            receivers: Mutex::new(Vec::new()),
            contexts: Mutex::new(HashMap::new()),
            associations: StdMutex::new(HashMap::new()),
        })
    }
}
