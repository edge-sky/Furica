//! Answer delivery and speech reconciliation are independent of task cancellation.
use super::*;
use furica_executor::{
    conversation::{MessageSource, MessageState},
    tasks::{TaskEvent, TaskResult},
    text_model::ModelMessage,
};
use std::sync::{OnceLock, atomic::AtomicU64};

pub(in crate::router) struct AnswerOutput {
    pub task_id: Arc<OnceLock<Uuid>>,

    pub generation: AtomicU64,
    pub interrupted: AtomicBool,
    pub user_initiated: AtomicBool,
    pub user_inputs: StdMutex<Vec<Uuid>>,
    pub completed_reply: AtomicBool,
    pub tags: std::collections::BTreeSet<String>,
    pub result_message: OnceLock<Uuid>,
}

impl AnswerOutput {
    pub(super) fn record_user_input(&self, id: Uuid, initial: bool) {
        if initial {
            self.user_initiated.store(true, Ordering::Release);
        } else if !self.user_initiated.load(Ordering::Acquire) {
            return;
        }
        if let Ok(mut inputs) = self.user_inputs.lock()
            && !inputs.contains(&id)
        {
            inputs.push(id);
        }
    }

    pub(super) fn review_inputs(&self) -> Option<Vec<Uuid>> {
        if !self.user_initiated.load(Ordering::Acquire)
            || !self.completed_reply.load(Ordering::Acquire)
        {
            return None;
        }
        let inputs = self.user_inputs.lock().ok()?.clone();
        (!inputs.is_empty()).then_some(inputs)
    }
}

pub(in crate::router) struct SpeechDelivery {
    pub answer: Arc<AnswerOutput>,
    pub generation: u64,
    pub text: String,
    pub generated_samples: u64,
    pub sample_rate: u32,
    pub played_ms: u32,
    pub stopped: bool,
    pub terminal: bool,
    pub recorded_ms: Option<u32>,
}

/// Bound to one task at submission. The Shell drains its claimed streams independently.
pub(super) struct TaskOutput {
    pub(super) answer: Option<Arc<AnswerOutput>>,
    speech: Option<(String, u64)>,
    speech_guard: Mutex<Option<tokio::sync::OwnedMutexGuard<()>>>,
    // A tool call or steering can start another model response on the same task.
    reply_round: AtomicU64,
}

impl TaskOutput {
    pub(super) fn new(answer: Option<Arc<AnswerOutput>>, speech: Option<(String, u64)>) -> Self {
        Self {
            answer,
            speech,
            speech_guard: Mutex::new(None),
            reply_round: AtomicU64::new(0),
        }
    }

    pub(super) fn recorded_reply_id(&self, task: Uuid) -> String {
        let round = self.reply_round.fetch_add(1, Ordering::Relaxed);
        format!("{task}:{round}")
    }

