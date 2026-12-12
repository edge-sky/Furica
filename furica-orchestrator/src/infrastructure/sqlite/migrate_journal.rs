//! Preserve main conversation records and discard obsolete local agent history.
use super::journal;
use crate::{Error, Result};
use rusqlite::Connection;

pub(super) fn migrate(db: &Connection) -> Result<()> {
    let sql = |s: &str| db.execute_batch(s).map_err(|_| Error::storage());
    let exists = |name: &str| {
        db.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name=?1)",
            [name],
            |r| r.get::<_, bool>(0),
        )
        .map_err(|_| Error::storage())
    };
    if !exists("messages")? {
        sql("DROP TABLE IF EXISTS sessions")?;
        return journal::create_tables(db);
    }
    let legacy: bool = db
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info('messages') WHERE name='session_id')",
            [],
            |r| r.get(0),
        )
        .map_err(|_| Error::storage())?;
    if !legacy {
        return Ok(());
    }
    for table in [
        "messages",
        "runs",
        "tool_calls",
        "questions",
        "received_messages",
    ] {
        sql(&format!("ALTER TABLE {table} RENAME TO legacy_{table}"))?;
    }
    journal::create_tables(db)?;
    sql("INSERT INTO messages(id,sequence,document)
        SELECT id,n,json_set(json_remove(document,'$.session_id','$.acp_session_id'),'$.sequence',n,'$.category',
            CASE WHEN json_extract(document,'$.category') IS NOT NULL THEN json_extract(document,'$.category')
                 WHEN json_extract(document,'$.acp_session_id') IS NULL AND json_type(document,'$.content.Model.User') IS NOT NULL THEN 'user_input'
                 WHEN json_extract(document,'$.acp_session_id') IS NULL AND json_type(document,'$.content.Model.Assistant') IS NOT NULL
                      AND NOT EXISTS(SELECT 1 FROM json_each(document,'$.content.Model.Assistant.content') WHERE json_type(value,'$.ToolCall') IS NOT NULL) THEN 'execution_result'
                 ELSE 'record' END)
        FROM (SELECT id,document,row_number() OVER(ORDER BY rowid) n FROM legacy_messages
            WHERE json_extract(document,'$.acp_session_id') IS NULL) ORDER BY n;
        INSERT INTO tool_calls SELECT id,json_remove(document,'$.session_id','$.acp_session_id') FROM legacy_tool_calls
            WHERE json_extract(document,'$.acp_session_id') IS NULL ORDER BY rowid;
        INSERT OR IGNORE INTO main_inputs SELECT id,'consumed' FROM legacy_messages
            WHERE session_id != '66757269-6361-4000-8000-000000000001' AND id IN (SELECT id FROM messages WHERE json_extract(document,'$.category') IN ('event','user_input'));
        DROP TABLE legacy_messages; DROP TABLE legacy_runs; DROP TABLE legacy_questions;
        DROP TABLE legacy_tool_calls; DROP TABLE legacy_received_messages; DROP TABLE acp_sessions; DROP TABLE sessions;")?;
    if exists("task_runs")? {
        sql("ALTER TABLE task_runs DROP COLUMN session_id")?;
    }
    Ok(())
}

pub(super) fn clear_agent_history(db: &Connection) -> Result<()> {
    db.execute_batch("DROP TABLE IF EXISTS questions;
        DELETE FROM received_messages;
        DELETE FROM runs;
        DELETE FROM messages WHERE json_extract(document,'$.run_id') IS NOT NULL
            OR json_type(document,'$.source.Agent') IS NOT NULL;
        DELETE FROM tool_calls WHERE json_extract(document,'$.run_id') IS NOT NULL;
        DELETE FROM messages WHERE json_extract(document,'$.content.ToolResult') IN (
            SELECT id FROM tool_calls WHERE json_extract(document,'$.name') IN ('prepare_run','get_execution_status','answer_question','cancel_run'));
        DELETE FROM tool_calls WHERE json_extract(document,'$.name') IN ('prepare_run','get_execution_status','answer_question','cancel_run');
        DELETE FROM messages WHERE EXISTS (
            SELECT 1 FROM json_each(document,'$.content.Model.Assistant.content') AS part
            WHERE json_extract(part.value,'$.ToolCall.name') IN ('prepare_run','get_execution_status','answer_question','cancel_run'));
        DELETE FROM main_inputs WHERE message_id NOT IN (SELECT id FROM messages);")
        .map_err(|_| Error::storage())?;
    let has_receipts: bool = db
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='task_records')",
            [],
            |row| row.get(0),
        )
        .map_err(|_| Error::storage())?;
    if has_receipts {
        // Receipts for a task form one ordered stream. Clear affected streams together.
        db.execute_batch("DELETE FROM task_records WHERE task_id IN (
            SELECT task_id FROM task_records, json_each(task_records.document,'$.Assistant.content') AS part
            WHERE json_extract(part.value,'$.ToolCall.name') IN ('prepare_run','get_execution_status','answer_question','cancel_run'));")
            .map_err(|_| Error::storage())?;
    }
    Ok(())
}
