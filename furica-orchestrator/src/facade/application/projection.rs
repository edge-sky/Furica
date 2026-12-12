use furica_executor::conversation::{Message, MessageContent};
use furica_executor::tasks::TaskSnapshot;
use serde_json::{Value, json};
use uuid::Uuid;

/// Project the public task result for the embedded client, omitting model
/// continuation and provider metadata.
pub fn task_view(id: Uuid, snapshot: &TaskSnapshot) -> Value {
    let result = crate::router::public_result(snapshot);
    json!({"task_id":id,"state":snapshot.state,"result":result,"error":snapshot.error})
}

pub fn message_view(message: &Message) -> Value {
    use furica_executor::text_model::ModelMessage;
    let direct = message.route == Some(furica_executor::conversation::MessageRoute::Output);
    let role = if direct {
        furica_executor::conversation::MessageRole::System
    } else {
        message.role
    };
    let content = match &message.content {
        MessageContent::Model(ModelMessage::ExecutionContext(data)) if direct => {
            json!({"kind":"system","text":crate::router::public_text(data)})
        }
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
        MessageContent::ToolResult(id) => json!({"kind":"tool_result","tool_call_id":id}),
    };
    json!({"id":message.id,
        "sequence":message.sequence,"source_message_id":message.source_message_id,"role":role,"route":message.route,"source":message.source,
        "category":message.category,"tags":message.tags,"state":message.state,"created_at_ms":message.created_at_ms,"updated_at_ms":message.updated_at_ms,"content":content})
}
