//! Internal behavior tests for session-bound ACP rounds and the question loop.

use std::{sync::Arc, time::Duration};

use furica_executor::sessions::{
    AcpSessionState, Answer, QuestionState, RunState, SessionData, SessionEvent, SessionLimits,
    SessionManager,
};
use serde_json::json;
use uuid::Uuid;
#[path = "../support/orchestrator.rs"]
mod orchestrator_fixture;
use orchestrator_fixture::*;

#[path = "../support/task.rs"]
pub(crate) mod task_fixture;
use task_fixture::{FakeExecutor, FakeState};

fn setup(limits: SessionLimits) -> (SessionManager, Arc<FakeState>, tempfile::TempDir) {
    let (executor, state) = FakeExecutor::new();
    let directory = tempfile::tempdir().unwrap();
    let manager = SessionManager::new(
        SessionData::default(),
        Arc::new(executor),
        directory.path().to_path_buf(),
        limits,
    )
    .unwrap();
    (manager, state, directory)
}

#[tokio::test]
async fn rounds_reuse_one_acp_session() {
    let (manager, fake, _directory) = setup(limits());
    let conversation = Uuid::new_v4();
    let started = manager
        .start(conversation, "call-1", "first".into())
        .unwrap();
    let session_id = started.acp_session_id;
    let first_run = started.id;
    assert_eq!(
        wait_run(&manager, first_run).await.state,
        RunState::Completed
    );

    let second = manager
        .continue_task(conversation, "call-2", session_id, "second".into())
        .unwrap();
    assert_eq!(
        wait_run(&manager, second.id).await.state,
        RunState::Completed
    );

    let status = manager.status(conversation, session_id).unwrap();
    assert_eq!(status.runs.len(), 2);
    let prompts = fake.prompts.lock().unwrap();
    assert_eq!(prompts.len(), 2);
    assert!(prompts.iter().all(|(seen, _, _)| *seen == session_id));
}

#[tokio::test]
async fn agent_question_is_answered_through_its_original_request() {
    let (manager, fake, _directory) = setup(limits());
    *fake.ask_on_prompt.lock().unwrap() = true;
    let conversation = Uuid::new_v4();
    let mut events = manager.subscribe();
    let started = manager
        .start(conversation, "question-1", "ask".into())
        .unwrap();
    let event = next_matching(&mut events, |event| {
        matches!(event, SessionEvent::QuestionAsked { .. })
    })
    .await;
    let question = match event {
        SessionEvent::QuestionAsked { question, .. } => question,
        _ => unreachable!(),
    };
    assert_eq!(question.state, QuestionState::Pending);
    assert!(
        manager
            .answer(
                Uuid::new_v4(),
                question.id,
                Answer::Submit {
                    content: json!({"option_id": "allow"})
                }
            )
            .is_err()
    );

    let answered = manager
        .answer(
            conversation,
            question.id,
            Answer::Submit {
                content: json!({"option_id": "allow"}),
            },
        )
        .unwrap();
    assert_eq!(answered.state, QuestionState::Answered);
    let run = wait_run(&manager, started.id).await;
    assert_eq!(run.state, RunState::Completed);
    assert_eq!(fake.answers.lock().unwrap().len(), 1);
    assert_eq!(fake.answers.lock().unwrap()[0].0, question.id);
    assert!(
        manager
            .answer(conversation, question.id, Answer::Cancel)
            .is_err()
    );
}

#[tokio::test]
async fn questions_expire_independently_of_the_run_timeout() {
    let (manager, fake, _directory) = setup(SessionLimits {
        question_timeout: Duration::from_millis(50),
        ..limits()
    });
    *fake.ask_on_prompt.lock().unwrap() = true;
    let conversation = Uuid::new_v4();
    let mut events = manager.subscribe();
    let started = manager
        .start(conversation, "question-2", "ask".into())
        .unwrap();
    let event = next_matching(&mut events, |event| {
        matches!(event, SessionEvent::QuestionAsked { .. })
    })
    .await;
    let question_id = match event {
        SessionEvent::QuestionAsked { question, .. } => question.id,
        _ => unreachable!(),
    };
    next_matching(&mut events, |event| {
        matches!(
            event,
            SessionEvent::QuestionResolved {
                state: QuestionState::Expired,
                ..
            }
        )
    })
    .await;
    assert_eq!(
        manager.question(question_id).unwrap().state,
        QuestionState::Expired
    );
    wait_run(&manager, started.id).await;
}

