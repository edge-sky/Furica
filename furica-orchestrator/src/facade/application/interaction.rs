use super::*;

impl Orchestrator {
    pub async fn interrupt(&self) -> Result<()> {
        self.accepting()?;
        let state = self.state.lock().await;
        self.usable(&state)?;
        let tasks: Vec<_> = self
            .routing
            .associations
            .lock()
            .map_err(|_| Error::conflict())?
            .iter()
            .filter(|(_, (_, purpose))| matches!(*purpose, "reply" | "clarify" | "speech"))
            .map(|(id, _)| *id)
            .filter(|id| {
                self.routing
                    .scheduler
                    .query(*id)
                    .is_ok_and(|s| !s.state.is_terminal())
            })
            .collect();
        if !tasks.is_empty() {
            for id in tasks {
                self.routing.scheduler.cancel(id)?;
            }
            self.routing.playback.send_modify(|state| {
                state.generation += 1;
                state.active = false;
            });
            return Ok(());
        }
        Ok(())
    }
}
