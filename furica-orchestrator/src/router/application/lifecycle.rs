use super::*;

impl Router {
    pub async fn shutdown(&self) -> Result<()> {
        let _update = self.components.update_lock.lock().await;
        if self.stopped.swap(true, Ordering::AcqRel) {
            return Ok(());
        }
        self.lifetime.cancel();
        self.cancel_idle_timer();
        let mut state = self.state.lock().await;
        let voice = self
            .close_voice_locked(&mut state, "orchestrator_shutdown")
            .await;
        let tasks = self.stop_routed_tasks().await;
        let executors = self.components.current().shutdown().await;
        voice.and(tasks).and(executors)
    }
}
