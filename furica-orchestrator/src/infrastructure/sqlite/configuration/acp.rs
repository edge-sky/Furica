use super::{column, path_text};
use crate::{Error, Result, configuration::application::AcpConfig};
use rusqlite::{Connection, params};

pub(super) fn write(db: &Connection, id: usize, config: &AcpConfig) -> Result<()> {
    db.execute(
        "INSERT INTO configuration_acp(id,command,agent_id,auth_method,handshake_timeout_ms,
        run_timeout_ms,cancel_timeout_ms,idle_timeout_ms) VALUES(?1,?2,?3,?4,?5,?6,?7,?8)",
        params![
            id,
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
        .prepare("INSERT INTO configuration_acp_args(position,argument,acp_id) VALUES(?1,?2,?3)")
        .map_err(|_| Error::storage())?;
    for (position, argument) in config.args.iter().enumerate() {
        statement
            .execute(params![position, argument, id])
            .map_err(|_| Error::storage())?;
    }
    Ok(())
}

pub(super) fn read(db: &Connection) -> Result<Vec<AcpConfig>> {
    let mut statement = db
        .prepare("SELECT * FROM configuration_acp ORDER BY id")
        .map_err(|_| Error::storage())?;
    let mut arguments = db
        .prepare("SELECT argument FROM configuration_acp_args WHERE acp_id=?1 ORDER BY position")
        .map_err(|_| Error::storage())?;
    let mut rows = statement.query([]).map_err(|_| Error::storage())?;
    let mut agents = Vec::new();
    while let Some(row) = rows.next().map_err(|_| Error::storage())? {
        let id: usize = column(row, "id")?;
        if id != agents.len() + 1 {
            return Err(Error::config());
        }
        let args = arguments
            .query_map([id], |r| r.get(0))
            .map_err(|_| Error::storage())?
            .collect::<rusqlite::Result<_>>()
            .map_err(|_| Error::config())?;
        agents.push(AcpConfig {
            command: column::<String>(row, "command")?.into(),
            agent_id: column(row, "agent_id")?,
            auth_method: column(row, "auth_method")?,
            args,
            handshake_timeout_ms: column(row, "handshake_timeout_ms")?,
            run_timeout_ms: column(row, "run_timeout_ms")?,
            cancel_timeout_ms: column(row, "cancel_timeout_ms")?,
            idle_timeout_ms: column(row, "idle_timeout_ms")?,
        });
    }
    let orphan: bool = db.query_row("SELECT EXISTS(SELECT 1 FROM configuration_acp_args a LEFT JOIN configuration_acp c ON c.id=a.acp_id WHERE c.id IS NULL)", [], |r| r.get(0)).map_err(|_| Error::storage())?;
    if orphan {
        return Err(Error::config());
    }
    Ok(agents)
}
