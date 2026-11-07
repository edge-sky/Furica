use furica_executor::sessions::{AcpSessionState, SessionEvent, SessionLimits, SessionManager};
use std::time::Duration;
use tokio::sync::broadcast;
use uuid::Uuid;

pub fn limits() -> SessionLimits {
    SessionLimits {
        max_acp_sessions: 2,
        max_runs: 8,
        question_timeout: Duration::from_secs(5),
    }
}

pub async fn wait_run(manager: &SessionManager, run_id: Uuid) -> furica_executor::sessions::Run {
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            let run = manager.run(run_id).unwrap();
            if run.state.is_terminal() {
                return run;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("run reaches a terminal state")
}

pub async fn wait_until(mut condition: impl FnMut() -> bool) {
    tokio::time::timeout(Duration::from_secs(3), async {
        while !condition() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("condition becomes true")
}

pub async fn wait_session(manager: &SessionManager, session_id: Uuid, state: AcpSessionState) {
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if manager.acp_session(session_id).unwrap().state == state {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("session reaches the expected state")
}

pub async fn next_matching(
    events: &mut broadcast::Receiver<SessionEvent>,
    predicate: impl Fn(&SessionEvent) -> bool,
) -> SessionEvent {
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            let event = events.recv().await.expect("task event stream");
            if predicate(&event) {
                return event;
            }
        }
    })
    .await
    .expect("matching task event")
}
