//! One application boundary for saved updates and explicit reloads.
use super::*;

impl Orchestrator {
    pub async fn update_configuration(self: &Arc<Self>, config: OrchestratorConfig) -> Result<()> {
        let orchestrator = self.clone();
        // A disconnected HTTP caller must not abandon a partially stopped runtime.
        tokio::spawn(async move { orchestrator.apply_configuration(Some(config)).await })
            .await
            .map_err(|_| {
                Error::new(
                    503,
                    "configuration_update_failed",
                    "configuration worker failed",
                )
            })?
    }

    pub async fn reload_configuration(self: &Arc<Self>) -> Result<()> {
        let orchestrator = self.clone();
        tokio::spawn(async move { orchestrator.apply_configuration(None).await })
            .await
            .map_err(|_| {
                Error::new(
                    503,
                    "configuration_update_failed",
                    "configuration worker failed",
                )
            })?
    }

    pub async fn saved_configuration(&self) -> Result<OrchestratorConfig> {
        let store = self.config_store.clone();
        tokio::task::spawn_blocking(move || store.read())
            .await
            .map_err(|_| Error::storage())?
    }

    async fn apply_configuration(&self, supplied: Option<OrchestratorConfig>) -> Result<()> {
        let _update = self.components.update_lock.lock().await;
        if self.stopped.load(Ordering::Acquire) {
            return Err(Error::new(
                503,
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
        // Catalog and selection updates preserve live tasks, audio and Agent resources.
        let mut active = serde_json::to_value(&current.config).map_err(|_| Error::config())?;
        let mut next = serde_json::to_value(&config).map_err(|_| Error::config())?;
        active.as_object_mut().unwrap().remove("models");
        next.as_object_mut().unwrap().remove("models");
        if save && active == next && !current.cancelled.is_cancelled() {
            let models = crate::infrastructure::components::build_models(&config.models)?;
            let instructions = crate::infrastructure::components::load_instructions(
                &config,
                self.config_store.directory(),
            )
            .await?;
            let candidate = Arc::new(current.with_models(config, instructions, models));
            let _admission = self.state.lock().await;
            let store = self.config_store.clone();
            let resources = candidate.clone();
            tokio::task::spawn_blocking(move || store.save(&resources.config))
                .await
                .map_err(|_| Error::storage())??;
            self.components.publish(candidate);
            self.emit(json!({"kind":"configuration_changed","applied":true}));
            return Ok(());
        }
        let candidate = Arc::new(
            self.components
                .prepare(&config, self.config_store.directory())
                .await?,
        );
        self.updating.store(true, Ordering::Release);
        let result = self.replace_components(candidate.clone(), save).await;
        self.updating.store(false, Ordering::Release);
        if result.is_err() {
            let _ = candidate.shutdown().await;
        }
        self.emit(json!({"kind":"configuration_changed","applied":result.is_ok()}));
        result
    }

    fn check_startup_configuration(&self, candidate: &OrchestratorConfig) -> Result<()> {
        let current = self.components.current();
        let active = &current.config;
        let changed = if active.http.listen != candidate.http.listen {
            Some((
                "http.listen",
                "修改此启动配置需要重启，请恢复当前值后保存其他设置。",
            ))
        } else if active.http.token != candidate.http.token {
            Some((
                "http.token",
                "修改此启动配置需要重启，请恢复当前值后保存其他设置。",
            ))
        } else if active.http.allowed_origins != candidate.http.allowed_origins {
            Some((
                "http.allowed_origins",
                "修改此启动配置需要重启，请恢复当前值后保存其他设置。",
            ))
        } else if active.workspace != candidate.workspace {
            Some((
                "workspace",
                "修改此启动配置需要重启，请恢复当前值后保存其他设置。",
            ))
        } else if active.limits.channel_capacity != candidate.limits.channel_capacity {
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
                Err(Error::new(409, "restart_required", message).with_field(field))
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
