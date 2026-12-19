//! One application boundary for saved updates and explicit reloads.
use super::*;
use crate::{configuration::application::items, infrastructure::config_items};

impl Router {
    pub async fn update_configuration(self: &Arc<Self>, config: OrchestratorConfig) -> Result<()> {
        let orchestrator = self.clone();
        // Finish applying the configuration even if the caller stops waiting.
        tokio::spawn(async move { orchestrator.apply_configuration(Some(config)).await })
            .await
            .map_err(|_| {
                Error::retryable("configuration_update_failed", "configuration worker failed")
            })?
    }

    pub async fn reload_configuration(self: &Arc<Self>) -> Result<()> {
        let orchestrator = self.clone();
        tokio::spawn(async move { orchestrator.apply_configuration(None).await })
            .await
            .map_err(|_| {
                Error::retryable("configuration_update_failed", "configuration worker failed")
            })?
    }

    pub async fn saved_configuration(&self) -> Result<OrchestratorConfig> {
        let store = self.config_store.clone();
        tokio::task::spawn_blocking(move || store.read())
            .await
            .map_err(|_| Error::storage())?
    }

    /// Save one bound configuration item without rebuilding the running task.
    /// Model changes publish for later tasks. Startup fields stay saved until process restart.
    /// Other changes stay saved until reload. Pending values are not copied into the live task.
    /// Like `update_configuration`, the write keeps running if the caller stops waiting.
    pub(super) async fn commit_model_edit(
        self: &Arc<Self>,
        key: String,
        value: Value,
    ) -> Result<Value> {
        let orchestrator = self.clone();
        tokio::spawn(async move { orchestrator.apply_model_edit(key, value).await })
            .await
            .map_err(|_| {
                Error::retryable("configuration_update_failed", "configuration worker failed")
            })?
    }

    async fn apply_model_edit(self: &Arc<Self>, key: String, value: Value) -> Result<Value> {
        let _update = self.components.update_lock.lock().await;
        if self.stopped.load(Ordering::Acquire) {
            return Err(Error::retryable(
                "orchestrator_not_ready",
                "orchestrator has stopped",
            ));
        }
        let current = self.components.current();
        if current.cancelled.is_cancelled() {
            return Err(Error::retryable(
                "orchestrator_not_ready",
                "orchestrator has stopped",
            ));
        }
        let directory = self.config_store.directory().to_owned();
        let items = tokio::task::spawn_blocking(move || config_items::load(&directory))
            .await
            .map_err(|_| {
                Error::retryable("configuration_update_failed", "configuration worker failed")
            })??;
        let mut saved = self.saved_configuration().await?;
        let snapshot = saved.clone();
        let mut stored = items::assign(&mut saved, &current.config, &items, &key, &value)?;
        let effect = stored
            .get("effect")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        match effect.as_str() {
            "later_tasks" => {
                if Self::without_models(&snapshot)? != Self::without_models(&saved)? {
                    return Err(Error::conflict());
                }
                self.publish_models(current, saved).await?;
                // assign compared the pre-publish task. The models are live now, matching read_config.
                if let Some(object) = stored.as_object_mut() {
                    object.insert("pending".to_owned(), json!(false));
                }
                Ok(stored)
            }
            "reload" | "restart" => {
                if snapshot.models != saved.models {
                    return Err(Error::conflict());
                }
                // A pending startup value must not block this save or be treated as applied.
                // Shell save and reload still reject those fields in `apply_configuration_locked`.
                let store = self.config_store.clone();
                tokio::task::spawn_blocking(move || store.save(&saved))
                    .await
                    .map_err(|_| Error::storage())??;
                self.emit(json!({"kind":"configuration_changed","applied":false,"pending":effect}));
                Ok(stored)
            }
            _ => Err(Error::conflict()),
        }
    }

    async fn apply_configuration(
        self: &Arc<Self>,
        supplied: Option<OrchestratorConfig>,
    ) -> Result<()> {
        let _update = self.components.update_lock.lock().await;
        self.apply_configuration_locked(supplied).await
    }

