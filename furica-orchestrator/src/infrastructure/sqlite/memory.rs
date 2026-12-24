//! Global message memory. The journal sequence preserves global admission order.
use super::{JournalStore, attention, connection, long_term};
use crate::{
    Error, Result,
    attention::domain::build_attention_ignored_context,
    memory::domain::build_main_memory_context,
    prompts::application::{local_timezone, user_input},
};
use furica_executor::{
    conversation::{Message, MessageCategory, MessageContent, TopicTags},
    text_model::{AssistantMessage, ModelContent, ModelMessage, message_size},
};
use rusqlite::{OptionalExtension, params};
use serde_json::json;
use std::collections::HashSet;
use uuid::Uuid;

const MAX_MAIN_OUTPUT_RESERVE_BYTES: usize = 12 * 1024;

fn read(db: &rusqlite::Connection, id: Uuid) -> Result<Message> {
    let document: String = db
        .query_row(
            "SELECT document FROM messages WHERE id=?1",
            [id.to_string()],
            |r| r.get(0),
        )
        .map_err(|_| Error::storage())?;
    serde_json::from_str(&document).map_err(|_| Error::storage())
}

fn content(message: &Message, zone: &jiff::tz::TimeZone) -> Result<ModelMessage> {
    match &message.content {
        MessageContent::Model(ModelMessage::User(text)) => {
            user_input(text, message.created_at_ms, zone).map(ModelMessage::User)
        }
        MessageContent::Model(ModelMessage::Assistant(a)) => {
            Ok(ModelMessage::Assistant(AssistantMessage {
                content: vec![ModelContent::Text(a.text())],
                continuation: None,
            }))
        }
        MessageContent::Model(m) => Ok(m.clone()),
        _ => Err(Error::storage()),
    }
}

pub(crate) struct LoadedMemory {
    pub target_category: MessageCategory,
    pub has_long_term: bool,
    pub deferred_pending_injections: Vec<Uuid>,
    pub messages: Vec<(Option<Uuid>, ModelMessage)>,
}

impl JournalStore {
    pub(crate) fn tags(&self, id: Uuid) -> Result<TopicTags> {
        Ok(read(&connection(&self.path, false)?, id)?.tags)
    }

    pub(crate) fn recent_user_tags(&self, target: Uuid, limit: usize) -> Result<TopicTags> {
        let db = connection(&self.path, false)?;
        let mut stmt = db
            .prepare(
                "SELECT json_extract(document,'$.tags') FROM messages
                 WHERE sequence < (SELECT sequence FROM messages WHERE id=?1)
                   AND json_extract(document,'$.category')='user_input'
                   AND json_extract(document,'$.state')='Complete'
                   AND json_array_length(document,'$.tags')>0
                   AND trim(json_extract(document,'$.content.Model.User'))!=''
                 ORDER BY sequence DESC LIMIT ?2",
            )
            .map_err(|_| Error::storage())?;
        let mut tags = TopicTags::new();
        let rows = stmt
            .query_map(params![target.to_string(), limit], |r| {
                r.get::<_, String>(0)
            })
            .map_err(|_| Error::storage())?;
        for row in rows {
            tags.extend(
                serde_json::from_str::<TopicTags>(&row.map_err(|_| Error::storage())?)
                    .map_err(|_| Error::storage())?,
            );
        }
        Ok(tags)
    }

    pub(crate) fn next_input(&self) -> Result<Option<Uuid>> {
        let id: Option<String> = connection(&self.path, false)?
            .query_row(
                "SELECT message_id FROM main_inputs WHERE state='waiting' ORDER BY rowid LIMIT 1",
                [],
                |r| r.get(0),
            )
            .optional()
            .map_err(|_| Error::storage())?;
        id.map(|s| Uuid::parse_str(&s).map_err(|_| Error::storage()))
            .transpose()
    }

    pub(crate) fn assign_input(&self, id: Uuid) -> Result<()> {
        let changed = connection(&self.path, false)?
            .execute(
                "UPDATE main_inputs SET state='assigned' WHERE message_id=?1 AND state='waiting'",
                [id.to_string()],
            )
            .map_err(|_| Error::storage())?;
        if changed != 1 {
            return Err(Error::conflict());
        }
        Ok(())
    }

    // Only one main can own assigned messages. Recover any steering it never consumed.
    pub(crate) fn release_inputs(&self) -> Result<()> {
        connection(&self.path, false)?
            .execute(
                "UPDATE main_inputs SET state='waiting' WHERE state='assigned'",
                [],
            )
            .map_err(|_| Error::storage())?;
        Ok(())
    }

    pub(crate) fn release_input(&self, id: Uuid) -> Result<()> {
        connection(&self.path, false)?
            .execute(
                "UPDATE main_inputs SET state='waiting' WHERE message_id=?1 AND state='assigned'",
                [id.to_string()],
            )
            .map_err(|_| Error::storage())?;
        Ok(())
    }