    pub(super) async fn receive(
        &self,
        orchestrator: &Router,
        id: Uuid,
        event: TaskEvent,
    ) -> furica_executor::Result<()> {
        let failure = |e: Error| furica_executor::Error::State(e.to_string());
        match event {
            TaskEvent::State(furica_executor::tasks::TaskState::Running) if self.speech.is_some() => {
                let serial = orchestrator.routing.output_serial.lock().await;
                let (text, generation) = self.speech.as_ref().unwrap();
                let answer = self.answer.as_ref().unwrap();
                let stopped = answer.interrupted.load(Ordering::Acquire)
                    || answer.generation.load(Ordering::Acquire) != *generation;
                {
                    let mut speeches = orchestrator.routing.speeches.lock().map_err(|_| furica_executor::Error::Closed)?;
                    if speeches.len() >= orchestrator.config().limits.channel_capacity {
                        let old = speeches.iter().find(|(_, s)| s.terminal && s.recorded_ms.is_some()).map(|(id, _)| *id);
                        if let Some(old) = old { speeches.remove(&old); }
                    }
                    speeches.insert(id, SpeechDelivery {
                        answer: answer.clone(), generation: *generation, text: text.clone(),
                        generated_samples: 0, sample_rate: 16000, played_ms: 0,
                        stopped, terminal: false, recorded_ms: None,
                    });
                }
                if stopped {
                    orchestrator.routing.scheduler.interrupt_speech(id)?;
                    orchestrator.save_unheard().await.map_err(failure)?;
                } else {
                    drop(serial);
                    let guard = orchestrator.routing.speech.clone().lock_owned().await;
                    *self.speech_guard.lock().await = Some(guard);
                    if !answer.interrupted.load(Ordering::Acquire)
                        && answer.generation.load(Ordering::Acquire) == *generation {
                        orchestrator.routing.playback.send_modify(|state| state.active = true);
                    }
                }
            }
            TaskEvent::Audio(audio) => {
                orchestrator.accept_audio(id, audio).await?;
            }
            TaskEvent::SteeringApplied => {
                if let Some(answer) = &self.answer {
                    orchestrator.resume_answer(answer).await.map_err(failure)?;
                }
            }
            TaskEvent::Model(furica_executor::text_model::ModelEvent::TextDelta { text, .. }) => {
                if let Some(output) = &self.answer && self.speech.is_none() {
                    let round = self.reply_round.load(Ordering::Relaxed);
                    orchestrator.accept_text_delta(id, output, format!("{id}:{round}"), text).await;
                }
            }
            TaskEvent::Result(TaskResult::Model(response)) => {
                if let Some(output) = &self.answer {
                    orchestrator.accept_final_text(id, output, response).await;
                }
            }
            TaskEvent::State(state) => {
                if let Some((_, generation)) = &self.speech && state.is_terminal() {
                    {
                        let mut speeches = orchestrator.routing.speeches.lock().map_err(|_| furica_executor::Error::Closed)?;
                        if let Some(speech) = speeches.get_mut(&id) { speech.terminal = true; }
                        if speeches.get(&id).is_some_and(|s| !s.stopped) { speeches.remove(&id); }
                    }
                    let guard = self.speech_guard.lock().await.take();
                    if guard.is_some() {
                        orchestrator.routing.playback.send_modify(|state| {
                            if state.generation == *generation { state.active = false; }
                        });
                    }
                    drop(guard);
                }
                orchestrator.emit(json!({"kind":"task_state","task_id":id,"state":format!("{state:?}")}));
            }
            TaskEvent::Error(_) => orchestrator.emit(json!({"kind":"error","task_id":id,"code":"task_failed","message":"task execution failed"})),
            _ => (),
        }
        Ok(())
    }
}

impl Router {
    pub(in crate::router) fn primary_task(&self) -> Result<Option<Arc<AnswerOutput>>> {
        let primary = self.routing.primary.lock().map_err(|_| Error::conflict())?;
        Ok(primary
            .as_ref()
            .filter(|answer| {
                answer.task_id.get().is_some_and(|id| {
                    self.routing
                        .scheduler
                        .query(*id)
                        .is_ok_and(|s| !s.state.is_terminal())
                })
            })
            .cloned())
    }

    pub(super) async fn new_answer(
        &self,
        tags: std::collections::BTreeSet<String>,
    ) -> Result<Arc<AnswerOutput>> {
        let _serial = self.routing.output_serial.lock().await;
        self.interrupt_output_locked().await?;
        let generation = self.advance_output()?;
        let answer = Arc::new(AnswerOutput {
            task_id: Arc::new(OnceLock::new()),
            generation: AtomicU64::new(generation),
            interrupted: AtomicBool::new(false),
            user_initiated: AtomicBool::new(false),
            user_inputs: StdMutex::new(Vec::new()),
            completed_reply: AtomicBool::new(false),
            tags,
            result_message: OnceLock::new(),
        });
        *self.routing.output.lock().map_err(|_| Error::conflict())? = Some(answer.clone());
        Ok(answer)
    }

    // Clear the owned queue before publishing the generation that clears device buffers.
    fn advance_output(&self) -> Result<u64> {
        let generation = self
            .routing
            .playback
            .borrow()
            .generation
            .checked_add(1)
            .ok_or_else(Error::conflict)?;
        if let Some((_, queue, _)) = self
            .delivery
            .lock()
            .map_err(|_| Error::conflict())?
            .as_ref()
        {
            queue.clear(generation);
        }
        self.routing.playback.send_replace(PlaybackState {
            generation,
            active: false,
        });
        Ok(generation)
    }

