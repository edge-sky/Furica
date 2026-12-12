use super::*;
use furica_executor::{
    conversation::MessageSource,
    stt::Utterance,
    tasks::{TaskRequest, TaskResult},
};
use tokio::sync::mpsc;

impl Router {
    pub(super) fn recognition_channel(
        self: &Arc<Self>,
        cancel: CancellationToken,
    ) -> mpsc::Sender<Utterance> {
        let (sender, mut segments) = mpsc::channel(8);
        let weak = Arc::downgrade(self);
        tokio::spawn(async move {
            loop {
                let utterance = tokio::select! {
                    biased;
                    _ = cancel.cancelled() => break,
                    segment = segments.recv() => match segment { Some(segment) => segment, None => break },
                };
                let Some(host) = weak.upgrade() else { break };
                if let Some(transcript) = host.recognize(utterance, &cancel).await
                    && !cancel.is_cancelled()
                    && host
                        .clone()
                        .accept_voice_transcript(transcript)
                        .await
                        .is_err()
                {
                    host.emit(json!({"kind":"error","code":"voice_routing_failed"}));
                }
            }
        });
        sender
    }

    async fn recognize(
        self: &Arc<Self>,
        utterance: Utterance,
        cancel: &CancellationToken,
    ) -> Option<(String, MessageSource)> {
        let components = self.components.current();
        let Some(model) = components.stt.clone() else {
            cancel.cancel();
            return None;
        };
        let source = MessageSource::UserVoice {
            stt: model.source().map(str::to_owned),
        };
        let limits = &components.config.limits;
        let request = TaskRequest::Transcribe {
            utterance,
            model,
            max_utterance: Duration::from_millis(limits.max_utterance_ms),
            max_text_bytes: limits.max_context_bytes,
            timeout: Duration::from_millis(limits.inference_timeout_ms),
        };
        let Ok(task) = self.submit_routed_task(request, Purpose::Recognition).await else {
            cancel.cancel();
            return None;
        };
        let id = task.id;
        let result = tokio::select! {
            biased;
            _ = cancel.cancelled() => { let _ = self.cancel_task(id); return None; },
            result = self.wait_routed_task(task) => result,
        };
        match result {
            Ok(TaskResult::Transcript(text)) => Some((text, source)),
            _ => {
                self.emit(json!({"kind":"error","code":"recognition_failed"}));
                None
            }
        }
    }
}
