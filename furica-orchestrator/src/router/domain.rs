//! Data at the Router boundary and the rules for interpreting a Route result.
use crate::{Error, Result};
use furica_executor::{
    conversation::{Answer, MessageCategory, MessageRoute, TopicTags},
    playback::PlaybackPosition,
    stt::Utterance,
};
use serde::Deserialize;
use serde_json::Value;
use uuid::Uuid;

pub(crate) enum UserInput<'a> {
    Text(String),
    Steer(Uuid, String),
    Interrupt,
    SpeechStarted(Uuid),
    Utterance(Uuid, Utterance),
    Playback {
        id: Uuid,
        token: &'a str,
        generation: u64,
        position: PlaybackPosition,
    },
    Answer {
        run_id: Uuid,
        question_id: Uuid,
        answer: Answer,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Responder {
    User,
    WaitingForMain,
    Main(Uuid),
}

pub(super) struct PendingQuestion {
    pub question: furica_executor::conversation::Question,
    pub responder: Responder,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Purpose {
    Route,
    Main,
    Subtask { parent: Uuid },
    Recognition,
    Speech,
    Acp { parent: Uuid },
    Query { parent: Uuid, run_id: Uuid },
    History,
}

impl Purpose {
    pub fn name(self) -> &'static str {
        match self {
            Self::Route => "route",
            Self::Main => "reply",
            Self::Subtask { .. } => "subtask",
            Self::Recognition => "recognition",
            Self::Speech => "speech",
            Self::Acp { .. } => "acp",
            Self::Query { .. } => "acp_query",
            Self::History => "agent_history",
        }
    }
}

#[derive(Debug)]
pub(super) struct Decision {
    pub tags: TopicTags,
    pub action: MessageRoute,
}

impl Decision {
    pub fn parse(text: &str, category: MessageCategory) -> Result<Self> {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Response {
            tags: Vec<String>,
            #[serde(default)]
            action: Value,
        }
        let invalid = || Error::new("invalid_tags", "expected nonempty topic tags");
        let invalid_route = || {
            Error::new(
                "invalid_route",
                "expected tags and one action: main, output or ignore",
            )
        };
        let response: Response = serde_json::from_str(text).map_err(|_| {
            if category == MessageCategory::Event {
                invalid_route()
            } else {
                invalid()
            }
        })?;
        let tags: TopicTags = response
            .tags
            .into_iter()
            .map(|s| s.trim().to_owned())
            .collect();
        if tags.is_empty() || tags.iter().any(String::is_empty) {
            return Err(invalid());
        }
        let action = match category {
            MessageCategory::UserInput => MessageRoute::Main,
            MessageCategory::Event => match response.action.as_str() {
                Some("main") => MessageRoute::Main,
                Some("output") => MessageRoute::Output,
                Some("ignore") => MessageRoute::Ignore,
                _ => return Err(invalid_route()),
            },
            // The answer has already been delivered. Only its additional tags are used.
            MessageCategory::ExecutionResult => MessageRoute::Ignore,
            MessageCategory::Record => return Err(Error::conflict()),
        };
        Ok(Self { tags, action })
    }
}

/// Only the public payload of an executor result may be sent directly to the user.
pub(crate) fn public_text(event: &Value) -> Option<&str> {
    let result = ["subtask_completed", "acp_completed", "acp_query_completed"]
        .into_iter()
        .find_map(|key| event.get(key))?;
    match result["state"].as_str()? {
        "Completed" => result["result"]["text"]
            .as_str()
            .filter(|s| !s.trim().is_empty()),
        "Failed" => Some("后台任务执行失败。"),
        "Cancelled" => Some("后台任务已取消。"),
        _ => None,
    }
}

pub(crate) fn public_result(snapshot: &furica_executor::tasks::TaskSnapshot) -> Value {
    use furica_executor::tasks::TaskResult;
    use serde_json::json;
    match &snapshot.result {
        Some(TaskResult::Acp {
            run_id,
            state,
            summary,
            ..
        }) => json!({"run_id":run_id,"state":state,"text":summary}),
        Some(TaskResult::AcpStatus { run_id, state }) => {
            use furica_executor::conversation::RunState;
            let label = match state {
                RunState::Prepared => "已准备",
                RunState::Queued => "排队中",
                RunState::Running => "运行中",
                RunState::Completed => "已完成",
                RunState::Failed => "执行失败",
                RunState::Cancelled => "已取消",
                RunState::Interrupted => "已中断",
            };
            json!({"run_id":run_id,"state":state,"text":format!("Agent 任务状态为{label}。")})
        }
        Some(TaskResult::AgentReply { run_id, text }) => json!({"run_id":run_id,"text":text}),
        Some(TaskResult::Model(response)) => json!({"text": response.message.text()}),
        Some(TaskResult::Transcript(text)) => json!({"transcript": text}),
        Some(TaskResult::SpeechInterrupted { played_ms }) => {
            json!({"speech_interrupted":true,"played_ms":played_ms})
        }
        _ => Value::Null,
    }
}
