//! Receive Executor business messages. Database commits and runtime acknowledgement stay in Router.
use super::*;

pub(super) async fn receive(
    manager: &Conversation,
    store: Arc<JournalStore>,
    serial: Arc<Mutex<()>>,
) -> Result<bool> {
    let guard = serial.lock_owned().await;
    let manager = manager.clone();
    // The worker owns serialization through commit + acknowledgement, even if its caller is cancelled.
    tokio::task::spawn_blocking(move || {
        let _guard = guard;
        let mut changed = false;
        while let Some((sequence, messages)) = manager.pending_messages()? {
            store.receive(manager.delivery_id(), sequence, &messages)?;
            changed = true;
            manager.acknowledge_messages(sequence).map_err(|_| {
                Error::retryable(
                    "message_acknowledgement_failed",
                    "received messages could not be acknowledged by the runtime",
                )
            })?;
        }
        Ok(changed)
    })
    .await
    .map_err(|_| Error::storage())?
}

impl Router {
    pub async fn flush(&self) -> Result<()> {
        if let Some(main) = self.routing.main.lock().await.as_ref() {
            self.receive_messages(&main.manager).await?;
        }
        Ok(())
    }
    pub(super) async fn database<T: Send + 'static>(
        &self,
        operation: impl FnOnce(&JournalStore) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        let store = self.store.clone();
        tokio::task::spawn_blocking(move || operation(&store))
            .await
            .map_err(|_| Error::storage())?
    }
    pub(super) async fn receive_messages(&self, manager: &Conversation) -> Result<()> {
        let result = receive(manager, self.store.clone(), self.receiver_serial.clone()).await;
        Self::storage_change(&self.storage_healthy, &self.events, result)
    }
    pub(super) fn storage_change(
        storage: &AtomicBool,
        events: &broadcast::Sender<Value>,
        result: Result<bool>,
    ) -> Result<()> {
        let healthy = result.is_ok();
        if storage.swap(healthy, Ordering::AcqRel) != healthy {
            let _ = events.send(json!({"kind":"storage","healthy":healthy}));
        }
        if result? {
            let _ = events.send(json!({"kind":"journal_changed"}));
        }
        Ok(())
    }
}