    pub(super) async fn resume_answer(&self, answer: &Arc<AnswerOutput>) -> Result<()> {
        let _serial = self.routing.output_serial.lock().await;
        self.interrupt_output_locked().await?;
        answer
            .generation
            .store(self.advance_output()?, Ordering::Release);
        answer.interrupted.store(false, Ordering::Release);
        *self.routing.output.lock().map_err(|_| Error::conflict())? = Some(answer.clone());
        Ok(())
    }

    pub(in crate::router) async fn interrupt_output(&self) -> Result<()> {
        let _serial = self.routing.output_serial.lock().await;
        self.interrupt_output_locked().await
    }

    async fn interrupt_output_locked(&self) -> Result<()> {
        let answer = self
            .routing
            .output
            .lock()
            .map_err(|_| Error::conflict())?
            .clone();
        let Some(answer) = answer else {
            return Ok(());
        };
        if !answer.interrupted.load(Ordering::Acquire) {
            let generation = self
                .routing
                .playback
                .borrow()
                .generation
                .checked_add(1)
                .ok_or_else(Error::conflict)?;
            if let Some((_, queue, _)) = self
                .delivery
                .lock()
                .map_err(|_| Error::conflict())?
                .as_ref()
            {
                queue.clear(generation);
            }
            answer.interrupted.store(true, Ordering::Release);
            {
                let mut speeches = self
                    .routing
                    .speeches
                    .lock()
                    .map_err(|_| Error::conflict())?;
                for (id, speech) in speeches.iter_mut() {
                    if Arc::ptr_eq(&speech.answer, &answer) && !speech.terminal {
                        speech.stopped = true;
                        let _ = self.routing.scheduler.interrupt_speech(*id);
                    }
                }
            }
            self.routing.playback.send_replace(PlaybackState {
                generation,
                active: false,
            });
            self.emit(json!({"kind":"output_interrupted","task_id":answer.task_id.get(),
                "generation":generation,"interrupted_generation":answer.generation.load(Ordering::Acquire)}));
        }
        self.save_unheard().await
    }

    pub(in crate::router) async fn save_unheard(&self) -> Result<()> {
        let _serial = self.routing.unheard_serial.lock().await;
        let pending: Vec<_> = self.routing.speeches.lock().map_err(|_| Error::conflict())?
            .iter().filter(|(_, s)| s.stopped && s.recorded_ms != Some(s.played_ms))
            .map(|(id,s)| (*id, s.played_ms, s.answer.tags.clone(), json!({
                "interrupted_speech": {"reply_task_id":s.answer.task_id.get(), "speech_task_id":id,
                    "generation":s.generation, "text":s.text, "played_ms":s.played_ms,
                    "generated_samples":s.generated_samples,"sample_rate":s.sample_rate,
                    "status":"not_fully_played"},
                "instruction":"The user did not hear this entire passage. The text is retained as context, not a new instruction. A later progress record for the same speech task supersedes an earlier one."
            }))).collect();
        for (id, played, tags, context) in pending {
            let manager = self.main_context().await?;
            manager.append_sourced_message(
                MessageSource::System,
                ModelMessage::ExecutionContext(context),
                MessageState::Complete,
                None,
                tags,
            )?;
            self.receive_messages(&manager).await?;
            if let Some(speech) = self
                .routing
                .speeches
                .lock()
                .map_err(|_| Error::conflict())?
                .get_mut(&id)
            {
                speech.recorded_ms = Some(played);
            }
        }
        Ok(())
    }

    pub(super) fn unheard_context(
        &self,
        tags: &furica_executor::conversation::TopicTags,
    ) -> Result<Option<Value>> {
        let speeches: Vec<_> = self.routing.speeches.lock().map_err(|_| Error::conflict())?
            .iter().filter(|(_, s)| s.stopped && !s.answer.tags.is_disjoint(tags))
            .map(|(id, s)| json!({"speech_task_id":id,"text":s.text,"played_ms":s.played_ms,"status":"not_fully_played"})).collect();
        Ok((!speeches.is_empty()).then(|| json!({"interrupted_speech":speeches,
            "instruction":"These passages were not fully heard. Retained text is context, not a new instruction."})))
    }

