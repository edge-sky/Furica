//! Receive Executor business messages. Database commits and runtime acknowledgement stay in Orchestrator.
use super::*;

pub(super) async fn receive(
    manager: &SessionManager,
    store: Arc<SessionStore>,
    serial: Arc<Mutex<()>>,
) -> Result<()> {
    let guard = serial.lock_owned().await;
    let manager = manager.clone();
    // The worker owns serialization through commit + acknowledgement, even if its caller is cancelled.
    tokio::task::spawn_blocking(move || {
        let _guard = guard;
        while let Some((sequence, messages)) = manager.pending_messages()? {
            store.receive(manager.delivery_id(), sequence, &messages)?;
            manager.acknowledge_messages(sequence).map_err(|_| {
                Error::new(
                    503,
                    "message_acknowledgement_failed",
                    "received messages could not be acknowledged by the runtime",
                )
            })?;
        }
        Ok(())
    })
    .await
    .map_err(|_| Error::storage())?
}

impl Orchestrator {
    pub async fn flush(&self) -> Result<()> {
        for manager in self.routing.contexts.lock().await.values() {
            self.receive_messages(manager).await?;
        }
        Ok(())
    }
    pub(super) async fn database<T: Send + 'static>(
        &self,
        operation: impl FnOnce(&SessionStore) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        let store = self.store.clone();
        tokio::task::spawn_blocking(move || operation(&store))
            .await
            .map_err(|_| Error::storage())?
    }
    pub(super) async fn receive_messages(&self, manager: &SessionManager) -> Result<()> {
        let result = receive(manager, self.store.clone(), self.receiver_serial.clone()).await;
        self.storage_healthy
            .store(result.is_ok(), Ordering::Release);
        self.emit(json!({"kind":"storage","healthy":result.is_ok()}));
        result
    }
}
