//! Answer delivery and speech reconciliation are independent of task cancellation.
use super::*;
use furica_executor::{
    sessions::{MessageSource, MessageState},
    text_model::ModelMessage,
};
use std::sync::{OnceLock, atomic::AtomicU64};

pub(in crate::facade::application) struct AnswerOutput {
    pub task_id: Arc<OnceLock<Uuid>>,
    pub owner: Uuid,
    pub generation: AtomicU64,
    pub interrupted: AtomicBool,
    pub steered: Mutex<VecDeque<String>>,
}

pub(in crate::facade::application) struct SpeechDelivery {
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

impl Orchestrator {
    pub(in crate::facade::application) fn primary_task(&self) -> Result<Option<Arc<AnswerOutput>>> {
        let mut primary = self.routing.primary.lock().map_err(|_| Error::conflict())?;
        let running = primary
            .as_ref()
            .and_then(|answer| answer.task_id.get())
            .is_some_and(|id| {
                self.routing
                    .scheduler
                    .query(*id)
                    .is_ok_and(|s| !s.state.is_terminal())
            });
        if !running {
            *primary = None;
        }
        Ok(primary.clone())
    }

    pub(super) async fn new_answer(&self, owner: Uuid) -> Result<Arc<AnswerOutput>> {
        let _serial = self.routing.output_serial.lock().await;
        self.interrupt_output_locked().await?;
        let generation = self.advance_output()?;
        let answer = Arc::new(AnswerOutput {
            task_id: Arc::new(OnceLock::new()),
            owner,
            generation: AtomicU64::new(generation),
            interrupted: AtomicBool::new(false),
            steered: Mutex::new(VecDeque::new()),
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

    pub(in crate::facade::application) async fn interrupt_output(&self) -> Result<()> {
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

    pub(in crate::facade::application) async fn save_unheard(&self) -> Result<()> {
        let _serial = self.routing.unheard_serial.lock().await;
        let pending: Vec<_> = self.routing.speeches.lock().map_err(|_| Error::conflict())?
            .iter().filter(|(_, s)| s.stopped && s.recorded_ms != Some(s.played_ms))
            .map(|(id,s)| (*id, s.answer.owner, s.played_ms, json!({
                "interrupted_speech": {"reply_task_id":s.answer.task_id.get(), "speech_task_id":id,
                    "generation":s.generation, "text":s.text, "played_ms":s.played_ms,
                    "generated_samples":s.generated_samples,"sample_rate":s.sample_rate,
                    "status":"not_fully_played"},
                "instruction":"The user did not hear this entire passage. The text is retained as context, not a new instruction. A later progress record for the same speech task supersedes an earlier one."
            }))).collect();
        for (id, owner, played, context) in pending {
            let manager = self.routed_context(owner).await?;
            manager.append_message(
                owner,
                MessageSource::System,
                ModelMessage::ExecutionContext(context),
                MessageState::Complete,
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

    pub(super) fn unheard_context(&self, owner: Uuid) -> Result<Option<Value>> {
        let speeches: Vec<_> = self.routing.speeches.lock().map_err(|_| Error::conflict())?
            .iter().filter(|(_, s)| s.answer.owner == owner && s.stopped)
            .map(|(id, s)| json!({"speech_task_id":id,"text":s.text,"played_ms":s.played_ms,"status":"not_fully_played"})).collect();
        Ok((!speeches.is_empty()).then(|| json!({"interrupted_speech":speeches,
            "instruction":"These passages were not fully heard. Retained text is context, not a new instruction."})))
    }

    /// Old-generation feedback can refine its own interrupted passage, never new playback.
    pub(in crate::facade::application) async fn speech_progress(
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
                    400,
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
