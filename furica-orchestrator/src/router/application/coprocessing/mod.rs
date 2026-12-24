//! Shared asynchronous coprocessing coordination for memory review and attention maintenance.
mod attention;
mod memory;

use super::*;
use std::sync::atomic::AtomicUsize;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CoprocessingKind {
    Memory,
    Attention,
}

#[derive(Default)]
struct TaskSlot {
    running: bool,
    recheck: bool,
}

#[derive(Default)]
struct CoprocessingState {
    memory: TaskSlot,
    attention: TaskSlot,
    timer_generation: u64,
    timer_cancel: Option<CancellationToken>,
}

impl CoprocessingState {
    fn slot_mut(&mut self, kind: CoprocessingKind) -> &mut TaskSlot {
        match kind {
            CoprocessingKind::Memory => &mut self.memory,
            CoprocessingKind::Attention => &mut self.attention,
        }
    }
}

pub(super) struct Coprocessing {
    state: StdMutex<CoprocessingState>,
    active_inputs: AtomicUsize,
}

pub(super) struct UserInputGuard {
    router: Arc<Router>,
}

impl Drop for UserInputGuard {
    fn drop(&mut self) {
        self.router
            .routing
            .coprocessing
            .active_inputs
            .fetch_sub(1, Ordering::AcqRel);
    }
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
            active_inputs: AtomicUsize::new(0),
        }
    }

    pub(super) fn has_active_inputs(&self) -> bool {
        self.active_inputs.load(Ordering::Acquire) > 0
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

    pub(super) fn cancel_idle_timer(&self) {
        if let Ok(mut state) = self.state.lock() {
            state.timer_generation = state.timer_generation.wrapping_add(1);
            if let Some(cancel) = state.timer_cancel.take() {
                cancel.cancel();
            }
            // Any earlier silence trigger waiting to recheck is invalidated by new activity.
            state.attention.recheck = false;
        }
    }

    fn arm_idle_timer(&self) -> Option<(u64, CancellationToken)> {
        let mut state = self.state.lock().ok()?;
        state.timer_generation = state.timer_generation.wrapping_add(1);
        if let Some(old) = state.timer_cancel.take() {
            old.cancel();
        }
        let token = CancellationToken::new();
        state.timer_cancel = Some(token.clone());
        Some((state.timer_generation, token))
    }

    fn consume_idle_timer(&self, generation: u64) -> bool {
        let Ok(mut state) = self.state.lock() else {
            return false;
        };
        if state.timer_generation != generation {
            return false;
        }
        state.timer_cancel = None;
        true
    }
}

impl Router {
    pub(super) fn on_user_input_started(self: &Arc<Self>) -> UserInputGuard {
        self.routing
            .coprocessing
            .active_inputs
            .fetch_add(1, Ordering::AcqRel);
        self.cancel_idle_timer();
        UserInputGuard {
            router: self.clone(),
        }
    }

    pub(super) fn cancel_idle_timer(&self) {
        self.routing.coprocessing.cancel_idle_timer();
    }

    /// Arm the single-shot silence timer only when Main is idle and no waiting inputs exist.
    pub(super) async fn sync_idle_timer(self: &Arc<Self>) {
        if !self.is_idle_for_attention().await {
            return;
        }
        let components = self.components.current();
        let delay = components.attention_idle_delay;
        let components_cancel = components.cancelled.clone();
        let lifetime = self.lifetime.clone();
        let Some((generation, timer_cancel)) = self.routing.coprocessing.arm_idle_timer() else {
            return;
        };
        let router = self.clone();
        tokio::spawn(async move {
            tokio::select! {
                biased;
                _ = lifetime.cancelled() => return,
                _ = components_cancel.cancelled() => return,
                _ = timer_cancel.cancelled() => return,
                _ = tokio::time::sleep(delay) => (),
            }
            if !router.routing.coprocessing.consume_idle_timer(generation) {
                return;
            }
            if !router.is_idle_for_attention().await {
                return;
            }
            router.trigger_coprocessing(CoprocessingKind::Attention, components_cancel);
        });
    }

