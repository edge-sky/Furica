//! Internal behavior tests for session-bound ACP rounds and the question loop.

use std::{sync::Arc, time::Duration};

use furica_executor::conversation::{
    AgentLimits, Answer, Conversation, JournalData, JournalEvent, QuestionState, RunState,
};
use serde_json::json;
use uuid::Uuid;
#[path = "../support/orchestrator.rs"]
mod orchestrator_fixture;
use orchestrator_fixture::*;

#[path = "../support/task.rs"]
pub(crate) mod task_fixture;
use task_fixture::{FakeExecutor, FakeState};

fn setup(limits: AgentLimits) -> (Conversation, Arc<FakeState>, tempfile::TempDir) {
    let (executor, state) = FakeExecutor::new();
    let directory = tempfile::tempdir().unwrap();
    let manager = Conversation::new(
        JournalData::default(),
        Arc::new(executor),
        directory.path().to_path_buf(),
        limits,
    )
    .unwrap();
    (manager, state, directory)
}

#[tokio::test]
async fn each_run_opens_and_closes_its_own_agent_invocation() {
    let (manager, fake, _directory) = setup(limits());
    let first = manager.start("first", "one".into()).unwrap();
    wait_run(&manager, first.id).await;
    let second = manager.start("second", "two".into()).unwrap();
    wait_run(&manager, second.id).await;
    assert_ne!(first.id, second.id);
    wait_until(|| *fake.closes.lock().unwrap() == 2).await;
    let prompts = fake.prompts.lock().unwrap();
    assert_eq!(prompts.len(), 2);
    assert_ne!(prompts[0].0, prompts[1].0);
}

#[tokio::test]
async fn agent_question_is_answered_through_its_original_request() {
    let (manager, fake, _directory) = setup(limits());
    *fake.ask_on_prompt.lock().unwrap() = true;
    let mut events = manager.subscribe();
    let started = manager.start("question-1", "ask".into()).unwrap();
    let event = next_matching(&mut events, |event| {
        matches!(event, JournalEvent::QuestionAsked { .. })
    })
    .await;
    let question = match event {
        JournalEvent::QuestionAsked { question, .. } => question,
        _ => unreachable!(),
    };
    assert_eq!(question.state, QuestionState::Pending);
    assert!(
        manager
            .answer(
                Uuid::new_v4(),
                Answer::Submit {
                    content: json!({"option_id": "allow"})
                }
            )
            .is_err()
    );

    let answered = manager
        .answer(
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
    assert!(manager.answer(question.id, Answer::Cancel).is_err());
}

#[tokio::test]
async fn questions_expire_independently_of_the_run_timeout() {
    let (manager, fake, _directory) = setup(AgentLimits {
        question_timeout: Duration::from_millis(50),
        ..limits()
    });
    *fake.ask_on_prompt.lock().unwrap() = true;
    let mut events = manager.subscribe();
    let started = manager.start("question-2", "ask".into()).unwrap();
    let event = next_matching(&mut events, |event| {
        matches!(event, JournalEvent::QuestionAsked { .. })
    })
    .await;
    let question_id = match event {
        JournalEvent::QuestionAsked { question, .. } => question.id,
        _ => unreachable!(),
    };
    next_matching(&mut events, |event| {
        matches!(
            event,
            JournalEvent::QuestionResolved {
                state: QuestionState::Expired,
                ..
            }
        )
    })
    .await;
    assert!(manager.question(question_id).is_err());
    wait_run(&manager, started.id).await;
}

#[tokio::test]
async fn cancelling_one_run_allows_a_fresh_run() {
    let (manager, fake, _directory) = setup(limits());
    *fake.hold_runs.lock().unwrap() = true;
    let started = manager.start("cancel-1", "hold".into()).unwrap();
    let run_id = started.id;
    wait_until(|| fake.prompts.lock().unwrap().len() == 1).await;

    let requested = manager.cancel_run(run_id).unwrap();
    assert_eq!(requested.state, RunState::Running);
    assert_eq!(wait_run(&manager, run_id).await.state, RunState::Cancelled);
    *fake.hold_runs.lock().unwrap() = false;
    let next = manager.start("cancel-2", "next".into()).unwrap();
    assert_eq!(wait_run(&manager, next.id).await.state, RunState::Completed);
    assert_ne!(started.id, next.id);
}

#[tokio::test]
async fn tool_identity_is_idempotent_across_runs() {
    let (manager, fake, _dir) = setup(limits());
    let first = manager.start("same", "one".into()).unwrap();
    let again = manager.start("same", "one".into()).unwrap();
    assert_eq!(first.id, again.id);
    assert_eq!(first.id, again.id);
    wait_run(&manager, first.id).await;
    assert_eq!(fake.prompts.lock().unwrap().len(), 1);

    assert!(manager.start("same", "different".into()).is_err());
    assert!(manager.start("", "one".into()).is_err());
}

mod session_data;