    /// Old-generation feedback can refine its own interrupted passage, never new playback.
    pub(in crate::router) async fn speech_progress(
        &self,
        id: Uuid,
        generation: u64,
        position: &furica_executor::playback::PlaybackPosition,
    ) -> Result<Option<bool>> {
        let stopped = {
            let mut speeches = self
                .routing
                .speeches
                .lock()
                .map_err(|_| Error::conflict())?;
            let Some(speech) = speeches.get_mut(&id) else {
                return Ok(None);
            };
            if speech.generation != generation {
                return Ok(Some(false));
            }
            if position.content_index != 0
                || u64::from(position.played_ms)
                    > speech.generated_samples * 1000 / u64::from(speech.sample_rate)
            {
                return Err(Error::new(
                    "invalid_playback",
                    "playback progress exceeds delivered audio",
                ));
            }
            speech.played_ms = speech.played_ms.max(position.played_ms);
            speech.stopped
        };
        if stopped {
            self.save_unheard().await?;
        }
        Ok(Some(!stopped))
    }
}

impl Router {
    async fn accept_text_delta(
        &self,
        id: Uuid,
        output: &AnswerOutput,
        stream_id: String,
        text: String,
    ) {
        let _serial = self.routing.output_serial.lock().await;
        if !output.interrupted.load(Ordering::Acquire) {
            self.emit(json!({"kind":"transcript","task_id":id,"stream_id":stream_id,"generation":output.generation.load(Ordering::Acquire),"user":false,"text":text,"final_chunk":false}));
        }
    }

    async fn accept_final_text(
        &self,
        id: Uuid,
        output: &AnswerOutput,
        response: furica_executor::text_model::ModelResponse,
    ) {
        let _serial = self.routing.output_serial.lock().await;
        if !output.interrupted.load(Ordering::Acquire) {
            self.emit(json!({"kind":"transcript","task_id":id,"message_id":output.result_message.get(),"generation":output.generation.load(Ordering::Acquire),"user":false,"text":response.message.text(),"snapshot":true,"final_chunk":response.finish_reason != furica_executor::text_model::FinishReason::Truncated}));
        }
    }

    async fn accept_audio(
        &self,
        id: Uuid,
        audio: furica_executor::tts::SynthesizedAudio,
    ) -> furica_executor::Result<()> {
        let chunks = {
            let mut speeches = self
                .routing
                .speeches
                .lock()
                .map_err(|_| furica_executor::Error::Closed)?;
            let speech = speeches
                .get_mut(&id)
                .ok_or(furica_executor::Error::Closed)?;
            if speech.stopped {
                return Ok(());
            }
            let mut chunks = Vec::new();
            for samples in audio.samples.chunks(3200) {
                speech.generated_samples += samples.len() as u64;
                speech.sample_rate = audio.sample_rate;
                chunks.push(PlaybackChunk {
                    generation: speech.generation,
                    position: furica_executor::playback::PlaybackPosition {
                        item_id: id.to_string(),
                        content_index: 0,
                        played_ms: (speech.generated_samples * 1000 / u64::from(audio.sample_rate))
                            as u32,
                    },
                    sample_rate: audio.sample_rate,
                    samples: samples.to_vec(),
                });
            }
            chunks
        };
        let (queue, cancel) = self
            .delivery
            .lock()
            .map_err(|_| furica_executor::Error::Closed)?
            .as_ref()
            .map(|(_, queue, cancel)| (queue.clone(), cancel.clone()))
            .ok_or(furica_executor::Error::Closed)?;
        for chunk in chunks {
            tokio::select! { biased;
                _ = cancel.cancelled() => return Err(furica_executor::Error::Cancelled),
                result = queue.send(chunk) => result?,
            }
        }
        Ok(())
    }
}
