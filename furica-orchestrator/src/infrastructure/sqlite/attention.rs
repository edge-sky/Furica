//! SQLite persistence for attention items, pending-injection ignore events, and coprocessing cursors.
use super::{JournalStore, connection};
use crate::{
    Error, Result,
    attention::domain::{
        AttentionIgnoreEvent, AttentionItem, AttentionPatch, AttentionStatus,
        MAX_ACTIVE_ATTENTION_ITEMS, MAX_ATTENTION_DIALOGUE_BYTES, MAX_ATTENTION_DIALOGUE_MESSAGES,
        MAX_ATTENTION_MESSAGE_BYTES, MAX_IGNORED_CONTEXT_ITEMS,
    },
    configuration::application::items::redact_text,
    memory::domain::truncate_utf8,
};
use furica_executor::{
    conversation::{Message, MessageCategory, MessageContent, MessageState, now_ms},
    text_model::ModelMessage,
};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde_json::json;
use std::collections::HashSet;
use uuid::Uuid;

const ATTENTION_CURSOR_KIND: &str = "attention";

#[derive(Clone, Debug)]
pub(crate) struct AttentionDialogueEntry {
    pub sequence: i64,
    pub role: &'static str,
    pub text: String,
}

#[derive(Clone, Debug)]
pub(crate) struct AttentionBatch {
    pub dialogue: Vec<AttentionDialogueEntry>,
    pub active_items: Vec<AttentionItem>,
    pub ignored_items: Vec<(Uuid, String)>,
}

pub(super) fn create_tables(db: &Connection) -> Result<()> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS attention_items(
            id TEXT PRIMARY KEY NOT NULL,
            title TEXT NOT NULL,
            normalized_title TEXT NOT NULL,
            progress TEXT NOT NULL,
            status TEXT NOT NULL CHECK(status IN ('active', 'completed', 'ignored')),
            created_at_ms INTEGER NOT NULL,
            updated_at_ms INTEGER NOT NULL
        ) STRICT;
        CREATE INDEX IF NOT EXISTS attention_items_status_updated
            ON attention_items(status, updated_at_ms DESC, id ASC);
        CREATE INDEX IF NOT EXISTS attention_items_normalized_status
            ON attention_items(normalized_title, status);
        CREATE TABLE IF NOT EXISTS attention_ignore_events(
            event_id TEXT PRIMARY KEY NOT NULL,
            attention_id TEXT NOT NULL UNIQUE,
            title TEXT NOT NULL,
            created_at_ms INTEGER NOT NULL
        ) STRICT;
        CREATE TABLE IF NOT EXISTS coprocessing_cursors(
            kind TEXT PRIMARY KEY NOT NULL,
            last_sequence INTEGER NOT NULL DEFAULT 0,
            updated_at_ms INTEGER NOT NULL
        ) STRICT;",
    )
    .map_err(|_| Error::storage())
}

pub(super) fn load_pending_ignore_events(tx: &Connection) -> Result<Vec<AttentionIgnoreEvent>> {
    let mut stmt = tx
        .prepare(
            "SELECT e.event_id, e.attention_id, e.title, e.created_at_ms
             FROM main_inputs i
             JOIN attention_ignore_events e ON e.event_id = i.message_id
             WHERE i.state = 'pending_injection'
             ORDER BY i.rowid ASC",
        )
        .map_err(|_| Error::storage())?;
    let rows = stmt
        .query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, i64>(3)?,
            ))
        })
        .map_err(|_| Error::storage())?;
    let mut events = Vec::new();
    for row in rows {
        let (event_id, attention_id, title, created_at_ms) = row.map_err(|_| Error::storage())?;
        events.push(AttentionIgnoreEvent {
            event_id: Uuid::parse_str(&event_id).map_err(|_| Error::storage())?,
            attention_id: Uuid::parse_str(&attention_id).map_err(|_| Error::storage())?,
            title,
            created_at_ms,
        });
    }
    Ok(events)
}

pub(super) fn mark_pending_injections_consumed(tx: &Connection, event_ids: &[Uuid]) -> Result<()> {
    for id in event_ids {
        tx.execute(
            "UPDATE main_inputs SET state = 'consumed'
             WHERE message_id = ?1 AND state = 'pending_injection'",
            [id.to_string()],
        )
        .map_err(|_| Error::storage())?;
    }
    Ok(())
}

