use crate::{Error, Result};
use rusqlite::Connection;

pub(super) const VERSION: u32 = 9;

pub(super) fn migrate_v5(db: &Connection) -> Result<()> {
    db.execute_batch(
        "ALTER TABLE host_configuration DROP COLUMN http_listen;
        ALTER TABLE host_configuration DROP COLUMN http_token;
        DROP TABLE configuration_origins;",
    )
    .map_err(|_| Error::storage())
}

pub(super) fn create_tables(db: &Connection) -> Result<()> {
    db.execute_batch(
        "CREATE TABLE host_configuration(
            id INTEGER PRIMARY KEY CHECK(id=1),
            workspace TEXT NOT NULL,
            channel_capacity INTEGER NOT NULL DEFAULT 128,
            inference_timeout_ms INTEGER NOT NULL DEFAULT 60000,
            max_history_messages INTEGER NOT NULL DEFAULT 128,
            max_context_bytes INTEGER NOT NULL DEFAULT 262144,
            max_output_tokens INTEGER NOT NULL DEFAULT 4096,
            max_utterance_ms INTEGER NOT NULL DEFAULT 30000,
            max_generated_audio_ms INTEGER NOT NULL DEFAULT 60000,
            max_agent_connections INTEGER NOT NULL DEFAULT 4,
            max_runs INTEGER NOT NULL DEFAULT 32,
            question_timeout_ms INTEGER NOT NULL DEFAULT 300000,
            heartbeat_timeout_ms INTEGER NOT NULL DEFAULT 15000,
            upload_retry_limit INTEGER NOT NULL DEFAULT 3,
            upload_retry_window_ms INTEGER NOT NULL DEFAULT 2000,
            context_max_bytes INTEGER NOT NULL DEFAULT 67108864
        ) STRICT;
        CREATE TABLE configuration_providers(
            id TEXT PRIMARY KEY NOT NULL,
            position INTEGER NOT NULL UNIQUE CHECK(position>=0),
            name TEXT NOT NULL,
            base_url TEXT NOT NULL,
            protocol TEXT NOT NULL CHECK(protocol IN ('openai_compatible','openai_responses','anthropic')),
            api_key TEXT NOT NULL DEFAULT '',
            connect_timeout_ms INTEGER NOT NULL DEFAULT 10000,
            version TEXT NOT NULL DEFAULT '2023-06-01'
        ) STRICT;
        CREATE TABLE configuration_models(
            provider_id TEXT NOT NULL REFERENCES configuration_providers(id),
            id TEXT NOT NULL,
            position INTEGER NOT NULL CHECK(position>=0),
            max_tokens_field TEXT NOT NULL DEFAULT 'max_completion_tokens',
            supports_reasoning_effort INTEGER NOT NULL DEFAULT 0 CHECK(supports_reasoning_effort IN (0,1)),
            supports_reasoning INTEGER NOT NULL DEFAULT 0 CHECK(supports_reasoning IN (0,1)),
            supports_adaptive_thinking INTEGER NOT NULL DEFAULT 0 CHECK(supports_adaptive_thinking IN (0,1)),
            supports_thinking_budget INTEGER NOT NULL DEFAULT 0 CHECK(supports_thinking_budget IN (0,1)),
            PRIMARY KEY(provider_id,id),
            UNIQUE(provider_id,position)
        ) STRICT;
        CREATE TABLE configuration_model_selections(
            purpose TEXT PRIMARY KEY NOT NULL CHECK(purpose IN ('default','reply','route','clarify','summary','description_judgment','description')),
            provider_id TEXT NOT NULL,
            model_id TEXT NOT NULL,
            FOREIGN KEY(provider_id,model_id) REFERENCES configuration_models(provider_id,id)
        ) STRICT;
        CREATE TABLE configuration_speech(
            id INTEGER PRIMARY KEY CHECK(id=1),
            speech_threshold REAL NOT NULL DEFAULT 0.5,
            silence_threshold REAL NOT NULL DEFAULT 0.35,
            min_speech_ms INTEGER NOT NULL DEFAULT 64,
            min_silence_ms INTEGER NOT NULL DEFAULT 300
        ) STRICT;
        CREATE TABLE configuration_stt(
            id INTEGER PRIMARY KEY CHECK(id=1) REFERENCES configuration_speech(id),
            provider TEXT NOT NULL CHECK(provider IN ('sensevoice','aliyun','volcengine')),
            model_path TEXT,
            tokens_path TEXT,
            endpoint TEXT,
            model TEXT,
            api_key TEXT,
            resource_id TEXT,
            CHECK(
                (provider='sensevoice' AND model_path IS NOT NULL AND tokens_path IS NOT NULL
                    AND endpoint IS NULL AND model IS NULL AND api_key IS NULL AND resource_id IS NULL)
                OR (provider='aliyun' AND model_path IS NULL AND tokens_path IS NULL
                    AND endpoint IS NOT NULL AND model IS NOT NULL AND api_key IS NOT NULL AND resource_id IS NULL)
                OR (provider='volcengine' AND model_path IS NULL AND tokens_path IS NULL
                    AND endpoint IS NOT NULL AND model IS NOT NULL AND api_key IS NOT NULL AND resource_id IS NOT NULL)
            )
        ) STRICT;
        CREATE TABLE configuration_tts(
            id INTEGER PRIMARY KEY CHECK(id=1) REFERENCES configuration_speech(id),
            provider TEXT NOT NULL CHECK(provider IN ('aliyun','volcengine')),
            endpoint TEXT NOT NULL,
            model TEXT NOT NULL,
            voice TEXT NOT NULL,
            api_key TEXT NOT NULL,
            resource_id TEXT,
            CHECK((provider='aliyun' AND resource_id IS NULL)
                OR (provider='volcengine' AND resource_id IS NOT NULL))
        ) STRICT;",
    )
    .map_err(|_| Error::storage())?;
    create_acp_tables(db)
}

