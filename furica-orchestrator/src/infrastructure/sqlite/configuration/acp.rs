use super::{column, path_text, read_strings};
use crate::{Error, Result, configuration::application::AcpConfig};
use rusqlite::{Connection, params};

pub(super) fn write(db: &Connection, config: Option<&AcpConfig>) -> Result<()> {
    let Some(config) = config else {
        return Ok(());
    };
    db.execute(
        "INSERT INTO configuration_acp(id,command,agent_id,auth_method,handshake_timeout_ms,
        run_timeout_ms,cancel_timeout_ms,idle_timeout_ms) VALUES(1,?1,?2,?3,?4,?5,?6,?7)",
        params![
            path_text(&config.command)?,
            config.agent_id,
            config.auth_method,
            config.handshake_timeout_ms,
            config.run_timeout_ms,
            config.cancel_timeout_ms,
            config.idle_timeout_ms,
        ],
    )
    .map_err(|_| Error::storage())?;
    let mut statement = db
        .prepare("INSERT INTO configuration_acp_args(position,argument) VALUES(?1,?2)")
        .map_err(|_| Error::storage())?;
    for (position, argument) in config.args.iter().enumerate() {
        statement
            .execute(params![position, argument])
            .map_err(|_| Error::storage())?;
    }
    Ok(())
}

pub(super) fn read(db: &Connection) -> Result<Option<AcpConfig>> {
    let mut statement = db
        .prepare("SELECT * FROM configuration_acp WHERE id=1")
        .map_err(|_| Error::storage())?;
    let mut rows = statement.query([]).map_err(|_| Error::storage())?;
    let Some(row) = rows.next().map_err(|_| Error::storage())? else {
        if !read_strings(
            db,
            "SELECT argument FROM configuration_acp_args ORDER BY position",
        )?
        .is_empty()
        {
            return Err(Error::config());
        }
        return Ok(None);
    };
    Ok(Some(AcpConfig {
        command: column::<String>(row, "command")?.into(),
        agent_id: column(row, "agent_id")?,
        auth_method: column(row, "auth_method")?,
        args: read_strings(
            db,
            "SELECT argument FROM configuration_acp_args ORDER BY position",
        )?,
        handshake_timeout_ms: column(row, "handshake_timeout_ms")?,
        run_timeout_ms: column(row, "run_timeout_ms")?,
        cancel_timeout_ms: column(row, "cancel_timeout_ms")?,
        idle_timeout_ms: column(row, "idle_timeout_ms")?,
    }))
}