    pub(crate) fn load_memory(
        &self,
        target: Uuid,
        classify: bool,
        initial_main: bool,
        seen: &HashSet<Uuid>,
        limit: usize,
        bytes: usize,
    ) -> Result<LoadedMemory> {
        let mut db = connection(&self.path, false)?;
        let tx = db
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(|_| Error::storage())?;
        let message = read(&tx, target)?;
        let zone = local_timezone();
        let is_acp_question = matches!(
            &message.content,
            MessageContent::Model(ModelMessage::ExecutionContext(data))
                if data.get("acp_question").is_some()
        );
        let mut target_content = content(&message, &zone)?;
        if classify {
            target_content = ModelMessage::ExecutionContext(
                json!({"target":target_content,"category":message.category,"tags":message.tags}),
            );
        } else if message.category == MessageCategory::Event
            && let ModelMessage::ExecutionContext(data) = &mut target_content
            && data.is_object()
            && data.get("acp_question").is_none()
        {
            data["instruction"] = json!(crate::prompts::application::DIRECT_RESULT);
        }
        let Some(mut remaining) = bytes
            .checked_sub(message_size(&target_content))
            .filter(|_| limit > 0)
        else {
            if !classify {
                tx.execute(
                    "UPDATE main_inputs SET state='failed' WHERE message_id=?1 AND state='assigned'",
                    [target.to_string()],
                )
                .map_err(|_| Error::storage())?;
                tx.commit().map_err(|_| Error::storage())?;
            }
            return Err(Error::new(
                "context_too_large",
                "input exceeds task context limit",
            ));
        };

        let max_context_before_target = limit.saturating_sub(1);
        let mut pending_injection_ids = Vec::new();
        let mut pending_injection_messages = Vec::new();
        if !classify && initial_main && max_context_before_target > 0 {
            for event in attention::load_pending_ignore_events(&tx)? {
                if pending_injection_messages.len() >= max_context_before_target {
                    break;
                }
                let msg = ModelMessage::ExecutionContext(build_attention_ignored_context(&event));
                let size = message_size(&msg);
                if size <= remaining {
                    remaining -= size;
                    pending_injection_ids.push(event.event_id);
                    pending_injection_messages.push(msg);
                } else {
                    // Stop on first event that exceeds budget so operation order is preserved.
                    break;
                }
            }
        }
        if !classify {
            // Reserve output headroom before optional history and long-term memory.
            let output_reserve = (bytes / 4).min(MAX_MAIN_OUTPUT_RESERVE_BYTES);
            remaining = remaining.saturating_sub(output_reserve);
        }

        let tags = serde_json::to_string(&message.tags).map_err(|_| Error::storage())?;
        let sql = if classify {
            "SELECT m.document,m.sequence FROM messages m WHERE m.sequence < (SELECT sequence FROM messages WHERE id=?1)
             AND json_type(m.document,'$.content.Model.ExecutionContext.acp_question') IS NULL
             AND json_extract(m.document,'$.state')='Complete'
             AND (json_extract(m.document,'$.category') IN ('user_input','execution_result')
                OR (json_extract(m.document,'$.category')='event' AND
                  (json_extract(m.document,'$.route') IN ('main','direct','output')
                   OR (json_extract(m.document,'$.route')='wait' AND EXISTS
                     (SELECT 1 FROM main_inputs WHERE message_id=m.id AND state='consumed')))))
             AND NOT EXISTS (SELECT 1 FROM json_each(m.document,'$.content.Model.Assistant.content') p WHERE json_type(p.value,'$.ToolCall') IS NOT NULL)
             ORDER BY m.sequence DESC LIMIT 10"
        } else {
            // A wait result has no queue entry. Its first successful injection creates
            // a consumed receipt, making it ordinary recallable history from then on.
            "WITH recent(id) AS (
               SELECT m.id FROM messages m LEFT JOIN main_inputs i ON i.message_id=m.id
               WHERE m.sequence < ?4 AND json_extract(m.document,'$.state')='Complete'
                 AND json_type(m.document,'$.content.Model') IS NOT NULL
                 AND json_type(m.document,'$.content.Model.ExecutionContext.acp_question') IS NULL
                 AND (json_extract(m.document,'$.category')='execution_result' OR i.state='consumed' OR json_extract(m.document,'$.route')='output')
                 AND NOT EXISTS (SELECT 1 FROM json_each(m.document,'$.content.Model.Assistant.content') p WHERE json_type(p.value,'$.ToolCall') IS NOT NULL)
               ORDER BY m.sequence DESC LIMIT 10
             )
             SELECT m.document,m.sequence,
               (json_extract(m.document,'$.route') IS 'wait' AND i.message_id IS NULL) AS pending
             FROM messages m
             LEFT JOIN main_inputs i ON i.message_id=m.id
             LEFT JOIN recent r ON r.id=m.id
             WHERE m.id!=?1 AND json_extract(m.document,'$.state')='Complete'
               AND json_type(m.document,'$.content.Model') IS NOT NULL
               AND json_type(m.document,'$.content.Model.ExecutionContext.acp_question') IS NULL
               AND NOT EXISTS (SELECT 1 FROM json_each(m.document,'$.content.Model.Assistant.content') p WHERE json_type(p.value,'$.ToolCall') IS NOT NULL)
               AND (r.id IS NOT NULL OR (
                 (json_extract(m.document,'$.category')='execution_result' OR i.state='consumed' OR json_extract(m.document,'$.route')='output'
                  OR (pending AND ?3 AND m.sequence < ?4))
                 AND EXISTS (SELECT 1 FROM json_each(m.document,'$.tags') t JOIN json_each(?2) q ON t.value=q.value)))
             ORDER BY pending DESC, (r.id IS NOT NULL) DESC,
               CASE WHEN r.id IS NOT NULL THEN 0
                 ELSE (SELECT count(*) FROM json_each(m.document,'$.tags') t JOIN json_each(?2) q ON t.value=q.value) END DESC,
               m.sequence DESC"
        };
        let mut selected = Vec::new();
        let mut injected = Vec::new();
        {
            let mut stmt = tx.prepare(sql).map_err(|_| Error::storage())?;
            let mut rows = if classify {
                stmt.query([target.to_string()])
            } else {
                stmt.query(params![
                    target.to_string(),
                    tags,
                    message.category == MessageCategory::UserInput,
                    message.sequence
                ])
            }
            .map_err(|_| Error::storage())?;
            let max_history = if classify {
                10usize.min(max_context_before_target)
            } else {
                max_context_before_target.saturating_sub(pending_injection_messages.len())
            };
            while selected.len() < max_history {
                let Some(row) = rows.next().map_err(|_| Error::storage())? else {
                    break;
                };
                let old: Message =
                    serde_json::from_str(&row.get::<_, String>(0).map_err(|_| Error::storage())?)
                        .map_err(|_| Error::storage())?;
                if seen.contains(&old.id)
                    || matches!(&old.content, MessageContent::Model(ModelMessage::Assistant(a)) if a.tool_calls().next().is_some())
                {
                    continue;
                }
                let Ok(m) = content(&old, &zone) else {
                    continue;
                };
                let m = if classify {
                    ModelMessage::ExecutionContext(json!({"history":m,"tags":old.tags}))
                } else {
                    m
                };
                let size = message_size(&m);
                if size <= remaining {
                    remaining -= size;
                    let order: i64 = row.get(1).map_err(|_| Error::storage())?;
                    if !classify && row.get::<_, bool>(2).map_err(|_| Error::storage())? {
                        injected.push(old.id);
                    }
                    selected.push((order, old.id, m));
                }
            }
        }
        selected.sort_by_key(|r| r.0);
        let mut messages: Vec<(Option<Uuid>, ModelMessage)> = selected
            .into_iter()
            .map(|(_, id, m)| (Some(id), m))
            .collect();
        let mut has_long_term = false;
        // Long-term memory uses only remaining budget after the current input, pending ignore events,
        // output headroom, and recalled history.
        if !classify
            && initial_main
            && messages.len() + pending_injection_messages.len() < max_context_before_target
            && remaining > 0
            && let Ok((preferences, pitfalls)) = long_term::load_injected_memories(&tx)
            && let Some(memory_json) = build_main_memory_context(&preferences, &pitfalls, remaining)
        {
            let memory_message = ModelMessage::ExecutionContext(memory_json);
            if message_size(&memory_message) <= remaining {
                messages.insert(0, (None, memory_message));
                has_long_term = true;
            }
        }
        for msg in pending_injection_messages {
            messages.push((None, msg));
        }
        messages.push((Some(target), target_content));
        let deferred_pending_injections = if !classify {
            for id in injected {
                tx.execute(
                    "INSERT INTO main_inputs(message_id,state) VALUES(?1,'consumed')",
                    [id.to_string()],
                )
                .map_err(|_| Error::storage())?;
            }
            let deferred = if is_acp_question {
                pending_injection_ids
            } else {
                attention::mark_pending_injections_consumed(&tx, &pending_injection_ids)?;
                Vec::new()
            };
            tx.execute(
                "UPDATE main_inputs SET state='consumed' WHERE message_id=?1 AND state='assigned'",
                [target.to_string()],
            )
            .map_err(|_| Error::storage())?;
            deferred
        } else {
            Vec::new()
        };
        tx.commit().map_err(|_| Error::storage())?;
        Ok(LoadedMemory {
            target_category: message.category,
            has_long_term,
            deferred_pending_injections,
            messages,
        })
    }
}

#[cfg(test)]
mod tests;
