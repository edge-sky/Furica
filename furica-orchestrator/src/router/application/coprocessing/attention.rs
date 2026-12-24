//! Asynchronous attention item maintenance and user-facing query/ignore operations.
use super::*;
use crate::{
    attention::domain::{format_attention_items, parse_attention_response},
    configuration::application::items::secret_values,
    infrastructure::sqlite::{AttentionBatch, AttentionDialogueEntry},
    memory::domain::truncate_utf8,
};
use furica_executor::{
    tasks::TaskResult,
    text_model::{FinishReason, ModelMessage, message_size},
};
use std::collections::HashSet;

impl Router {
    pub async fn attention_items(&self) -> Result<Value> {
        let items = self
            .database(|store| store.list_active_attention_items())
            .await?;
        Ok(format_attention_items(&items))
    }

    pub async fn ignore_attention(&self, id: Uuid) -> Result<()> {
        self.accepting()?;
        let changed = self
            .database(move |store| store.ignore_attention_item(id))
            .await?;
        if changed {
            self.emit(json!({"kind": "attention_changed"}));
        }
        Ok(())
    }

    pub(super) async fn run_attention_maintenance(self: &Arc<Self>) -> Result<()> {
        if !self.is_idle_for_attention().await {
            return Ok(());
        }
        let components = self.components.current();
        let secrets = secret_values(&components.config);
        let secrets_for_db = secrets.clone();
        let Some(batch) = self
            .database(move |store| store.load_attention_batch(&secrets_for_db))
            .await?
        else {
            return Ok(());
        };
        if batch.dialogue.is_empty() {
            return Ok(());
        }

        let snapshot_active_ids: HashSet<Uuid> =
            batch.active_items.iter().map(|item| item.id).collect();
        let instructions = self.router_prompt("attention_maintenance").await?;
        let max_bytes = components.config.limits.max_context_bytes;
        let response_reserve = (max_bytes / 4).min(12 * 1024);
        let budget = max_bytes
            .saturating_sub(instructions.len())
            .saturating_sub(response_reserve);
        let Some((consumed_max_sequence, payload)) = build_attention_payload(&batch, budget) else {
            return Err(Error::new(
                "context_too_large",
                "attention maintenance payload exceeds context budget",
            ));
        };

        let submission = self
            .submit_model_task(
                Purpose::AttentionMaintenance,
                vec![payload],
                Some(instructions),
                None,
                None,
            )
            .await?;
        let TaskResult::Model(response) = self.wait_routed_task(submission).await? else {
            return Err(Error::conflict());
        };
        if response.finish_reason != FinishReason::Complete {
            return Err(Error::retryable(
                "attention_maintenance_incomplete",
                "attention maintenance did not complete cleanly",
            ));
        }

        let patch =
            parse_attention_response(&response.message.text(), &snapshot_active_ids, &secrets)?;
        let changed = self
            .database(move |store| store.commit_attention_update(consumed_max_sequence, &patch))
            .await?;
        if changed {
            self.emit(json!({"kind": "attention_changed"}));
        }
        Ok(())
    }
}

fn build_attention_payload(batch: &AttentionBatch, budget: usize) -> Option<(i64, ModelMessage)> {
    let mut dialogue: Vec<AttentionDialogueEntry> = batch.dialogue.clone();
    let active_json: Vec<Value> = batch
        .active_items
        .iter()
        .map(|item| {
            json!({
                "id": item.id,
                "title": item.title,
                "progress": item.progress
            })
        })
        .collect();
    let mut ignored_json: Vec<Value> = batch
        .ignored_items
        .iter()
        .map(|(id, title)| {
            json!({
                "id": id,
                "title": title
            })
        })
        .collect();

    let build = |entries: &[AttentionDialogueEntry], ignored: &[Value]| {
        let messages: Vec<Value> = entries
            .iter()
            .map(|entry| json!({ "role": entry.role, "text": entry.text }))
            .collect();
        ModelMessage::ExecutionContext(json!({
            "attention_maintenance": {
                "active_items": active_json,
                "ignored_items": ignored,
                "dialogue": messages
            }
        }))
    };

    loop {
        let candidate = build(&dialogue, &ignored_json);
        if message_size(&candidate) <= budget {
            let max_sequence = dialogue.last()?.sequence;
            return Some((max_sequence, candidate));
        }
        // Drop from the tail so only the consumed chronological prefix advances the cursor.
        if dialogue.len() > 1 {
            dialogue.pop();
            continue;
        }
        if !ignored_json.is_empty() {
            ignored_json.pop();
            continue;
        }
        // Shrink the single remaining entry proportionally so one oversized message cannot stall progress.
        let single = dialogue.first_mut()?;
        if single.text.len() <= 32 {
            return None;
        }
        let next_cap = single.text.len() / 2;
        single.text = truncate_utf8(&single.text, next_cap);
    }
}
