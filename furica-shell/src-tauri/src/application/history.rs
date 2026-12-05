use super::{id, orchestrator_error, pagination};
use furica_orchestrator::{Orchestrator, facade::application::projection::message_view};
use serde_json::Value;

pub(super) async fn page(
    orchestrator: &Orchestrator,
    resource: &str,
    args: &Value,
) -> Result<Value, String> {
    let owner = args
        .get("session_id")
        .filter(|v| !v.is_null())
        .map(|_| id(args, "session_id"))
        .transpose()?;
    let (offset, limit) = pagination(args)?;
    let mut page = orchestrator
        .page(owner, resource.into(), offset, limit)
        .await
        .map_err(orchestrator_error)?;
    if resource == "messages" {
        for value in page["items"].as_array_mut().ok_or("无效的消息列表")? {
            let message = serde_json::from_value(value.clone()).map_err(|_| "无效的消息记录")?;
            *value = message_view(&message);
        }
    }
    Ok(page)
}
