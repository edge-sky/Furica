//! One-time reader for the version 4 JSON key/value configuration.
use crate::{Error, Result, configuration::application::OrchestratorConfig};
use rusqlite::Connection;
use serde_json::{Map, Value};

pub(super) fn read_config(db: &Connection) -> Result<OrchestratorConfig> {
    let mut statement = db
        .prepare("SELECT key,value FROM host_configuration ORDER BY key")
        .map_err(|_| Error::storage())?;
    let rows = statement
        .query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })
        .map_err(|_| Error::storage())?;
    let mut document = Value::Object(Map::new());
    for row in rows {
        let (key, value) = row.map_err(|_| Error::storage())?;
        if matches!(
            key.as_str(),
            "instructions"
                | "limits.connect_timeout_ms"
                | "limits.idle_timeout_ms"
                | "http.listen"
                | "http.token"
                | "http.allowed_origins"
        ) {
            continue;
        }
        let mut path = key.split('.').peekable();
        let mut current = &mut document;
        while let Some(field) = path.next() {
            if field.is_empty() {
                return Err(Error::config());
            }
            let object = current.as_object_mut().ok_or_else(Error::config)?;
            if path.peek().is_none() {
                let value: Value = serde_json::from_str(&value).map_err(|_| Error::config())?;
                if value.is_object() || object.insert(field.into(), value).is_some() {
                    return Err(Error::config());
                }
                break;
            }
            current = object
                .entry(field)
                .or_insert_with(|| Value::Object(Map::new()));
        }
    }
    let config: OrchestratorConfig =
        serde_json::from_value(document).map_err(|_| Error::config())?;
    config.validate()?;
    Ok(config)
}
