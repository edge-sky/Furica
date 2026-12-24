//! SQLite persistence for long-term memory and review turns (skills are file-based only).
use super::{JournalStore, connection};
use crate::{
    Error, Result,
    configuration::application::items::redact_text,
    memory::domain::{
        ExtractedMemoryItem, MAX_LONG_TERM_MEMORY_CHARS, MAX_REVIEW_DIALOGUE_BYTES,
        MAX_REVIEW_TURN_FIELD_BYTES, MAX_REVIEW_TURNS, MemoryKind, REVIEW_INTERVAL_TURNS,
        memory_char_count, merge_memories, normalize_memory_key, truncate_utf8,
    },
};
use furica_executor::{
    conversation::{Message, MessageCategory, MessageContent, MessageState, now_ms},
    text_model::ModelMessage,
};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde_json::json;
use uuid::Uuid;

const MAX_RETAINED_REVIEWED_TURNS: i64 = 256;

#[derive(Clone, Debug)]
pub(crate) struct ReviewTurn {
    pub id: i64,
    pub user: String,
    pub assistant: String,
}

#[derive(Clone, Debug)]
pub(crate) struct ReviewBatch {
    pub turns: Vec<ReviewTurn>,
    pub existing_memories: Vec<ExtractedMemoryItem>,
}

pub(crate) enum MemoryCommitMode<'a> {
    Incremental(&'a [ExtractedMemoryItem]),
    Replace(&'a [ExtractedMemoryItem]),
}

pub(super) fn create_tables(db: &Connection) -> Result<()> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS memory_review_turns(
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            result_message_id TEXT NOT NULL UNIQUE,
            input_message_ids TEXT NOT NULL,
            sequence INTEGER NOT NULL,
            reviewed INTEGER NOT NULL DEFAULT 0 CHECK(reviewed IN (0, 1)),
            created_at_ms INTEGER NOT NULL
        ) STRICT;
        CREATE INDEX IF NOT EXISTS memory_review_turns_pending
            ON memory_review_turns(reviewed, sequence ASC, id ASC);
        CREATE TABLE IF NOT EXISTS long_term_memories(
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            kind TEXT NOT NULL CHECK(kind IN ('style_preference', 'pitfall')),
            normalized_key TEXT NOT NULL,
            content TEXT NOT NULL,
            updated_at_ms INTEGER NOT NULL,
            UNIQUE(kind, normalized_key)
        ) STRICT;
        CREATE INDEX IF NOT EXISTS long_term_memories_kind_updated
            ON long_term_memories(kind, updated_at_ms DESC, id DESC);",
    )
    .map_err(|_| Error::storage())
}

pub(super) fn load_injected_memories(db: &Connection) -> Result<(Vec<String>, Vec<String>)> {
    let preferences = read_memory_kind(db, MemoryKind::StylePreference)?;
    let pitfalls = read_memory_kind(db, MemoryKind::Pitfall)?;
    Ok((preferences, pitfalls))
}

fn read_memory_kind(db: &Connection, kind: MemoryKind) -> Result<Vec<String>> {
    let mut stmt = db
        .prepare(
            "SELECT content FROM long_term_memories
             WHERE kind=?1
             ORDER BY updated_at_ms DESC, id DESC",
        )
        .map_err(|_| Error::storage())?;
    let rows = stmt
        .query_map([kind.as_str()], |r| r.get::<_, String>(0))
        .map_err(|_| Error::storage())?;
    rows.collect::<rusqlite::Result<Vec<_>>>()
        .map_err(|_| Error::storage())
}

fn load_all_memories(db: &Connection) -> Result<Vec<ExtractedMemoryItem>> {
    let mut stmt = db
        .prepare(
            "SELECT kind, content FROM long_term_memories
             ORDER BY updated_at_ms DESC, id DESC",
        )
        .map_err(|_| Error::storage())?;
    let rows = stmt
        .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
        .map_err(|_| Error::storage())?;
    let mut items = Vec::new();
    for row in rows {
        let (raw_kind, content) = row.map_err(|_| Error::storage())?;
        let kind = match raw_kind.as_str() {
            "style_preference" => MemoryKind::StylePreference,
            "pitfall" => MemoryKind::Pitfall,
            _ => continue,
        };
        let normalized_key = normalize_memory_key(&content);
        if normalized_key.is_empty() {
            continue;
        }
        items.push(ExtractedMemoryItem {
            kind,
            normalized_key,
            content,
        });
    }
    Ok(items)
}

fn read_message(db: &Connection, id: &str) -> Result<Option<Message>> {
    let document: Option<String> = db
        .query_row("SELECT document FROM messages WHERE id=?1", [id], |r| {
            r.get(0)
        })
        .optional()
        .map_err(|_| Error::storage())?;
    document
        .map(|doc| serde_json::from_str(&doc).map_err(|_| Error::storage()))
        .transpose()
}

