//! Router-owned routing, context assembly and task-to-business association.
mod acp;
mod channel;
mod configuration;
mod delivery;
mod interaction;
mod journal;
mod lifecycle;
mod voice_lease;
pub(super) use voice_lease::VoiceLease;
mod builtin;
mod conversation;
mod coprocessing;
mod events;
mod output;
mod recognition;
mod tasks;
mod tools;
mod voice;

use super::domain::*;
use super::*;
use furica_executor::tasks::TaskScheduler;
use std::{collections::HashMap, sync::atomic::AtomicU64};

pub(super) struct BackgroundTaskRecord {
    pub order: u64,
    pub title: String,
}

pub(super) struct Routing {
    pub questions: StdMutex<HashMap<(Uuid, Uuid), PendingQuestion>>,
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
    coprocessing: coprocessing::Coprocessing,
    pub routing_slot: Mutex<()>,
    pub main: Mutex<Option<MainContext>>,
    pub associations: StdMutex<HashMap<Uuid, Purpose>>,
    pub background_tasks: StdMutex<HashMap<Uuid, BackgroundTaskRecord>>,
    pub background_task_order: AtomicU64,
}
pub(super) struct MainContext {
    pub manager: Conversation,
    cancel: CancellationToken,
    receiver: JoinHandle<()>,
}
impl Routing {
    pub fn new(capacity: usize) -> Result<Self> {
        let (playback, _) = watch::channel(PlaybackState {
            generation: 0,
            active: false,
        });
        Ok(Self {
            questions: StdMutex::new(HashMap::new()),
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
            coprocessing: coprocessing::Coprocessing::new(),
            routing_slot: Mutex::new(()),
            main: Mutex::new(None),
            associations: StdMutex::new(HashMap::new()),
            background_tasks: StdMutex::new(HashMap::new()),
            background_task_order: AtomicU64::new(0),
        })
    }
}
