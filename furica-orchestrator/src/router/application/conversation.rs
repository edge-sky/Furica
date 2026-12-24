use super::*;
use furica_executor::{
    conversation::{MessageCategory, MessageRoute, MessageSource},
    tasks::TaskResult,
    text_model::ModelMessage,
};
use std::collections::BTreeSet;

impl Router {
    pub(super) async fn accept_voice_transcript(
        self: Arc<Self>,
        (text, source): (String, MessageSource),
    ) -> Result<()> {
        let text = crate::voice::domain::normalize_transcript(&text);
        if text.is_empty() {
            return Ok(());
        }
        self.input_from(text, source, None).await
    }

    pub(in crate::router) async fn input_from(
        self: &Arc<Self>,
        text: String,
        source: MessageSource,
        target_main: Option<Uuid>,
    ) -> Result<()> {
        self.accepting()?;
        {
            let state = self.state.lock().await;
            self.usable(&state)?;
        }
        if text.trim().is_empty() || text.len() > 65536 {
            return Err(Error::new(
                "invalid_text",
                "text must contain 1–65536 bytes",
            ));
        }
        let input_guard = self.on_user_input_started();
        let orchestrator = self.clone();
        // Caller disconnection cannot abandon accepted input between routing and persistence.
        tokio::spawn(async move {
            orchestrator
                .accept_message(
                    source,
                    MessageCategory::UserInput,
                    ModelMessage::User(text),
                    target_main,
                    Some(input_guard),
                )
                .await
        })
        .await
        .map_err(|_| Error::retryable("routing_failed", "input worker failed"))?
    }
    pub(super) async fn accept_message(
        self: &Arc<Self>,
        source: MessageSource,
        category: MessageCategory,
        content: ModelMessage,
        target_main: Option<Uuid>,
        input_guard: Option<coprocessing::UserInputGuard>,
    ) -> Result<()> {
        if category == MessageCategory::UserInput {
            self.cancel_idle_timer();
        }
        let _admission = self.routing.ingress.lock().await;
        let result = self
            .accept_message_locked(source, category, content, target_main)
            .await;
        drop(input_guard);
        if result.is_err() && category == MessageCategory::UserInput {
            self.sync_idle_timer().await;
        }
        result
    }

    async fn accept_message_locked(
        self: &Arc<Self>,
        source: MessageSource,
        category: MessageCategory,
        content: ModelMessage,
        target_main: Option<Uuid>,
    ) -> Result<()> {
        self.accepting()?;
        if let Some(target) = target_main
            && !self
                .primary_task()?
                .is_some_and(|main| main.task_id.get() == Some(&target))
        {
            return Err(Error::conflict());
        }
        if self.components.current().model_for("route").is_none() {
            return Err(Error::retryable(
                "model_unavailable",
                "tagging model is not configured",
            ));
        }
        let manager = self.main_context().await?;
        let message = manager.append_input(source, content.clone(), category)?;
        self.receive_messages(&manager).await?;
        let decision = self.decide(message.id, category).await?;
        let input = message.id;
        manager.route_message(input, category, decision.tags.clone(), decision.action)?;
        self.receive_messages(&manager).await?;
        match decision.action {
            MessageRoute::Wait | MessageRoute::Ignore => Ok(()),
            MessageRoute::Direct => {
                match content {
                    ModelMessage::User(text) => self.emit(json!({"kind":"transcript","user":true,"message_id":input,"text":text,"final_chunk":true})),
                    ModelMessage::ExecutionContext(event) if event.get("subtask_completed").is_some() => {
                        self.emit(json!({"kind":"subtask_completed","event":event["subtask_completed"]}));
                    }
                    _ => (),
                }
                self.dispatch_main(input, category, decision.tags).await
            }
        }
    }

    // Caller owns ingress and has persisted the decision together with queue admission.
    pub(super) async fn dispatch_main(
        self: &Arc<Self>,
        input: Uuid,
        category: MessageCategory,
        tags: BTreeSet<String>,
    ) -> Result<()> {
        if let Some(primary) = self.primary_task()? {
            let task = *primary.task_id.get().ok_or_else(Error::conflict)?;
            if primary.tags == tags {
                self.database(move |s| s.assign_input(input)).await?;
                match self.routing.scheduler.steer_input(task, input) {
                    Ok(()) => {
                        if category == MessageCategory::Event {
                            self.emit(json!({"kind":"event_routed","action":"steer","primary_task_id":task}));
                        }
                        return Ok(());
                    }
                    Err(
                        furica_executor::Error::State(_)
                        | furica_executor::Error::Busy(_)
                        | furica_executor::Error::NotFound(_),
                    ) => {
                        self.database(move |s| s.release_input(input)).await?;
                    }
                    Err(error) => {
                        self.database(move |s| s.release_input(input)).await?;
                        return Err(error.into());
                    }
                }
            }
            return Ok(());
        }
        self.start_waiting().await
    }