fn load_active_items_in_tx(tx: &Connection) -> Result<Vec<AttentionItem>> {
    let mut stmt = tx
        .prepare(
            "SELECT id, title, progress, status, updated_at_ms
             FROM attention_items
             WHERE status = 'active'
             ORDER BY created_at_ms ASC, id ASC",
        )
        .map_err(|_| Error::storage())?;
    let rows = stmt
        .query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, i64>(4)?,
            ))
        })
        .map_err(|_| Error::storage())?;
    let mut items = Vec::new();
    for row in rows {
        let (id, title, progress, status, updated_at_ms) = row.map_err(|_| Error::storage())?;
        let Some(status) = AttentionStatus::parse(&status) else {
            continue;
        };
        items.push(AttentionItem {
            id: Uuid::parse_str(&id).map_err(|_| Error::storage())?,
            title,
            progress,
            status,
            updated_at_ms,
        });
    }
    Ok(items)
}

fn load_recent_ignored_items_in_tx(tx: &Connection) -> Result<Vec<(Uuid, String)>> {
    let mut stmt = tx
        .prepare(
            "SELECT id, title
             FROM attention_items
             WHERE status = 'ignored'
             ORDER BY updated_at_ms DESC, id ASC
             LIMIT ?1",
        )
        .map_err(|_| Error::storage())?;
    let rows = stmt
        .query_map([MAX_IGNORED_CONTEXT_ITEMS as i64], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })
        .map_err(|_| Error::storage())?;
    let mut items = Vec::new();
    for row in rows {
        let (id, title) = row.map_err(|_| Error::storage())?;
        items.push((Uuid::parse_str(&id).map_err(|_| Error::storage())?, title));
    }
    Ok(items)
}

fn load_titles_by_status(tx: &Connection, status: AttentionStatus) -> Result<HashSet<String>> {
    let mut stmt = tx
        .prepare("SELECT normalized_title FROM attention_items WHERE status = ?1")
        .map_err(|_| Error::storage())?;
    let rows = stmt
        .query_map([status.as_str()], |r| r.get::<_, String>(0))
        .map_err(|_| Error::storage())?;
    rows.collect::<rusqlite::Result<HashSet<_>>>()
        .map_err(|_| Error::storage())
}

fn extract_dialogue_entry(
    sequence: i64,
    message: &Message,
    secrets: &[String],
) -> Option<AttentionDialogueEntry> {
    if message.state != MessageState::Complete {
        return None;
    }
    let (role, raw_text) = match (&message.category, &message.content) {
        (MessageCategory::UserInput, MessageContent::Model(ModelMessage::User(text))) => {
            ("user", text.trim().to_owned())
        }
        (
            MessageCategory::ExecutionResult,
            MessageContent::Model(ModelMessage::Assistant(assistant)),
        ) if assistant.tool_calls().next().is_none() => ("assistant", assistant.text().trim().to_owned()),
        (MessageCategory::Event, MessageContent::Model(ModelMessage::ExecutionContext(value)))
            if value.get("acp_question").is_none() =>
        {
            ("event", serde_json::to_string(value).ok()?)
        }
        _ => return None,
    };
    let redacted = redact_text(&raw_text, secrets);
    let cleaned = redacted.trim();
    if cleaned.is_empty() {
        return None;
    }
    Some(AttentionDialogueEntry {
        sequence,
        role,
        text: truncate_utf8(cleaned, MAX_ATTENTION_MESSAGE_BYTES),
    })
}

impl JournalStore {
    pub(crate) fn list_active_attention_items(&self) -> Result<Vec<AttentionItem>> {
        let db = connection(&self.path, false)?;
        load_active_items_in_tx(&db)
    }

    /// Atomically mark an active item ignored and enqueue one pending-injection ignore event.
    /// Returns `Ok(true)` if the item transitioned from active to ignored, `Ok(false)` if already
    /// ignored/completed (idempotent), or `not_found` if the ID does not exist.
    pub(crate) fn ignore_attention_item(&self, id: Uuid) -> Result<bool> {
        let mut db = connection(&self.path, false)?;
        let tx = db
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|_| Error::storage())?;
        let row: Option<(String, String)> = tx
            .query_row(
                "SELECT title, status FROM attention_items WHERE id = ?1",
                [id.to_string()],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()
            .map_err(|_| Error::storage())?;
        let Some((title, status)) = row else {
            return Err(Error::new("not_found", "attention item does not exist"));
        };
        if status != AttentionStatus::Active.as_str() {
            tx.commit().map_err(|_| Error::storage())?;
            return Ok(false);
        }
        let now = i64::try_from(now_ms()).unwrap_or(i64::MAX);
        let event_id = Uuid::new_v4();
        let updated = tx
            .execute(
                "UPDATE attention_items SET status = 'ignored', updated_at_ms = ?2
                 WHERE id = ?1 AND status = 'active'",
                params![id.to_string(), now],
            )
            .map_err(|_| Error::storage())?;
        if updated != 1 {
            tx.commit().map_err(|_| Error::storage())?;
            return Ok(false);
        }
        tx.execute(
            "INSERT INTO attention_ignore_events(event_id, attention_id, title, created_at_ms)
             VALUES(?1, ?2, ?3, ?4)",
            params![event_id.to_string(), id.to_string(), title, now],
        )
        .map_err(|_| Error::storage())?;
        tx.execute(
            "INSERT INTO main_inputs(message_id, state) VALUES(?1, 'pending_injection')",
            [event_id.to_string()],
        )
        .map_err(|_| Error::storage())?;
        tx.commit().map_err(|_| Error::storage())?;
        Ok(true)
    }

