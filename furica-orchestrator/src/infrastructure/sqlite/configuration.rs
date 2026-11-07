//! Typed configuration persistence; JSON is used only by the version 4 migration.
mod acp;
mod legacy;
mod models;
mod schema;
mod speech;

use crate::{
    Error, Result,
    configuration::application::{HttpConfig, OrchestratorConfig, RuntimeLimits},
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
        if !matches!(version, 0 | 4 | schema::VERSION) {
            return Err(Error::new(
                503,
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
            super::sessions::create_tables(&tx)?;
            tx.pragma_update(None, "user_version", schema::VERSION)
                .map_err(|_| Error::storage())?;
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
            tx.pragma_update(None, "user_version", schema::VERSION)
                .map_err(|_| Error::storage())?;
        }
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
                    400,
                    "initialization_required",
                    "first startup requires an initialization configuration",
                ));
            }
        };
        config.validate()?;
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
        409,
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
            id,http_listen,http_token,workspace,channel_capacity,inference_timeout_ms,
            max_history_messages,max_context_bytes,max_output_tokens,max_utterance_ms,
            max_generated_audio_ms,max_acp_sessions,max_runs,question_timeout_ms,
            heartbeat_timeout_ms,upload_retry_limit,upload_retry_window_ms,context_max_bytes
        ) VALUES(1,?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17)",
        params![
            config.http.listen.to_string(),
            config.http.token,
            path_text(&config.workspace)?,
            l.channel_capacity,
            l.inference_timeout_ms,
            l.max_history_messages,
            l.max_context_bytes,
            l.max_output_tokens,
            l.max_utterance_ms,
            l.max_generated_audio_ms,
            l.max_acp_sessions,
            l.max_runs,
            l.question_timeout_ms,
            l.heartbeat_timeout_ms,
            l.upload_retry_limit,
            l.upload_retry_window_ms,
            l.context_max_bytes,
        ],
    )
    .map_err(|_| Error::storage())?;
    for (position, origin) in config.http.allowed_origins.iter().enumerate() {
        db.execute(
            "INSERT INTO configuration_origins(position,origin) VALUES(?1,?2)",
            params![position, origin],
        )
        .map_err(|_| Error::storage())?;
    }
    models::write(db, &config.models)?;
    speech::write(db, config.speech.as_ref())?;
    acp::write(db, config.acp.as_ref())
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
    let config = OrchestratorConfig {
        http: HttpConfig {
            listen: column::<String>(row, "http_listen")?
                .parse()
                .map_err(|_| Error::config())?,
            token: column(row, "http_token")?,
            allowed_origins: read_strings(
                db,
                "SELECT origin FROM configuration_origins ORDER BY position",
            )?,
        },
        workspace: column::<String>(row, "workspace")?.into(),
        models: models::read(db)?,
        speech: speech::read(db)?,
        acp: acp::read(db)?,
        limits: RuntimeLimits {
            channel_capacity: column(row, "channel_capacity")?,
            inference_timeout_ms: column(row, "inference_timeout_ms")?,
            max_history_messages: column(row, "max_history_messages")?,
            max_context_bytes: column(row, "max_context_bytes")?,
            max_output_tokens: column(row, "max_output_tokens")?,
            max_utterance_ms: column(row, "max_utterance_ms")?,
            max_generated_audio_ms: column(row, "max_generated_audio_ms")?,
            max_acp_sessions: column(row, "max_acp_sessions")?,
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

fn read_strings(db: &Connection, sql: &str) -> Result<Vec<String>> {
    let mut statement = db.prepare(sql).map_err(|_| Error::storage())?;
    statement
        .query_map([], |row| row.get(0))
        .map_err(|_| Error::storage())?
        .collect::<rusqlite::Result<_>>()
        .map_err(|_| Error::config())
}
