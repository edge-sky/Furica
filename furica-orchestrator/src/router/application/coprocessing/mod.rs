mod memory;

use super::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CoprocessingKind {
    Memory,
}

#[derive(Default)]
struct TaskSlot {
    running: bool,
    recheck: bool,
}

#[derive(Default)]
struct CoprocessingState {
    memory: TaskSlot,
}

impl CoprocessingState {
    fn slot_mut(&mut self, kind: CoprocessingKind) -> &mut TaskSlot {
        match kind {
            CoprocessingKind::Memory => &mut self.memory,
        }
    }
}

pub(super) struct Coprocessing {
    state: StdMutex<CoprocessingState>,
}

struct CoprocessingRunGuard {
    router: Arc<Router>,
    kind: CoprocessingKind,
    armed: bool,
}

impl Drop for CoprocessingRunGuard {
    fn drop(&mut self) {
        if self.armed {
            self.router.routing.coprocessing.finish_run(self.kind, false);
        }
    }
}

impl Coprocessing {
    pub(super) fn new() -> Self {
        Self {
            state: StdMutex::new(CoprocessingState::default()),
        }
    }

    /// Claim execution for `kind`, or mark `recheck` if one is already running.
    /// Returns `true` when the caller should spawn a new worker loop.
    pub(super) fn begin_or_coalesce(&self, kind: CoprocessingKind) -> bool {
        let Ok(mut state) = self.state.lock() else {
            return false;
        };
        let slot = state.slot_mut(kind);
        if slot.running {
            slot.recheck = true;
            false
        } else {
            slot.running = true;
            slot.recheck = false;
            true
        }
    }

    /// Conclude one run iteration. Returns `true` if the worker should loop to re-check.
    pub(super) fn finish_run(&self, kind: CoprocessingKind, allow_recheck: bool) -> bool {
        let Ok(mut state) = self.state.lock() else {
            return false;
        };
        let slot = state.slot_mut(kind);
        if allow_recheck && slot.recheck {
            slot.recheck = false;
            true
        } else {
            slot.running = false;
            slot.recheck = false;
            false
        }
    }
}

impl Router {
    pub(super) async fn on_main_turn_completed(
        self: &Arc<Self>,
        output: &output::AnswerOutput,
        cancelled: CancellationToken,
    ) {
        self.record_main_turn_and_maybe_review(output, cancelled)
            .await;
    }

    pub(super) fn trigger_coprocessing(
        self: &Arc<Self>,
        kind: CoprocessingKind,
        cancelled: CancellationToken,
    ) {
        if self.accepting().is_err() || self.components.current().model_for("reply").is_none() {
            return;
        }
        if !self.routing.coprocessing.begin_or_coalesce(kind) {
            return;
        }
        let router = self.clone();
        let lifetime = self.lifetime.clone();
        tokio::spawn(async move {
            let mut guard = CoprocessingRunGuard {
                router: router.clone(),
                kind,
                armed: true,
            };
            loop {
                let outcome = tokio::select! {
                    biased;
                    _ = lifetime.cancelled() => None,
                    _ = cancelled.cancelled() => None,
                    result = router.execute_coprocessing(kind) => Some(result),
                };
                let succeeded = matches!(outcome, Some(Ok(())));
                let can_continue = succeeded
                    && !lifetime.is_cancelled()
                    && !cancelled.is_cancelled()
                    && router.accepting().is_ok();
                if !router.routing.coprocessing.finish_run(kind, can_continue) {
                    guard.armed = false;
                    break;
                }
            }
        });
    }

    async fn execute_coprocessing(self: &Arc<Self>, kind: CoprocessingKind) -> Result<()> {
        match kind {
            CoprocessingKind::Memory => self.run_memory_review().await,
        }
    }
}
