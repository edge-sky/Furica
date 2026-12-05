use super::*;

impl ShellState {
    pub fn new(orchestrator: Arc<Orchestrator>) -> Arc<Self> {
        Arc::new(Self {
            orchestrator,
            gate: Mutex::new(()),
            voice: Mutex::new(None),
            stopping: AtomicBool::new(false),
            stopped: AtomicBool::new(false),
            events_stop: CancellationToken::new(),
        })
    }

    pub async fn shutdown(&self) -> Result<(), String> {
        self.stopping.store(true, Ordering::Release);
        let _gate = self.gate.lock().await;
        self.events_stop.cancel();
        let voice = self.stop_voice().await;
        let orchestrator = self
            .orchestrator
            .shutdown()
            .await
            .map_err(orchestrator_error);
        self.stopped.store(true, Ordering::Release);
        voice.and(orchestrator)
    }

    pub fn forward_events(self: &Arc<Self>, app: AppHandle) {
        let window = |events| forward_to_window(app, events, self.events_stop.clone());
        tauri::async_runtime::spawn(furica_orchestrator::router::deliver(
            window,
            self.orchestrator.subscribe(),
        ));
    }
}

async fn forward_to_window(
    app: AppHandle,
    mut events: tokio::sync::broadcast::Receiver<Value>,
    stop: CancellationToken,
) {
    loop {
        tokio::select! {
            biased;
            _ = stop.cancelled() => break,
            event = events.recv() => {
                let value = match event {
                    Ok(value) => value,
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => json!({"kind":"resync"}),
                    Err(_) => break,
                };
                let _ = app.emit("orchestrator-event", value);
            }
        }
    }
}
