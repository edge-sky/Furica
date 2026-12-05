use furica_executor::sessions::{Message, MessageContent};
use furica_executor::tasks::{TaskResult, TaskSnapshot};
use serde_json::{Value, json};
use uuid::Uuid;

/// Project the public task result for the embedded client, omitting model
/// continuation and provider metadata.
pub fn task_view(id: Uuid, snapshot: &TaskSnapshot) -> Value {
    let result = match &snapshot.result {
        Some(TaskResult::Model(response)) => json!({"text": response.message.text()}),
        Some(TaskResult::Transcript(text)) => json!({"transcript": text}),
        Some(TaskResult::SpeechInterrupted { played_ms }) => {
            json!({"speech_interrupted":true,"played_ms":played_ms})
        }
        _ => Value::Null,
    };
    json!({"task_id":id,"state":snapshot.state,"result":result,"error":snapshot.error})
}

pub fn message_view(message: &Message) -> Value {
    use furica_executor::text_model::ModelMessage;
    let content = match &message.content {
        MessageContent::Model(ModelMessage::User(text)) => json!({"kind":"user","text":text}),
        MessageContent::Model(ModelMessage::Assistant(assistant)) => {
            json!({"kind":"assistant","parts":assistant.content})
        }
        MessageContent::Model(ModelMessage::ToolResult { call_id, result }) => {
            json!({"kind":"model_tool_result","call_id":call_id,"result":result})
        }
        MessageContent::Model(ModelMessage::ExecutionContext(data)) => {
            json!({"kind":"execution_context","blocks":data})
        }
        MessageContent::Model(ModelMessage::ExecutionUpdate(data)) => {
            json!({"kind":"execution_update","blocks":data})
        }
        MessageContent::System(text) => json!({"kind":"system","text":text}),
        MessageContent::Blocks(blocks) => json!({"kind":"blocks","blocks":blocks}),
        MessageContent::ToolCall(id) => json!({"kind":"tool_call","tool_call_id":id}),
        MessageContent::ToolResult(id) => json!({"kind":"tool_result","tool_call_id":id}),
    };
    json!({"id":message.id,"session_id":message.session_id,"acp_session_id":message.acp_session_id,
        "run_id":message.run_id,"sequence":message.sequence,"role":message.role,"source":message.source,
        "category":message.category,"tags":message.tags,"state":message.state,"created_at_ms":message.created_at_ms,"updated_at_ms":message.updated_at_ms,"content":content})
}
