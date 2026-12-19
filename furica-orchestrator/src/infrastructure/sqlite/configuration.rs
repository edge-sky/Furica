//! Typed configuration persistence; JSON is used only by the version 4 migration.
mod acp;
mod legacy;
mod models;
mod schema;
mod speech;

use crate::{
    Error, Result,
    configuration::application::{OrchestratorConfig, RuntimeLimits},
};
use rusqlite::{Connection, Row, params, types::FromSql};
use std::path::{Path, PathBuf};

#[derive(Clone)]
pub struct ConfigStore {
    path: PathBuf,
}

impl ConfigStore {
    /// Bind an already initialized database; Orchestrator owns the matching runtime resources.
    pub(crate) fn at(path: PathBuf) -> Self {
        Self { path }
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    pub(crate) fn directory(&self) -> &Path {
        self.path.parent().unwrap_or_else(|| Path::new("."))
    }

    pub fn open(
        path: impl AsRef<Path>,
        initial: Option<&OrchestratorConfig>,
    ) -> Result<(Self, OrchestratorConfig)> {
        let store = Self {
            path: path.as_ref().into(),
        };
        let mut db = store.connection()?;
        let tx = db.transaction().map_err(|_| Error::storage())?;
        let version: u32 = tx
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .map_err(|_| Error::storage())?;
        if !matches!(version, 0 | 4 | 5 | 6 | 7 | 8 | schema::VERSION) {
            return Err(Error::retryable(
                "unsupported_database",
                "database schema is incompatible with this orchestrator",
            ));
        }
        if version == 0 {
            // Never reinterpret an unversioned pre-existing database as an empty one.
            let tables: u64 = tx.query_row("SELECT count(*) FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%'", [], |r| r.get(0)).map_err(|_| Error::storage())?;
            if tables != 0 {
                return Err(Error::storage());
            }
            schema::create_tables(&tx)?;
            super::journal::create_tables(&tx)?;
        } else if version == 4 {
            // Validate before changing the schema. DDL, data and version commit together.
            let config = if initialized(&tx)? {
                if initial.is_some() {
                    return Err(already_initialized());
                }
                Some(legacy::read_config(&tx)?)
            } else {
                None
            };
            tx.execute_batch("DROP TABLE host_configuration;")
                .map_err(|_| Error::storage())?;
            schema::create_tables(&tx)?;
            if let Some(config) = config {
                write_config(&tx, &config)?;
            }
        } else if version == 5 {
            schema::migrate_v5(&tx)?;
        }
        if matches!(version, 5 | 6) {
            schema::migrate_v6(&tx)?;
        }
        if matches!(version, 5..=7) {
            let old_limit: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM pragma_table_info('host_configuration') WHERE name='max_acp_sessions')",
                [], |row| row.get(0),
            ).map_err(|_| Error::storage())?;
            if old_limit {
                tx.execute_batch("ALTER TABLE host_configuration RENAME COLUMN max_acp_sessions TO max_agent_connections")
                    .map_err(|_| Error::storage())?;
            }
        }
        if (4..=7).contains(&version) {
            super::migrate_journal::migrate(&tx)?;
        }
        if (4..=8).contains(&version) {
            super::migrate_journal::clear_agent_history(&tx)?;
        }
        super::journal::ensure_completion_index(&tx)?;
        let config = match (initialized(&tx)?, initial) {
            (true, Some(_)) => {
                return Err(already_initialized());
            }
            (true, None) => read_config(&tx)?,
            (false, Some(config)) => {
                config.validate()?;
                write_config(&tx, config)?;
                config.clone()
            }
            (false, None) => {
                return Err(Error::new(
                    "initialization_required",
                    "first startup requires an initialization configuration",
                ));
            }
        };
        config.validate()?;
        if version != schema::VERSION {
            tx.pragma_update(None, "user_version", schema::VERSION)
                .map_err(|_| Error::storage())?;
        }
        tx.commit().map_err(|_| Error::storage())?;
        Ok((store, config))
    }
    fn connection(&self) -> Result<Connection> {
        let db = super::connection(&self.path, true)?;
        db.execute_batch("PRAGMA foreign_keys=ON;")
            .map_err(|_| Error::storage())?;
        Ok(db)
    }
    pub fn read(&self) -> Result<OrchestratorConfig> {
        // All tables must come from one snapshot while another connection saves.
        let mut db = self.connection()?;
        let tx = db.transaction().map_err(|_| Error::storage())?;
        let config = read_config(&tx)?;
        tx.commit().map_err(|_| Error::storage())?;
        Ok(config)
    }
    pub fn save(&self, config: &OrchestratorConfig) -> Result<()> {
        config.validate()?;
        let mut db = self.connection()?;
        let tx = db.transaction().map_err(|_| Error::storage())?;
        schema::clear(&tx)?;
        write_config(&tx, config)?;
        tx.commit().map_err(|_| Error::storage())
    }
}