impl JournalStore {
    /// Record one completed user-initiated Main turn idempotently with its exact input and reply IDs.
    pub(crate) fn record_completed_user_turn(
        &self,
        input_message_ids: &[Uuid],
        result_message_id: Uuid,
    ) -> Result<u64> {
        if input_message_ids.is_empty() {
            return Ok(0);
        }
        let mut db = connection(&self.path, false)?;
        let tx = db
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|_| Error::storage())?;
        let row: Option<(i64, String)> = tx
            .query_row(
                "SELECT sequence, document FROM messages WHERE id=?1",
                [result_message_id.to_string()],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()
            .map_err(|_| Error::storage())?;
        if let Some((sequence, document)) = row {
            let message: Message = serde_json::from_str(&document).map_err(|_| Error::storage())?;
            if message.category == MessageCategory::ExecutionResult
                && message.state == MessageState::Complete
            {
                let ids: Vec<String> = input_message_ids.iter().map(Uuid::to_string).collect();
                let encoded_ids = serde_json::to_string(&ids).map_err(|_| Error::storage())?;
                let now = i64::try_from(now_ms()).unwrap_or(i64::MAX);
                tx.execute(
                    "INSERT OR IGNORE INTO memory_review_turns(
                         result_message_id, input_message_ids, sequence, reviewed, created_at_ms
                     ) VALUES(?1, ?2, ?3, 0, ?4)",
                    params![result_message_id.to_string(), encoded_ids, sequence, now],
                )
                .map_err(|_| Error::storage())?;
            }
        }
        let pending: i64 = tx
            .query_row(
                "SELECT count(*) FROM memory_review_turns WHERE reviewed = 0",
                [],
                |r| r.get(0),
            )
            .map_err(|_| Error::storage())?;
        tx.commit().map_err(|_| Error::storage())?;
        Ok(u64::try_from(pending.max(0)).unwrap_or(0))
    }

    /// Load a bounded chronological batch of completed user-initiated turns plus the complete existing memory.
    pub(crate) fn load_review_batch(&self, secrets: &[String]) -> Result<Option<ReviewBatch>> {
        let mut db = connection(&self.path, false)?;
        let tx = db.transaction().map_err(|_| Error::storage())?;
        let pending: i64 = tx
            .query_row(
                "SELECT count(*) FROM memory_review_turns WHERE reviewed = 0",
                [],
                |r| r.get(0),
            )
            .map_err(|_| Error::storage())?;
        if u64::try_from(pending.max(0)).unwrap_or(0) < REVIEW_INTERVAL_TURNS {
            return Ok(None);
        }

        let mut stmt = tx
            .prepare(
                "SELECT id, input_message_ids, result_message_id
                 FROM memory_review_turns
                 WHERE reviewed = 0
                 ORDER BY sequence ASC, id ASC
                 LIMIT ?1",
            )
            .map_err(|_| Error::storage())?;
        let candidates: Vec<(i64, String, String)> = stmt
            .query_map([MAX_REVIEW_TURNS as i64], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?))
            })
            .map_err(|_| Error::storage())?
            .collect::<rusqlite::Result<Vec<_>>>()
            .map_err(|_| Error::storage())?;
        drop(stmt);

        let mut turns = Vec::new();
        let mut used_bytes = 0usize;
        for (turn_id, raw_inputs, result_id) in candidates {
            let input_ids: Vec<String> =
                serde_json::from_str(&raw_inputs).map_err(|_| Error::storage())?;
            let mut user_parts = Vec::new();
            for input_id in &input_ids {
                if let Some(message) = read_message(&tx, input_id)?
                    && message.category == MessageCategory::UserInput
                    && message.state == MessageState::Complete
                    && let MessageContent::Model(ModelMessage::User(text)) = message.content
                {
                    let cleaned = redact_text(text.trim(), secrets);
                    if !cleaned.is_empty() {
                        user_parts.push(cleaned);
                    }
                }
            }
            let assistant_text = match read_message(&tx, &result_id)? {
                Some(message)
                    if message.category == MessageCategory::ExecutionResult
                        && message.state == MessageState::Complete =>
                {
                    match message.content {
                        MessageContent::Model(ModelMessage::Assistant(assistant))
                            if assistant.tool_calls().next().is_none() =>
                        {
                            redact_text(assistant.text().trim(), secrets)
                        }
                        _ => String::new(),
                    }
                }
                _ => String::new(),
            };
            let user = truncate_utf8(&user_parts.join("\n"), MAX_REVIEW_TURN_FIELD_BYTES);
            let assistant = truncate_utf8(&assistant_text, MAX_REVIEW_TURN_FIELD_BYTES);
            let turn = ReviewTurn {
                id: turn_id,
                user,
                assistant,
            };
            let entry = json!({ "user": turn.user, "assistant": turn.assistant });
            let size = serde_json::to_string(&entry).map_or(usize::MAX, |s| s.len());
            if !turns.is_empty() && used_bytes.saturating_add(size) > MAX_REVIEW_DIALOGUE_BYTES {
                break;
            }
            used_bytes = used_bytes.saturating_add(size);
            turns.push(turn);
        }

        let existing_memories = load_all_memories(&tx)?;
        tx.commit().map_err(|_| Error::storage())?;

        Ok(Some(ReviewBatch {
            turns,
            existing_memories,
        }))
    }

    /// Pre-validate that the planned memory commit satisfies the hard 2048-char limit
    /// before writing any app-level skill files.
    pub(crate) fn validate_memory_commit(&self, mode: &MemoryCommitMode<'_>) -> Result<()> {
        let mut db = connection(&self.path, false)?;
        let tx = db.transaction().map_err(|_| Error::storage())?;
        validate_commit_in_tx(&tx, mode)
    }

    pub(crate) fn commit_memory_review(
        &self,
        consumed_turn_ids: &[i64],
        mode: MemoryCommitMode<'_>,
    ) -> Result<()> {
        let mut db = connection(&self.path, false)?;
        let tx = db
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|_| Error::storage())?;
        validate_commit_in_tx(&tx, &mode)?;
        let now = i64::try_from(now_ms()).unwrap_or(i64::MAX);

        match mode {
            MemoryCommitMode::Incremental(incoming) => {
                for (offset, item) in incoming.iter().enumerate() {
                    let stamp = now.saturating_add(offset as i64);
                    tx.execute(
                        "INSERT INTO long_term_memories(kind, normalized_key, content, updated_at_ms)
                         VALUES(?1, ?2, ?3, ?4)
                         ON CONFLICT(kind, normalized_key) DO UPDATE SET
                             content = excluded.content,
                             updated_at_ms = excluded.updated_at_ms",
                        params![item.kind.as_str(), item.normalized_key, item.content, stamp],
                    )
                    .map_err(|_| Error::storage())?;
                }
            }
            MemoryCommitMode::Replace(rewritten) => {
                let normalized = merge_memories(&[], rewritten);
                tx.execute("DELETE FROM long_term_memories", [])
                    .map_err(|_| Error::storage())?;
                for (offset, item) in normalized.iter().enumerate() {
                    let stamp = now.saturating_add(offset as i64);
                    tx.execute(
                        "INSERT INTO long_term_memories(kind, normalized_key, content, updated_at_ms)
                         VALUES(?1, ?2, ?3, ?4)",
                        params![item.kind.as_str(), item.normalized_key, item.content, stamp],
                    )
                    .map_err(|_| Error::storage())?;
                }
            }
        }

        for &turn_id in consumed_turn_ids {
            tx.execute(
                "UPDATE memory_review_turns SET reviewed = 1 WHERE id = ?1",
                [turn_id],
            )
            .map_err(|_| Error::storage())?;
        }

        tx.execute(
            "DELETE FROM memory_review_turns
             WHERE reviewed = 1
               AND id NOT IN (
                   SELECT id FROM memory_review_turns
                   WHERE reviewed = 1
                   ORDER BY sequence DESC, id DESC
                   LIMIT ?1
               )",
            [MAX_RETAINED_REVIEWED_TURNS],
        )
        .map_err(|_| Error::storage())?;

        tx.commit().map_err(|_| Error::storage())?;
        Ok(())
    }
}

fn validate_commit_in_tx(tx: &Connection, mode: &MemoryCommitMode<'_>) -> Result<()> {
    match mode {
        MemoryCommitMode::Incremental(incoming) => {
            let tx_existing = load_all_memories(tx)?;
            let tx_merged = merge_memories(&tx_existing, incoming);
            if memory_char_count(&tx_merged) > MAX_LONG_TERM_MEMORY_CHARS {
                return Err(Error::retryable(
                    "memory_limit_exceeded",
                    "long-term memory exceeds character limit",
                ));
            }
            Ok(())
        }
        MemoryCommitMode::Replace(rewritten) => {
            let normalized = merge_memories(&[], rewritten);
            if normalized.is_empty() || memory_char_count(&normalized) > MAX_LONG_TERM_MEMORY_CHARS
            {
                return Err(Error::retryable(
                    "invalid_memory_rewrite",
                    "rewritten long-term memory violates character limit",
                ));
            }
            Ok(())
        }
    }
}