    pub(super) async fn is_idle_for_attention(&self) -> bool {
        if self.accepting().is_err()
            || self.routing.coprocessing.has_active_inputs()
            || self.primary_task().ok().flatten().is_some()
        {
            return false;
        }
        match self.database(|s| s.next_input()).await {
            Ok(None) => {}
            Ok(Some(_)) | Err(_) => return false,
        }
        self.accepting().is_ok()
            && !self.routing.coprocessing.has_active_inputs()
            && self.primary_task().ok().flatten().is_none()
    }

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
            CoprocessingKind::Attention => self.run_attention_maintenance().await,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::attention::ATTENTION_IDLE_DELAY;

    #[test]
    fn coprocessing_slot_enforces_mutual_exclusion_and_coalesces_recheck() {
        let coord = Coprocessing::new();
        assert!(coord.begin_or_coalesce(CoprocessingKind::Memory));
        // Concurrent triggers of the same kind coalesce into a single recheck.
        assert!(!coord.begin_or_coalesce(CoprocessingKind::Memory));
        assert!(!coord.begin_or_coalesce(CoprocessingKind::Memory));
        // Different kind is independent and can run concurrently.
        assert!(coord.begin_or_coalesce(CoprocessingKind::Attention));

        // Successful completion with pending recheck continues once, then exits.
        assert!(coord.finish_run(CoprocessingKind::Memory, true));
        assert!(!coord.finish_run(CoprocessingKind::Memory, true));

        // Failed or cancelled run clears recheck instead of spinning.
        assert!(!coord.begin_or_coalesce(CoprocessingKind::Attention));
        assert!(!coord.finish_run(CoprocessingKind::Attention, false));
        // Next trigger can start fresh.
        assert!(coord.begin_or_coalesce(CoprocessingKind::Attention));
        assert!(!coord.finish_run(CoprocessingKind::Attention, true));

        // Cancelling the idle timer clears a stale pending Attention recheck without touching Memory.
        assert!(coord.begin_or_coalesce(CoprocessingKind::Memory));
        assert!(!coord.begin_or_coalesce(CoprocessingKind::Memory));
        assert!(coord.begin_or_coalesce(CoprocessingKind::Attention));
        assert!(!coord.begin_or_coalesce(CoprocessingKind::Attention));
        coord.cancel_idle_timer();
        assert!(!coord.finish_run(CoprocessingKind::Attention, true));
        assert!(coord.finish_run(CoprocessingKind::Memory, true));
        assert!(!coord.finish_run(CoprocessingKind::Memory, true));
    }

    #[tokio::test(start_paused = true)]
    async fn silence_timer_cancels_at_50s_and_fires_once_after_full_60s() {
        let coord = Arc::new(Coprocessing::new());
        let fired = Arc::new(std::sync::atomic::AtomicUsize::new(0));

        let spawn_timer = |coord: Arc<Coprocessing>, fired: Arc<std::sync::atomic::AtomicUsize>| {
            let (generation, cancel) = coord.arm_idle_timer().unwrap();
            tokio::spawn(async move {
                tokio::select! {
                    biased;
                    _ = cancel.cancelled() => return,
                    _ = tokio::time::sleep(ATTENTION_IDLE_DELAY) => (),
                }
                if coord.consume_idle_timer(generation) {
                    fired.fetch_add(1, Ordering::AcqRel);
                }
            })
        };

        // First idle period: interrupted at 50s -> must NOT fire.
        let first = spawn_timer(coord.clone(), fired.clone());
        tokio::time::advance(Duration::from_secs(50)).await;
        tokio::task::yield_now().await;
        assert_eq!(fired.load(Ordering::Acquire), 0);
        coord.cancel_idle_timer();
        first.await.unwrap();
        assert_eq!(fired.load(Ordering::Acquire), 0);

        // Second idle period: 59s not yet fired; at 60s fires once; staying silent for +180s does not repeat.
        let second = spawn_timer(coord.clone(), fired.clone());
        tokio::time::advance(Duration::from_secs(59)).await;
        tokio::task::yield_now().await;
        assert_eq!(fired.load(Ordering::Acquire), 0);

        tokio::time::advance(Duration::from_secs(1)).await;
        second.await.unwrap();
        assert_eq!(fired.load(Ordering::Acquire), 1);

        tokio::time::advance(Duration::from_secs(180)).await;
        tokio::task::yield_now().await;
        assert_eq!(fired.load(Ordering::Acquire), 1);
    }
}
