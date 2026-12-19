//! Orchestrator-owned record organization. Executor messages are persisted atomically and queried here.
#[path = "routing.rs"]
mod routing;

use crate::{Error, Result};
use furica_executor::conversation::{JournalData, JournalEvent, Message, MessageRoute};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::{Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use uuid::Uuid;

#[derive(Clone)]
pub struct JournalStore {
    pub(super) path: PathBuf,
    max_context_bytes: u64,
}

pub(super) fn create_tables(db: &Connection) -> Result<()> {
    db.execute_batch("CREATE TABLE messages(id TEXT PRIMARY KEY NOT NULL, sequence INTEGER NOT NULL UNIQUE, document TEXT NOT NULL);
        CREATE TABLE runs(id TEXT PRIMARY KEY NOT NULL, document TEXT NOT NULL);
        CREATE TABLE tool_calls(id TEXT PRIMARY KEY NOT NULL, document TEXT NOT NULL);
        CREATE TABLE IF NOT EXISTS main_inputs(message_id TEXT PRIMARY KEY, state TEXT NOT NULL);
        CREATE TABLE received_messages(stream TEXT PRIMARY KEY NOT NULL, sequence INTEGER NOT NULL, document TEXT NOT NULL);")
    .map_err(|_| Error::storage())
}

impl JournalStore {
    pub fn new(path: impl AsRef<Path>, max_context_bytes: u64) -> Self {
        Self {
            path: path.as_ref().into(),
            max_context_bytes,
        }
    }
    /// Only the newest receipt per runtime is retained. Repeated delivery must match exactly.
    pub fn receive(&self, stream: Uuid, sequence: u64, events: &[JournalEvent]) -> Result<()> {
        let mut db = super::connection(&self.path, false)?;
        let tx = db
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|_| Error::storage())?;
        let payload = serde_json::to_string(events).map_err(|_| Error::storage())?;
        let sequence = i64::try_from(sequence).map_err(|_| Error::storage())?;
        let previous: Option<(i64, String)> = tx
            .query_row(
                "SELECT sequence,document FROM received_messages WHERE stream=?1",
                [stream.to_string()],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()
            .map_err(|_| Error::storage())?;
        if let Some((last, content)) = &previous
            && sequence == *last
            && *content == payload
        {
            return Ok(());
        }
        if Some(sequence) != previous.map_or(Some(1), |(last, _)| last.checked_add(1)) {
            return Err(Error::new(
                "invalid_delivery",
                "message delivery is conflicting or out of order",
            ));
        }
        for event in events {
            write_event(&tx, event)?;
        }
        tx.execute("INSERT INTO received_messages(stream,sequence,document) VALUES(?1,?2,?3)
            ON CONFLICT(stream) DO UPDATE SET sequence=excluded.sequence,document=excluded.document",
            params![stream.to_string(),sequence,payload]).map_err(|_| Error::storage())?;
        tx.commit().map_err(|_| Error::storage())
    }
    pub fn context(&self) -> Result<JournalData> {
        self.read_context(false)
    }

    pub(crate) fn runtime_context(&self) -> Result<JournalData> {
        self.read_context(true)
    }

    fn read_context(&self, operational: bool) -> Result<JournalData> {
        let mut db = super::connection(&self.path, false)?;
        let tx = db.transaction().map_err(|_| Error::storage())?;
        let message_filter = if operational {
            " WHERE json_type(document,'$.content.ToolResult') IS NOT NULL
               OR json_extract(document,'$.state')='Streaming'
               OR sequence=(SELECT max(sequence) FROM messages)"
        } else {
            ""
        };
        let mut bytes = 0_u64;
        for (table, filter) in [
            ("messages", message_filter),
            ("runs", ""),
            ("tool_calls", ""),
        ] {
            let n: u64 = tx.query_row(&format!("SELECT coalesce(sum(length(CAST(document AS BLOB))),0) FROM {table}{filter}"), [], |r|r.get(0)).map_err(|_| Error::storage())?;
            bytes = bytes.checked_add(n).ok_or_else(Error::storage)?;
        }
        if bytes > self.max_context_bytes {
            return Err(Error::new(
                "context_too_large",
                "conversation context exceeds its configured limit",
            ));
        }
        let data = JournalData {
            messages: read_records(&tx, "messages", message_filter)?,
            runs: read_records(&tx, "runs", "")?,
            tool_calls: read_records(&tx, "tool_calls", "")?,
        };
        data.validate().map_err(|_| Error::storage())?;
        Ok(data)
    }
    /// One transaction supplies both the page and its total.
    pub fn page(
        &self,
        tag: Option<String>,
        resource: &str,
        offset: usize,
        limit: usize,
    ) -> Result<Value> {
        let table = match resource {
            "messages" => "messages",
            "runs" => "runs",
            "tool-calls" => "tool_calls",
            _ => return Err(Error::new("not_found", "resource does not exist")),
        };
        let mut db = super::connection(&self.path, false)?;
        let tx = db.transaction().map_err(|_| Error::storage())?;
        if tag.is_some() && !matches!(resource, "messages" | "runs") {
            return Err(Error::new(
                "invalid_tag_filter",
                "tag filtering requires messages or runs",
            ));
        }
        let filter = if tag.is_some() {
            "EXISTS (SELECT 1 FROM json_each(document,'$.tags') WHERE value=?1)"
        } else {
            "?1 IS NULL"
        };
        let filter = if resource == "messages" {
            format!("({filter}) AND json_type(document,'$.content.Model.ExecutionContext.acp_question') IS NULL
                AND (coalesce(json_extract(document,'$.category'),'record')!='event'
                OR json_extract(document,'$.route') IN ('main','output')
                OR (json_extract(document,'$.route') IS NULL AND json_array_length(document,'$.tags')>0))")
        } else {
            filter.to_owned()
        };
        let total: u64 = tx
            .query_row(
                &format!("SELECT count(*) FROM {table} WHERE {filter}"),
                [&tag],
                |r| r.get(0),
            )
            .map_err(|_| Error::storage())?;
        let offset_sql = i64::try_from(offset).unwrap_or(i64::MAX);
        let limit_sql = i64::try_from(limit).map_err(|_| Error::config())?;
        let order = if resource == "messages" {
            "sequence"
        } else {
            "rowid"
        };
        let mut stmt = tx
            .prepare(&format!(
                "SELECT document FROM {table} WHERE {filter} ORDER BY {order} LIMIT ?2 OFFSET ?3"
            ))
            .map_err(|_| Error::storage())?;
        let mut items: Vec<Value> = stmt
            .query_map(params![tag, limit_sql, offset_sql], |r| {
                r.get::<_, String>(0)
            })
            .map_err(|_| Error::storage())?
            .map(|s| {
                serde_json::from_str(&s.map_err(|_| Error::storage())?)
                    .map_err(|_| Error::storage())
            })
            .collect::<Result<_>>()?;
        if resource == "runs" && !items.is_empty() {
            attach_agent_results(&tx, &mut items)?;
        }
        Ok(json!({"items":items,"offset":offset,"limit":limit,"total":total}))
    }
    pub fn finish_delivery(&self, stream: Uuid) -> Result<()> {
        super::connection(&self.path, false)?
            .execute(
                "DELETE FROM received_messages WHERE stream=?1",
                [stream.to_string()],
            )
            .map_err(|_| Error::storage())?;
        Ok(())
    }
}

pub(super) fn ensure_completion_index(db: &Connection) -> Result<()> {
    db.execute_batch(
        "CREATE INDEX IF NOT EXISTS acp_completion_run ON messages(
            json_extract(document,'$.content.Model.ExecutionContext.acp_completed.run_id'))
         WHERE json_extract(document,'$.content.Model.ExecutionContext.acp_completed.run_id') IS NOT NULL;"
    ).map_err(|_| Error::storage())
}

// Reuse the public completion already stored by Router, including for earlier runs.
// One query per page, without loading prompts or contacting the original agent.
fn attach_agent_results(db: &Connection, items: &mut [Value]) -> Result<()> {
    let mut runs: std::collections::HashMap<String, &mut Value> = items
        .iter_mut()
        .filter_map(|run| Some((run["id"].as_str()?.to_owned(), run)))
        .collect();
    let ids = json!(runs.keys().collect::<Vec<_>>());
    let mut stmt = db.prepare(
        "SELECT json_extract(document,'$.content.Model.ExecutionContext.acp_completed')
         FROM messages WHERE json_extract(document,'$.content.Model.ExecutionContext.acp_completed.run_id')
         IN (SELECT value FROM json_each(?1))"
    ).map_err(|_| Error::storage())?;
    let mut rows = stmt
        .query([ids.to_string()])
        .map_err(|_| Error::storage())?;
    while let Some(row) = rows.next().map_err(|_| Error::storage())? {
        let document: String = row.get(0).map_err(|_| Error::storage())?;
        let event: Value = serde_json::from_str(&document).map_err(|_| Error::storage())?;
        if let Some(run) = event["run_id"].as_str().and_then(|id| runs.get_mut(id)) {
            if let Some(text) = event["result"]["text"].as_str().filter(|s| !s.is_empty()) {
                run["agent_reply"] = json!(text);
            }
            if run["error"].is_null() && event["error"].is_string() {
                run["error"] = event["error"].clone();
            }
        }
    }
    Ok(())
}

fn read_records<T: DeserializeOwned>(db: &Connection, table: &str, filter: &str) -> Result<Vec<T>> {
    let order = if table == "messages" {
        "sequence"
    } else {
        "rowid"
    };
    let mut stmt = db
        .prepare(&format!(
            "SELECT document FROM {table}{filter} ORDER BY {order}"
        ))
        .map_err(|_| Error::storage())?;
    stmt.query_map([], |r| r.get::<_, String>(0))
        .map_err(|_| Error::storage())?
        .map(|s| {
            serde_json::from_str(&s.map_err(|_| Error::storage())?).map_err(|_| Error::storage())
        })
        .collect()
}
fn write_record(db: &Connection, table: &str, id: Uuid, record: &impl Serialize) -> Result<()> {
    let document = serde_json::to_string(record).map_err(|_| Error::storage())?;
    db.execute(&format!("INSERT INTO {table}(id,document) VALUES(?1,?2) ON CONFLICT(id) DO UPDATE SET document=excluded.document"),
        params![id.to_string(),document]).map_err(|_| Error::storage())?;
    Ok(())
}
fn write_event(db: &Connection, event: &JournalEvent) -> Result<()> {
    match event {
        JournalEvent::MessageRecorded(v) => {
            let document = serde_json::to_string(v).map_err(|_| Error::storage())?;
            let updated = db.execute(
                "INSERT INTO messages(id,sequence,document) VALUES(?1,?2,?3)
                 ON CONFLICT(id) DO UPDATE SET document=excluded.document WHERE messages.sequence=excluded.sequence
                 AND (json_extract(messages.document,'$.route') IS NULL
                    OR json_extract(messages.document,'$.route')=json_extract(excluded.document,'$.route'))",
                params![v.id.to_string(),v.sequence,document]).map_err(|_| Error::storage())?;
            if updated != 1 {
                // Startup re-delivers the last record. A legacy route deserializes as
                // Direct, but its original document and queue state must stay intact.
                if v.route == Some(MessageRoute::Direct) {
                    let legacy: Option<String> = db
                        .query_row(
                            "SELECT document FROM messages WHERE id=?1 AND sequence=?2
                         AND json_extract(document,'$.route') IN ('main','output')",
                            params![v.id.to_string(), v.sequence],
                            |row| row.get(0),
                        )
                        .optional()
                        .map_err(|_| Error::storage())?;
                    if let Some(legacy) = legacy {
                        let original: Message =
                            serde_json::from_str(&legacy).map_err(|_| Error::storage())?;
                        if serde_json::to_string(&original).map_err(|_| Error::storage())?
                            == document
                        {
                            return Ok(());
                        }
                    }
                }
                return Err(Error::new(
                    "invalid_delivery",
                    "message sequence or route changed",
                ));
            }
            if v.route == Some(MessageRoute::Direct) {
                // Commit admission with its tags. Re-delivery and runtime import keep the original queue state.
                db.execute("INSERT INTO main_inputs(message_id,state) VALUES(?1,'waiting') ON CONFLICT(message_id) DO NOTHING", [v.id.to_string()]).map_err(|_| Error::storage())?;
            }
            Ok(())
        }
        JournalEvent::RunChanged { run: v, .. } => write_record(db, "runs", v.id, v),
        JournalEvent::ToolCallRecorded(v) => write_record(db, "tool_calls", v.id, v),
        _ => Err(Error::new(
            "invalid_delivery",
            "transient notifications cannot be persisted as business messages",
        )),
    }
}