fn create_acp_tables(db: &Connection) -> Result<()> {
    db.execute_batch(
        "CREATE TABLE configuration_acp(
            id INTEGER PRIMARY KEY CHECK(id>=1),
            command TEXT NOT NULL,
            agent_id TEXT NOT NULL UNIQUE,
            auth_method TEXT,
            handshake_timeout_ms INTEGER NOT NULL DEFAULT 15000,
            run_timeout_ms INTEGER NOT NULL DEFAULT 600000,
            cancel_timeout_ms INTEGER NOT NULL DEFAULT 5000,
            idle_timeout_ms INTEGER NOT NULL DEFAULT 1800000
        ) STRICT;
        CREATE TABLE configuration_acp_args(
            position INTEGER NOT NULL CHECK(position>=0),
            argument TEXT NOT NULL,
            acp_id INTEGER NOT NULL DEFAULT 1 REFERENCES configuration_acp(id),
            PRIMARY KEY(acp_id,position)
        ) STRICT;",
    )
    .map_err(|_| Error::storage())
}

pub(super) fn clear(db: &Connection) -> Result<()> {
    db.execute_batch(
        "DELETE FROM configuration_model_selections;
        DELETE FROM configuration_models;
        DELETE FROM configuration_providers;
        DELETE FROM configuration_stt;
        DELETE FROM configuration_tts;
        DELETE FROM configuration_speech;
        DELETE FROM configuration_acp_args;
        DELETE FROM configuration_acp;
        DELETE FROM host_configuration;",
    )
    .map_err(|_| Error::storage())
}

pub(super) fn migrate_v6(db: &Connection) -> Result<()> {
    db.execute_batch(
        "ALTER TABLE configuration_acp_args RENAME TO old_acp_args;
        ALTER TABLE configuration_acp RENAME TO old_acp;",
    )
    .map_err(|_| Error::storage())?;
    create_acp_tables(db)?;
    db.execute_batch("INSERT INTO configuration_acp SELECT * FROM old_acp;
        INSERT INTO configuration_acp_args(position,argument,acp_id) SELECT position,argument,acp_id FROM old_acp_args;
        DROP TABLE old_acp_args;
        DROP TABLE old_acp;").map_err(|_| Error::storage())
}