    pub(crate) fn consume_pending_injections(&self, event_ids: &[Uuid]) -> Result<()> {
        if event_ids.is_empty() {
            return Ok(());
        }
        let mut db = connection(&self.path, false)?;
        let tx = db
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|_| Error::storage())?;
        mark_pending_injections_consumed(&tx, event_ids)?;
        tx.commit().map_err(|_| Error::storage())?;
        Ok(())
    }

    /// Load bounded chronological unprocessed dialogue together with active and recently ignored items.
    /// Returns `Ok(None)` when there is no new dialogue after the saved attention cursor.
    pub(crate) fn load_attention_batch(&self, secrets: &[String]) -> Result<Option<AttentionBatch>> {
        let mut db = connection(&self.path, false)?;
        let tx = db.transaction().map_err(|_| Error::storage())?;
        let last_sequence: i64 = tx
            .query_row(
                "SELECT last_sequence FROM coprocessing_cursors WHERE kind = ?1",
                [ATTENTION_CURSOR_KIND],
                |r| r.get(0),
            )
            .optional()
            .map_err(|_| Error::storage())?
            .unwrap_or(0);

        let mut stmt = tx
            .prepare(
                "SELECT sequence, document
                 FROM messages
                 WHERE sequence > ?1
                   AND json_extract(document, '$.state') = 'Complete'
                   AND json_type(document, '$.content.Model.ExecutionContext.acp_question') IS NULL
                   AND NOT EXISTS (
                       SELECT 1
                       FROM json_each(document, '$.content.Model.Assistant.content') p
                       WHERE json_type(p.value, '$.ToolCall') IS NOT NULL
                   )
                   AND (
                       json_extract(document, '$.category') IN ('user_input', 'execution_result')
                       OR (
                           json_extract(document, '$.category') = 'event'
                           AND json_extract(document, '$.route') IN ('direct', 'main', 'output')
                       )
                   )
                 ORDER BY sequence ASC
                 LIMIT ?2",
            )
            .map_err(|_| Error::storage())?;

        let mut dialogue = Vec::new();
        let mut used_bytes = 0usize;
        let mut scan_after = last_sequence;
        let mut budget_full = false;
        while dialogue.len() < MAX_ATTENTION_DIALOGUE_MESSAGES && !budget_full {
            let candidates: Vec<(i64, String)> = stmt
                .query_map(
                    params![scan_after, MAX_ATTENTION_DIALOGUE_MESSAGES as i64],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .map_err(|_| Error::storage())?
                .collect::<rusqlite::Result<Vec<_>>>()
                .map_err(|_| Error::storage())?;
            if candidates.is_empty() {
                break;
            }
            for (sequence, document) in &candidates {
                scan_after = *sequence;
                let message: Message =
                    serde_json::from_str(document).map_err(|_| Error::storage())?;
                let Some(entry) = extract_dialogue_entry(*sequence, &message, secrets) else {
                    continue;
                };
                let encoded = json!({"role": entry.role, "text": entry.text});
                let size = serde_json::to_string(&encoded).map_or(usize::MAX, |s| s.len());
                if !dialogue.is_empty()
                    && used_bytes.saturating_add(size) > MAX_ATTENTION_DIALOGUE_BYTES
                {
                    budget_full = true;
                    break;
                }
                used_bytes = used_bytes.saturating_add(size);
                dialogue.push(entry);
                if dialogue.len() >= MAX_ATTENTION_DIALOGUE_MESSAGES {
                    break;
                }
            }
        }
        drop(stmt);

        if dialogue.is_empty() {
            return Ok(None);
        }

        let active_items = load_active_items_in_tx(&tx)?;
        let ignored_items = load_recent_ignored_items_in_tx(&tx)?;
        tx.commit().map_err(|_| Error::storage())?;

        Ok(Some(AttentionBatch {
            dialogue,
            active_items,
            ignored_items,
        }))
    }

    /// Commit validated attention changes against the latest SQLite state and advance the cursor.
    /// Returns `Ok(true)` if the active attention list changed.
    pub(crate) fn commit_attention_update(
        &self,
        consumed_max_sequence: i64,
        patch: &AttentionPatch,
    ) -> Result<bool> {
        let mut db = connection(&self.path, false)?;
        let tx = db
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|_| Error::storage())?;
        let now = i64::try_from(now_ms()).unwrap_or(i64::MAX);
        let mut changed = false;

        // 1. Mark active items completed; never overwrite ignored items.
        for id in &patch.complete {
            let updated = tx
                .execute(
                    "UPDATE attention_items
                     SET status = 'completed', updated_at_ms = ?2
                     WHERE id = ?1 AND status = 'active'",
                    params![id.to_string(), now],
                )
                .map_err(|_| Error::storage())?;
            if updated == 1 {
                changed = true;
            }
        }

        let mut active_titles = load_titles_by_status(&tx, AttentionStatus::Active)?;
        let ignored_titles = load_titles_by_status(&tx, AttentionStatus::Ignored)?;

        // 2. Update active items; stale results for ignored/completed items are silently skipped.
        for item in &patch.update {
            let current: Option<(String, String, String, String)> = tx
                .query_row(
                    "SELECT title, normalized_title, progress, status
                     FROM attention_items
                     WHERE id = ?1",
                    [item.id.to_string()],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
                )
                .optional()
                .map_err(|_| Error::storage())?;
            let Some((cur_title, cur_norm, cur_progress, cur_status)) = current else {
                continue;
            };
            if cur_status != AttentionStatus::Active.as_str() {
                continue;
            }
            let (next_title, next_norm) = match &item.title {
                Some((title, norm))
                    if *norm != cur_norm
                        && !ignored_titles.contains(norm)
                        && !active_titles.contains(norm) =>
                {
                    (title.clone(), norm.clone())
                }
                _ => (cur_title.clone(), cur_norm.clone()),
            };
            if next_title == cur_title && item.progress == cur_progress {
                continue;
            }
            let updated = tx
                .execute(
                    "UPDATE attention_items
                     SET title = ?2, normalized_title = ?3, progress = ?4, updated_at_ms = ?5
                     WHERE id = ?1 AND status = 'active'",
                    params![item.id.to_string(), next_title, next_norm, item.progress, now],
                )
                .map_err(|_| Error::storage())?;
            if updated == 1 {
                if next_norm != cur_norm {
                    active_titles.remove(&cur_norm);
                    active_titles.insert(next_norm);
                }
                changed = true;
            }
        }

        // 3. Add new items while preventing duplicates and preventing reopening ignored items.
        let mut active_count: usize = tx
            .query_row(
                "SELECT count(*) FROM attention_items WHERE status = 'active'",
                [],
                |r| r.get::<_, i64>(0),
            )
            .map_err(|_| Error::storage())?
            .max(0) as usize;

        for (offset, new_item) in patch.add.iter().enumerate() {
            if active_count >= MAX_ACTIVE_ATTENTION_ITEMS {
                break;
            }
            if active_titles.contains(&new_item.normalized_title)
                || ignored_titles.contains(&new_item.normalized_title)
            {
                continue;
            }
            let id = Uuid::new_v4();
            let stamp = now.saturating_add(offset as i64);
            tx.execute(
                "INSERT INTO attention_items(
                     id, title, normalized_title, progress, status, created_at_ms, updated_at_ms
                 ) VALUES(?1, ?2, ?3, ?4, 'active', ?5, ?5)",
                params![
                    id.to_string(),
                    new_item.title,
                    new_item.normalized_title,
                    new_item.progress,
                    stamp
                ],
            )
            .map_err(|_| Error::storage())?;
            active_titles.insert(new_item.normalized_title.clone());
            active_count += 1;
            changed = true;
        }

        // 4. Advance attention cursor only to the confirmed processed sequence.
        tx.execute(
            "INSERT INTO coprocessing_cursors(kind, last_sequence, updated_at_ms)
             VALUES(?1, ?2, ?3)
             ON CONFLICT(kind) DO UPDATE SET
                 last_sequence = max(coprocessing_cursors.last_sequence, excluded.last_sequence),
                 updated_at_ms = excluded.updated_at_ms",
            params![ATTENTION_CURSOR_KIND, consumed_max_sequence, now],
        )
        .map_err(|_| Error::storage())?;

        tx.commit().map_err(|_| Error::storage())?;
        Ok(changed)
    }
}
