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
    MemoryReview,
    AttentionMaintenance,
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
            Self::MemoryReview => "memory_review",
            Self::AttentionMaintenance => "attention_maintenance",
            Self::Subtask { .. } => "subtask",
            Self::Recognition => "recognition",
            Self::Speech => "speech",
            Self::Acp { .. } => "acp",
            Self::Query { .. } => "acp_query",
            Self::History => "agent_history",
        }
    }

    pub fn is_coprocessing(self) -> bool {
        matches!(self, Self::MemoryReview | Self::AttentionMaintenance)
    }

    pub fn is_background(self) -> bool {
        matches!(
            self,
            Self::Subtask { .. }
                | Self::Acp { .. }
                | Self::Query { .. }
                | Self::MemoryReview
                | Self::AttentionMaintenance
        )
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct BackgroundTask {
    pub title: String,
}

const MAX_BACKGROUND_TITLE_CHARS: usize = 80;

pub(super) fn background_task_title(
    raw: Option<&str>,
    secrets: &[String],
    fallback: &str,
) -> String {
    let Some(raw) = raw else {
        return fallback.to_owned();
    };
    let redacted = crate::configuration::application::items::redact_text(raw, secrets);
    let collapsed: String = redacted.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.is_empty() || collapsed == "[redacted]" {
        return fallback.to_owned();
    }
    if collapsed.chars().count() > MAX_BACKGROUND_TITLE_CHARS {
        let mut truncated: String = collapsed
            .chars()
            .take(MAX_BACKGROUND_TITLE_CHARS - 1)
            .collect();
        truncated.push('…');
        return truncated;
    }
    collapsed
}

#[derive(Debug)]
pub(super) struct Decision {
    pub tags: TopicTags,
    pub action: MessageRoute,
}

impl Decision {
    pub fn parse(text: &str, category: MessageCategory, recent: &TopicTags) -> Result<Self> {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Response {
            tags: Vec<String>,
            retain: Option<bool>,
            // Older tag templates may return an action. It never controls routing.
            action: Option<Value>,
        }
        let invalid = || Error::new("invalid_tags", "expected nonempty topic tags");
        let invalid_route = || Error::new("invalid_route", "expected tags and a boolean retain");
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
            MessageCategory::UserInput => MessageRoute::Direct,
            MessageCategory::Event => {
                if response.action.is_some() {
                    return Err(invalid_route());
                }
                let retain = response.retain.ok_or_else(invalid_route)?;
                if !tags.is_disjoint(recent) {
                    MessageRoute::Direct
                } else if retain {
                    MessageRoute::Wait
                } else {
                    MessageRoute::Ignore
                }
            }
            // The answer has already been delivered. Only its additional tags are used.
            MessageCategory::ExecutionResult => MessageRoute::Ignore,
            MessageCategory::Record => return Err(Error::conflict()),
        };
        Ok(Self { tags, action })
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn background_purpose_excludes_foreground_and_control_tasks() {
        let parent = Uuid::new_v4();
        let run_id = Uuid::new_v4();
        for excluded in [
            Purpose::Route,
            Purpose::Main,
            Purpose::Recognition,
            Purpose::Speech,
            Purpose::History,
        ] {
            assert!(!excluded.is_background(), "{excluded:?}");
        }
        for included in [
            Purpose::Subtask { parent },
            Purpose::Acp { parent },
            Purpose::Query { parent, run_id },
            Purpose::MemoryReview,
            Purpose::AttentionMaintenance,
        ] {
            assert!(included.is_background(), "{included:?}");
        }
    }

    #[test]
    fn background_task_title_sanitizes_redacts_truncates_and_falls_back() {
        let secrets = vec!["secret-api-token-12345".to_owned()];
        assert_eq!(
            background_task_title(Some("  整理\n今天的\t会议纪要  "), &secrets, "后台子任务"),
            "整理 今天的 会议纪要"
        );
        assert_eq!(
            background_task_title(None, &secrets, "后台子任务"),
            "后台子任务"
        );
        assert_eq!(
            background_task_title(Some("   \n\t "), &secrets, "Agent 执行任务"),
            "Agent 执行任务"
        );
        assert_eq!(
            background_task_title(Some("secret-api-token-12345"), &secrets, "后台子任务"),
            "后台子任务"
        );
        let redacted = background_task_title(
            Some("核对 secret-api-token-12345 日志"),
            &secrets,
            "后台子任务",
        );
        assert!(!redacted.contains("secret-api-token-12345"));
        assert!(redacted.contains("核对"));
        let long = "长".repeat(120);
        let truncated = background_task_title(Some(&long), &secrets, "后台子任务");
        assert_eq!(truncated.chars().count(), MAX_BACKGROUND_TITLE_CHARS);
        assert!(truncated.ends_with('…'));
    }
}
