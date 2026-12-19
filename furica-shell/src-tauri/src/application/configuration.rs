use super::*;
use furica_orchestrator::configuration::application::OrchestratorConfig;

impl ShellState {
    pub(super) async fn configuration(&self, operation: &str, args: Value) -> Result<Value, Value> {
        match operation {
            "configuration" => {
                return serde_json::to_value(
                    self.orchestrator
                        .saved_configuration()
                        .await
                        .map_err(|error| json!(error))?,
                )
                .map_err(|e| Value::String(e.to_string()));
            }
            "configuration_active" => {
                return serde_json::to_value(self.orchestrator.config())
                    .map_err(|e| Value::String(e.to_string()));
            }
            _ => (),
        }
        let _gate = self.gate.lock().await;
        self.accepting()?;
        let save = operation == "configuration_save";
        if save {
            let config: OrchestratorConfig =
                serde_json::from_value(args["configuration"].clone()).map_err(|e| json!({"code":"invalid_configuration", "field":"configuration", "message":format!("Orchestrator 配置结构无效：{e}")}))?;
            self.orchestrator
                .update_configuration(config)
                .await
                .map_err(|error| json!(error))?;
        } else {
            self.orchestrator
                .reload_configuration()
                .await
                .map_err(|error| json!(error))?;
        }
        // Orchestrator owns configuration lifecycle and preserves the lease on model switches.
        if self.orchestrator.health().await["voice_channel_id"].is_null() {
            self.stop_voice().await?;
        }
        if save {
            Ok(json!({"saved":true,"applied":true,"restart_required":false}))
        } else {
            Ok(json!({"applied":true,"restart_required":false}))
        }
    }
}
