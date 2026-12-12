//! Read-only history replay on a short-lived connection to the original agent.
use super::*;
use agent_client_protocol::schema::v1::LoadSessionRequest;
use std::path::Path;

pub(super) async fn load(config: &AcpConfig, workspace: &Path, id: &str) -> Result<Vec<Value>> {
    let transport = connection::transport(config, Some(workspace));
    let config = config.clone();
    let timeout = config.run_timeout;
    let workspace = workspace.to_owned();
    let session_id = SessionId::new(id.to_owned());
    let expected = session_id.clone();
    let history = Arc::new(Mutex::new((0usize, Vec::new())));
    let received = history.clone();
    let client = agent_client_protocol::Client
        .builder()
        .name("furica-executor")
        .on_receive_notification(
            async move |notification: SessionNotification, _cx| {
                if notification.session_id != expected {
                    return Ok(());
                }
                let update = serde_json::to_value(notification.update)
                    .map_err(|e| protocol_error(e.to_string()))?;
                let mut history = received
                    .lock()
                    .map_err(|_| protocol_error("history lock poisoned"))?;
                history.0 += serde_json::to_vec(&update)
                    .map_err(|e| protocol_error(e.to_string()))?
                    .len();
                if history.0 > furica_executor::conversation::MAX_MESSAGE_BYTES {
                    return Err(protocol_error("ACP history exceeds size limit"));
                }
                history.1.push(update);
                Ok(())
            },
            agent_client_protocol::on_receive_notification!(),
        )
        .connect_with(transport, async move |connection: ConnectionTo<Agent>| {
            let capabilities = connection::initialize(&connection, &config)
                .await
                .map_err(|e| protocol_error(e.to_string()))?;
            if !capabilities.load_session {
                return Err(protocol_error("agent does not support session/load"));
            }
            connection
                .send_request(LoadSessionRequest::new(session_id.clone(), workspace))
                .block_task()
                .await?;
            close_remote_session(
                &connection,
                &session_id,
                capabilities.session_capabilities.close.is_some(),
                config.cancel_timeout,
            )
            .await
            .map_err(|e| protocol_error(e.to_string()))?;
            Ok(())
        });
    tokio::time::timeout(timeout, client)
        .await
        .map_err(|_| Error::Timeout("ACP history replay"))?
        .map_err(|e| Error::Protocol(e.to_string()))?;
    let mut history = history.lock().map_err(|_| Error::Closed)?;
    Ok(std::mem::take(&mut history.1))
}
