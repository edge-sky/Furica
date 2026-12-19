use super::*;
use furica_executor::conversation::MessageSource;

impl Router {
    pub(crate) async fn user(self: &Arc<Self>, input: UserInput<'_>) -> Result<()> {
        self.accepting()?;
        match input {
            UserInput::Text(text) => self.input_from(text, MessageSource::UserText, None).await,
            UserInput::Steer(task, text) => self.steer_task(task, text).await,
            UserInput::Playback {
                id,
                token,
                generation,
                position,
            } => self.playback(id, token, generation, position).await,
            UserInput::Answer {
                run_id,
                question_id,
                answer,
            } => self.answer_question(run_id, question_id, answer, domain::Responder::User),
            UserInput::Interrupt => {
                let state = self.state.lock().await;
                self.usable(&state)?;
                self.interrupt_output().await
            }
            UserInput::SpeechStarted(channel) | UserInput::Utterance(channel, _) => {
                let state = self.state.lock().await;
                self.usable(&state)?;
                let lease = state
                    .voice
                    .as_ref()
                    .filter(|lease| lease.id == channel && !lease.cancelled.is_cancelled())
                    .ok_or_else(voice_lease::gone)?;
                if let UserInput::Utterance(_, segment) = input {
                    lease.recognition.try_send(segment).map_err(|_| {
                        Error::retryable("backpressure", "speech recognition unavailable")
                    })
                } else {
                    self.interrupt_output().await?;
                    self.emit(json!({"kind":"speech_started"}));
                    Ok(())
                }
            }
        }
    }
}