fn already_initialized() -> Error {
    Error::new(
        "already_initialized",
        "initialization cannot overwrite existing configuration",
    )
}

fn initialized(db: &Connection) -> Result<bool> {
    db.query_row("SELECT EXISTS(SELECT 1 FROM host_configuration)", [], |r| {
        r.get(0)
    })
    .map_err(|_| Error::storage())
}

fn write_config(db: &Connection, config: &OrchestratorConfig) -> Result<()> {
    let l = &config.limits;
    db.execute(
        "INSERT INTO host_configuration(
            id,workspace,channel_capacity,inference_timeout_ms,
            max_history_messages,max_context_bytes,max_output_tokens,max_utterance_ms,
            max_generated_audio_ms,max_agent_connections,max_runs,question_timeout_ms,
            heartbeat_timeout_ms,upload_retry_limit,upload_retry_window_ms,context_max_bytes
        ) VALUES(1,?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15)",
        params![
            path_text(&config.workspace)?,
            l.channel_capacity,
            l.inference_timeout_ms,
            l.max_history_messages,
            l.max_context_bytes,
            l.max_output_tokens,
            l.max_utterance_ms,
            l.max_generated_audio_ms,
            l.max_agent_connections,
            l.max_runs,
            l.question_timeout_ms,
            l.heartbeat_timeout_ms,
            l.upload_retry_limit,
            l.upload_retry_window_ms,
            l.context_max_bytes,
        ],
    )
    .map_err(|_| Error::storage())?;
    models::write(db, &config.models)?;
    speech::write(db, config.speech.as_ref())?;
    for (index, agent) in config.acp.iter().chain(&config.acp_fallbacks).enumerate() {
        acp::write(db, index + 1, agent)?;
    }
    Ok(())
}

fn read_config(db: &Connection) -> Result<OrchestratorConfig> {
    let mut statement = db
        .prepare("SELECT * FROM host_configuration WHERE id=1")
        .map_err(|_| Error::storage())?;
    let mut rows = statement.query([]).map_err(|_| Error::storage())?;
    let row = rows
        .next()
        .map_err(|_| Error::storage())?
        .ok_or_else(Error::config)?;
    let mut agents = acp::read(db)?.into_iter();
    let config = OrchestratorConfig {
        workspace: column::<String>(row, "workspace")?.into(),
        models: models::read(db)?,
        speech: speech::read(db)?,
        acp: agents.next(),
        acp_fallbacks: agents.collect(),
        limits: RuntimeLimits {
            channel_capacity: column(row, "channel_capacity")?,
            inference_timeout_ms: column(row, "inference_timeout_ms")?,
            max_history_messages: column(row, "max_history_messages")?,
            max_context_bytes: column(row, "max_context_bytes")?,
            max_output_tokens: column(row, "max_output_tokens")?,
            max_utterance_ms: column(row, "max_utterance_ms")?,
            max_generated_audio_ms: column(row, "max_generated_audio_ms")?,
            max_agent_connections: column(row, "max_agent_connections")?,
            max_runs: column(row, "max_runs")?,
            question_timeout_ms: column(row, "question_timeout_ms")?,
            heartbeat_timeout_ms: column(row, "heartbeat_timeout_ms")?,
            upload_retry_limit: column(row, "upload_retry_limit")?,
            upload_retry_window_ms: column(row, "upload_retry_window_ms")?,
            context_max_bytes: column(row, "context_max_bytes")?,
        },
    };
    config.validate()?;
    Ok(config)
}

fn column<T: FromSql>(row: &Row<'_>, name: &str) -> Result<T> {
    row.get(name).map_err(|_| Error::config())
}

fn path_text(path: &Path) -> Result<&str> {
    path.to_str().ok_or_else(Error::config)
}
