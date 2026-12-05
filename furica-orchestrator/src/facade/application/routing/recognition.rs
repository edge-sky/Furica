use super::*;
use furica_executor::{
    sessions::MessageSource,
    stt::Utterance,
    tasks::{TaskRequest, TaskResult},
};
use tokio::sync::mpsc;

impl Orchestrator {
    pub(super) fn recognition_channel<F>(
        self: &Arc<Self>,
        cancel: CancellationToken,
        on_transcript: impl Fn(Arc<Self>, (String, MessageSource)) -> F + Send + 'static,
    ) -> mpsc::Sender<Utterance>
    where
        F: std::future::Future<Output = Result<()>> + Send,
    {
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
                let transcript =
                    deliver(|segment| host.recognize(segment, &cancel), utterance).await;
                if let Some(transcript) = transcript {
                    let target = |transcript| on_transcript(host.clone(), transcript);
                    if deliver(target, transcript).await.is_err() {
                        host.emit(json!({"kind":"error","code":"voice_routing_failed"}));
                    }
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
        let submit = |request| self.submit_routed_task(request, None, "recognition", None);
        let Ok(id) = deliver(submit, request).await else {
            cancel.cancel();
            return None;
        };
        let result = tokio::select! {
            biased;
            _ = cancel.cancelled() => { let _ = self.cancel_task(id); return None; },
            result = self.wait_routed_task(id, None) => result,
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
