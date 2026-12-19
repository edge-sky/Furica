use super::{orchestrator_error, pagination};
use furica_orchestrator::{Orchestrator, facade::application::projection::message_view};
use serde_json::Value;

pub(super) async fn page(
    orchestrator: &Orchestrator,
    resource: &str,
    args: &Value,
) -> Result<Value, String> {
    if args.get("session_id").is_some() {
        return Err("历史记录支持按 tag 查询".into());
    }
    let tag = args
        .get("tag")
        .filter(|v| !v.is_null())
        .map(|v| v.as_str().map(str::to_owned).ok_or("无效的话题标签"))
        .transpose()?;
    let (offset, limit) = pagination(args)?;
    let mut page = orchestrator
        .page(tag, resource.into(), offset, limit)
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
