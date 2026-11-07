use crate::{Error, Orchestrator, Result, facade::http::projection::message_view};
use serde_json::Value;
use uuid::Uuid;

pub async fn list(orchestrator: &Orchestrator, offset: usize, limit: usize) -> Result<Value> {
    orchestrator
        .page(None, "sessions".into(), offset, limit)
        .await
}
pub async fn query(
    orchestrator: &Orchestrator,
    id: Uuid,
    resource: Option<&str>,
    offset: usize,
    limit: usize,
) -> Result<Value> {
    let Some(resource) = resource else {
        return orchestrator.session_status(id).await;
    };
    let mut page = orchestrator
        .page(Some(id), resource.into(), offset, limit)
        .await?;
    if resource == "messages" {
        for value in page["items"].as_array_mut().ok_or_else(Error::storage)? {
            let message = serde_json::from_value(value.clone()).map_err(|_| Error::storage())?;
            *value = message_view(&message);
        }
    }
    Ok(page)
}
