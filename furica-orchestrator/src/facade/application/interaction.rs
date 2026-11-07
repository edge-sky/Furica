use super::*;

impl Orchestrator {
    pub async fn interrupt(&self) -> Result<()> {
        self.accepting()?;
        let state = self.state.lock().await;
        self.usable(&state)?;
        self.interrupt_output().await
    }
}