#[tokio::test]
async fn cancelling_a_round_keeps_the_acp_session_usable() {
    let (manager, fake, _directory) = setup(limits());
    *fake.hold_runs.lock().unwrap() = true;
    let conversation = Uuid::new_v4();
    let started = manager
        .start(conversation, "cancel-1", "hold".into())
        .unwrap();
    let session_id = started.acp_session_id;
    let run_id = started.id;
    wait_until(|| fake.prompts.lock().unwrap().len() == 1).await;

    let requested = manager.cancel_run(conversation, session_id).unwrap();
    assert_eq!(requested.state, RunState::Running);
    assert_eq!(wait_run(&manager, run_id).await.state, RunState::Cancelled);
    assert_eq!(
        manager.acp_session(session_id).unwrap().state,
        AcpSessionState::Ready
    );

    *fake.hold_runs.lock().unwrap() = false;
    let next = manager
        .continue_task(conversation, "cancel-2", session_id, "next".into())
        .unwrap();
    assert_eq!(wait_run(&manager, next.id).await.state, RunState::Completed);
    assert_eq!(
        manager.status(conversation, session_id).unwrap().runs.len(),
        2
    );
}

#[tokio::test]
async fn detaching_cancels_questions_and_releases_the_session() {
    let (manager, fake, _directory) = setup(limits());
    *fake.ask_on_prompt.lock().unwrap() = true;
    let conversation = Uuid::new_v4();
    let mut events = manager.subscribe();
    let started = manager
        .start(conversation, "detach-1", "ask".into())
        .unwrap();
    let event = next_matching(&mut events, |event| {
        matches!(event, SessionEvent::QuestionAsked { .. })
    })
    .await;
    let question_id = match event {
        SessionEvent::QuestionAsked { question, .. } => question.id,
        _ => unreachable!(),
    };

    manager.archive_session(conversation).unwrap();
    assert!(
        manager
            .start(conversation, "detach-2", "again".into())
            .is_err()
    );
    assert_eq!(
        manager.question(question_id).unwrap().state,
        QuestionState::Cancelled
    );
    wait_session(&manager, started.acp_session_id, AcpSessionState::Closed).await;
    assert_eq!(*fake.closes.lock().unwrap(), 1);
}

#[tokio::test]
async fn detaching_allows_already_accepted_rounds_to_finish() {
    let (manager, fake, _directory) = setup(limits());
    *fake.ask_on_prompt.lock().unwrap() = true;
    let conversation = Uuid::new_v4();
    let mut events = manager.subscribe();
    let started = manager
        .start(conversation, "detach-queue-1", "first".into())
        .unwrap();
    next_matching(&mut events, |event| {
        matches!(event, SessionEvent::QuestionAsked { .. })
    })
    .await;
    let second = manager
        .continue_task(
            conversation,
            "detach-queue-2",
            started.acp_session_id,
            "second".into(),
        )
        .unwrap();
    *fake.ask_on_prompt.lock().unwrap() = false;

    manager.archive_session(conversation).unwrap();
    assert_eq!(
        wait_run(&manager, started.id).await.state,
        RunState::Completed
    );
    assert_eq!(
        wait_run(&manager, second.id).await.state,
        RunState::Completed
    );
    wait_session(&manager, started.acp_session_id, AcpSessionState::Closed).await;
    assert!(
        manager
            .continue_task(
                conversation,
                "detach-queue-3",
                started.acp_session_id,
                "third".into()
            )
            .is_err()
    );
}

#[tokio::test]
async fn tool_identity_and_conversation_ownership_are_enforced() {
    let (manager, fake, _directory) = setup(limits());
    let first_conversation = Uuid::new_v4();
    let other_conversation = Uuid::new_v4();
    let first = manager
        .start(first_conversation, "same", "one".into())
        .unwrap();
    let again = manager
        .start(first_conversation, "same", "one".into())
        .unwrap();
    assert_eq!(first.acp_session_id, again.acp_session_id);
    assert_eq!(first.id, again.id);
    wait_run(&manager, first.id).await;
    assert_eq!(fake.prompts.lock().unwrap().len(), 1);

    assert!(
        manager
            .continue_task(
                other_conversation,
                "other",
                first.acp_session_id,
                "two".into()
            )
            .is_err()
    );
    assert!(
        manager
            .status(other_conversation, first.acp_session_id)
            .is_err()
    );
    assert!(
        manager
            .start(first_conversation, "same", "different".into())
            .is_err()
    );
    assert!(manager.start(Uuid::nil(), "nil", "one".into()).is_err());
}

mod session_data;