    async fn apply_configuration_locked(
        self: &Arc<Self>,
        supplied: Option<OrchestratorConfig>,
    ) -> Result<()> {
        if self.stopped.load(Ordering::Acquire) {
            return Err(Error::retryable(
                "orchestrator_not_ready",
                "orchestrator has stopped",
            ));
        }
        let save = supplied.is_some();
        let config = match supplied {
            Some(config) => config,
            None => self.saved_configuration().await?,
        };
        config.validate()?;
        self.check_startup_configuration(&config)?;
        let current = self.components.current();
        if current.config.workspace != config.workspace {
            let workspace = config.workspace.clone();
            let available = tokio::task::spawn_blocking(move || workspace.is_dir())
                .await
                .unwrap_or(false);
            if !available {
                return Err(Error::configuration(
                    "workspace",
                    "无法访问此工作区，请选择仍可访问的文件夹。",
                ));
            }
        }
        // Catalog and selection updates preserve live tasks, audio and Agent resources.
        let mut active = serde_json::to_value(&current.config).map_err(|_| Error::config())?;
        let mut next = serde_json::to_value(&config).map_err(|_| Error::config())?;
        active.as_object_mut().unwrap().remove("models");
        next.as_object_mut().unwrap().remove("models");
        if save && active == next && !current.cancelled.is_cancelled() {
            return self.publish_models(current, config).await;
        }
        let candidate = Arc::new(
            self.components
                .prepare(&config, self.config_store.directory())
                .await?,
        );
        self.updating.store(true, Ordering::Release);
        let result = self.replace_components(candidate.clone(), save).await;
        self.updating.store(false, Ordering::Release);
        if result.is_ok() {
            self.resume_waiting().await;
        }
        if result.is_err() {
            let _ = candidate.shutdown().await;
        }
        self.emit(json!({"kind":"configuration_changed","applied":result.is_ok()}));
        result
    }

    async fn publish_models(
        self: &Arc<Self>,
        current: Arc<crate::infrastructure::components::Components>,
        config: OrchestratorConfig,
    ) -> Result<()> {
        // Keep unsaved speech, ACP and limits live. The saved document can already contain them.
        let mut memory = current.config.clone();
        memory.models = config.models.clone();
        let models = crate::infrastructure::components::build_models(&memory.models)?;
        let instructions = crate::infrastructure::components::load_instructions(
            &memory,
            self.config_store.directory(),
        )
        .await?;
        let candidate = Arc::new(current.with_models(memory, instructions, models));
        let _admission = self.state.lock().await;
        let store = self.config_store.clone();
        tokio::task::spawn_blocking(move || store.save(&config))
            .await
            .map_err(|_| Error::storage())??;
        self.components.publish(candidate);
        drop(_admission);
        self.resume_waiting().await;
        self.emit(json!({"kind":"configuration_changed","applied":true}));
        Ok(())
    }

    fn without_models(config: &OrchestratorConfig) -> Result<Value> {
        let mut value = serde_json::to_value(config).map_err(|_| Error::config())?;
        value
            .as_object_mut()
            .ok_or_else(Error::config)?
            .remove("models");
        Ok(value)
    }

    fn check_startup_configuration(&self, candidate: &OrchestratorConfig) -> Result<()> {
        let current = self.components.current();
        let active = &current.config;
        let changed = if active.limits.channel_capacity != candidate.limits.channel_capacity {
            Some((
                "limits.channel_capacity",
                "修改此启动配置需要重启，请恢复当前值后保存其他设置。",
            ))
        } else if active.limits.context_max_bytes != candidate.limits.context_max_bytes {
            Some((
                "limits.context_max_bytes",
                "修改此启动配置需要重启，请恢复当前值后保存其他设置。",
            ))
        } else {
            None
        };
        match changed {
            Some((field, message)) => {
                Err(Error::new("restart_required", message).with_field(field))
            }
            None => Ok(()),
        }
    }

    async fn replace_components(&self, candidate: Arc<Components>, save: bool) -> Result<()> {
        // All business admission takes this lock before using a capability instance.
        let mut state = self.state.lock().await;
        state.ready = false;
        let old = self.components.current();
        old.cancelled.cancel();
        let voice = self
            .close_voice_locked(&mut state, "configuration_updated")
            .await;
        let routed = self.stop_routed_tasks().await;
        let executors = old.shutdown().await;
        // Finish every cleanup before deciding whether the new group can be published.
        voice.and(routed).and(executors)?;
        if save {
            let store = self.config_store.clone();
            let resources = candidate.clone();
            tokio::task::spawn_blocking(move || store.save(&resources.config))
                .await
                .map_err(|_| Error::storage())??;
        }
        // No fallible I/O after SQL commit. Pending callers observe the new group only.
        self.components.publish(candidate);
        state.ready = true;
        Ok(())
    }
}