    async fn decide(self: &Arc<Self>, input: Uuid, category: MessageCategory) -> Result<Decision> {
        let _slot = self.routing.routing_slot.lock().await;
        let scene = if category == MessageCategory::Event {
            "route"
        } else {
            "tag"
        };
        let task = self
            .submit_model_task(
                Purpose::Route,
                Vec::new(),
                Some(self.router_prompt(scene).await?),
                None,
                Some(input),
            )
            .await?;
        let TaskResult::Model(response) = self.wait_routed_task(task).await? else {
            return Err(Error::conflict());
        };
        let recent = if category == MessageCategory::Event {
            self.database(move |store| store.recent_user_tags(input, 3))
                .await?
        } else {
            BTreeSet::new()
        };
        Decision::parse(&response.message.text(), category, &recent)
    }

    pub(in crate::router) async fn resume_waiting(self: &Arc<Self>) {
        let _admission = self.routing.ingress.lock().await;
        if self.components.current().model_for("reply").is_some()
            && self.start_waiting().await.is_err()
        {
            self.emit(json!({"kind":"error","code":"main_dispatch_failed"}));
        }
        self.sync_idle_timer().await;
    }

    // Caller holds ingress. A finished task may still have undelivered steering IDs.
    pub(in crate::router) async fn start_waiting(self: &Arc<Self>) -> Result<()> {
        if self.primary_task()?.is_some() {
            return Ok(());
        }
        self.database(|s| s.release_inputs()).await?;
        let Some(input) = self.database(|s| s.next_input()).await? else {
            return Ok(());
        };
        let manager = self.main_context().await?;
        let tags = self.database(move |s| s.tags(input)).await?;
        self.database(move |s| s.assign_input(input)).await?;
        self.cancel_idle_timer();
        let capacity = self.routing.scheduler.capacity_changes();
        let result = self
            .submit_model_task(
                Purpose::Main,
                Vec::new(),
                self.components.current().instructions.clone(),
                Some((manager, tags)),
                Some(input),
            )
            .await;
        match result {
            Ok(_) => Ok(()),
            Err(error) => {
                self.database(move |s| s.release_input(input)).await?;
                if error.code == "scheduler_full" {
                    self.retry_when_available(capacity);
                    return Ok(());
                }
                Err(error)
            }
        }
    }

    fn retry_when_available(self: &Arc<Self>, mut capacity: watch::Receiver<()>) {
        if self
            .routing
            .waiting_for_capacity
            .swap(true, Ordering::AcqRel)
        {
            return;
        }
        let host = Arc::downgrade(self);
        let stop = self.lifetime.clone();
        tokio::spawn(async move {
            tokio::select! { _ = stop.cancelled() => return, _ = capacity.changed() => () }
            if let Some(host) = host.upgrade() {
                host.routing
                    .waiting_for_capacity
                    .store(false, Ordering::Release);
                host.resume_waiting().await;
            }
        });
    }

    pub(super) async fn finish_main(
        self: &Arc<Self>,
        task: Uuid,
        output: Arc<super::output::AnswerOutput>,
        manager: Conversation,
        completed: bool,
        cancelled: CancellationToken,
    ) {
        if completed && let Some(&input) = output.result_message.get() {
            let retag = async {
                let category = MessageCategory::ExecutionResult;
                let decision = self.decide(input, category).await?;
                manager.annotate_message(input, category, decision.tags)?;
                self.receive_messages(&manager).await
            };
            if retag.await.is_err() {
                self.emit(json!({"kind":"maintenance_failed","task_id":task,"message_id":input}));
            }
            self.on_main_turn_completed(&output, cancelled).await;
        }
        let _admission = self.routing.ingress.lock().await;
        if self.accepting().is_ok() {
            if self.start_waiting().await.is_err() {
                self.emit(json!({"kind":"error","code":"main_dispatch_failed"}));
            }
            self.sync_idle_timer().await;
        }
    }

    pub(super) async fn router_prompt(&self, name: &'static str) -> Result<String> {
        let directory = self.config_store.directory().to_owned();
        let components = self.components.current();
        let workspace = components.config.workspace.clone();
        let max_bytes = components.config.limits.max_context_bytes;
        tokio::task::spawn_blocking(move || {
            use crate::prompts::application::{runtime_variables, timezone_label};
            let template = crate::infrastructure::prompts::load_router_template(&directory, name)?;
            let workspace = workspace.to_string_lossy();
            crate::prompts::render_router(
                name,
                template.as_deref(),
                &runtime_variables(&workspace, &timezone_label()),
                max_bytes,
            )
        })
        .await
        .map_err(|_| Error::config())?
    }
}
