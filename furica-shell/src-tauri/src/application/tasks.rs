use super::{id, orchestrator_error, pagination, text};
use furica_orchestrator::{Orchestrator, facade::application::projection::task_view};
use serde_json::Value;

pub(super) async fn call(
    orchestrator: &std::sync::Arc<Orchestrator>,
    operation: &str,
    args: &Value,
) -> Result<Value, String> {
    if operation == "tasks" {
        let (offset, limit) = pagination(args)?;
        return orchestrator
            .task_page(offset, limit)
            .await
            .map_err(orchestrator_error);
    }
    let id = id(args, "task_id")?;
    match operation {
        "task" => {
            return Ok(task_view(
                id,
                &orchestrator.task(id).map_err(orchestrator_error)?,
            ));
        }
        "task_cancel" => orchestrator.cancel_task(id),
        "task_steering" => orchestrator.steer_task(id, text(args, "text")?).await,
        "task_forget" => orchestrator.forget_task(id),
        _ => return Err("未知任务操作".into()),
    }
    .map_err(orchestrator_error)?;
    Ok(Value::Null)
}
