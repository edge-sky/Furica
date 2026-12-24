//! Asynchronous long-term memory review and file-based skill extraction.
use super::*;
use crate::{
    configuration::application::items::secret_values,
    infrastructure::{skills, sqlite::MemoryCommitMode},
    memory::domain::{
        ExtractedMemoryItem, MAX_LONG_TERM_MEMORY_CHARS, REVIEW_INTERVAL_TURNS, SkillMetadata,
        memory_char_count, merge_memories, parse_review_response, parse_rewrite_response,
        split_memory_items, truncate_utf8,
    },
};
use furica_executor::{
    tasks::TaskResult,
    text_model::{FinishReason, ModelMessage, message_size},
};

impl Router {
    pub(super) async fn record_main_turn_and_maybe_review(
        self: &Arc<Self>,
        output: &output::AnswerOutput,
        cancelled: CancellationToken,
    ) {
        let Some(input_ids) = output.review_inputs() else {
            return;
        };
        let Some(&result_id) = output.result_message.get() else {
            return;
        };
        let Ok(pending) = self
            .database(move |store| store.record_completed_user_turn(&input_ids, result_id))
            .await
        else {
            return;
        };
        if pending >= REVIEW_INTERVAL_TURNS {
            self.trigger_coprocessing(CoprocessingKind::Memory, cancelled);
        }
    }

    pub(super) async fn run_memory_review(self: &Arc<Self>) -> Result<()> {
        let components = self.components.current();
        let secrets = secret_values(&components.config);
        let secrets_for_db = secrets.clone();
        let Some(batch) = self
            .database(move |store| store.load_review_batch(&secrets_for_db))
            .await?
        else {
            return Ok(());
        };
        if batch.turns.is_empty() {
            return Ok(());
        }

        // Load existing app-level skill metadata from files (never from SQLite).
        let data_dir = self.config_store.directory().to_owned();
        let existing_skills = tokio::task::spawn_blocking(move || {
            skills::list_bounded_app_skills_for_review(&data_dir)
        })
        .await
        .map_err(|_| Error::storage())?
        .unwrap_or_default();

        let instructions = self.router_prompt("memory_review").await?;
        let max_bytes = components.config.limits.max_context_bytes;
        let response_reserve = (max_bytes / 4).min(12 * 1024);
        let budget = max_bytes
            .saturating_sub(instructions.len())
            .saturating_sub(response_reserve);
        let Some((consumed_turn_ids, payload)) =
            build_review_payload(&batch, &existing_skills, budget)
        else {
            return Err(Error::new(
                "context_too_large",
                "memory review payload exceeds context budget",
            ));
        };

        let submission = self
            .submit_model_task(
                Purpose::MemoryReview,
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
                "memory_review_incomplete",
                "memory review did not complete cleanly",
            ));
        }
        let extraction = parse_review_response(&response.message.text(), &secrets)?;
        let merged = merge_memories(&batch.existing_memories, &extraction.memories);
        let merged_chars = memory_char_count(&merged);

        // Decide incremental vs single rewrite BEFORE touching any app skill files.
        let (replace, memories_to_commit) = if merged_chars <= MAX_LONG_TERM_MEMORY_CHARS {
            (false, extraction.memories)
        } else {
            let rewritten = self
                .request_memory_rewrite(
                    &batch.existing_memories,
                    &extraction.memories,
                    merged_chars,
                    &secrets,
                    max_bytes,
                )
                .await?;
            (true, rewritten)
        };

        // Pre-validate memory limit against current SQLite state before writing skill files.
        let check_memories = memories_to_commit.clone();
        self.database(move |store| {
            let mode = if replace {
                MemoryCommitMode::Replace(&check_memories)
            } else {
                MemoryCommitMode::Incremental(&check_memories)
            };
            store.validate_memory_commit(&mode)
        })
        .await?;

        // Persist auto-extracted skills atomically to <data_dir>/skills/<name>/SKILL.md.
        // Any write failure aborts before marking turns reviewed so retry is preserved.
        if !extraction.skills.is_empty() {
            let data_dir = self.config_store.directory().to_owned();
            let extracted_skills = extraction.skills;
            tokio::task::spawn_blocking(move || {
                skills::write_managed_skills(&data_dir, &extracted_skills)
            })
            .await
            .map_err(|_| Error::storage())??;
        }

        self.database(move |store| {
            let mode = if replace {
                MemoryCommitMode::Replace(&memories_to_commit)
            } else {
                MemoryCommitMode::Incremental(&memories_to_commit)
            };
            store.commit_memory_review(&consumed_turn_ids, mode)
        })
        .await
    }

    async fn request_memory_rewrite(
        self: &Arc<Self>,
        existing: &[ExtractedMemoryItem],
        incoming: &[ExtractedMemoryItem],
        current_chars: usize,
        secrets: &[String],
        max_bytes: usize,
    ) -> Result<Vec<ExtractedMemoryItem>> {
        let instructions = self.router_prompt("memory_rewrite").await?;
        let response_reserve = (max_bytes / 4).min(12 * 1024);
        let budget = max_bytes
            .saturating_sub(instructions.len())
            .saturating_sub(response_reserve);
        let (existing_prefs, existing_pitfalls) = split_memory_items(existing);
        let (new_prefs, new_pitfalls) = split_memory_items(incoming);
        let payload = ModelMessage::ExecutionContext(json!({
            "memory_rewrite": {
                "current_chars": current_chars,
                "max_chars": MAX_LONG_TERM_MEMORY_CHARS,
                "existing_memory": {
                    "style_preferences": existing_prefs,
                    "pitfalls": existing_pitfalls
                },
                "new_memory": {
                    "style_preferences": new_prefs,
                    "pitfalls": new_pitfalls
                }
            }
        }));
        if message_size(&payload) > budget {
            return Err(Error::new(
                "context_too_large",
                "memory rewrite payload exceeds context budget",
            ));
        }

        let submission = self
            .submit_model_task(
                Purpose::MemoryReview,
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
                "memory_rewrite_incomplete",
                "memory rewrite did not complete cleanly",
            ));
        }
        parse_rewrite_response(&response.message.text(), secrets)
    }
}

fn build_review_payload(
    batch: &crate::infrastructure::sqlite::ReviewBatch,
    existing_skills: &[SkillMetadata],
    budget: usize,
) -> Option<(Vec<i64>, ModelMessage)> {
    let mut turns = batch.turns.clone();
    let (existing_prefs, existing_pitfalls) = split_memory_items(&batch.existing_memories);
    let mut include_skills = true;
    let skills_json: Vec<Value> = existing_skills
        .iter()
        .map(|skill| {
            json!({
                "name": skill.name,
                "description": skill.description
            })
        })
        .collect();
    let build = |include_skills: bool, turns: &[crate::infrastructure::sqlite::ReviewTurn]| {
        let dialogue: Vec<Value> = turns
            .iter()
            .map(|turn| json!({ "user": turn.user, "assistant": turn.assistant }))
            .collect();
        let existing = if include_skills {
            json!({
                "style_preferences": existing_prefs,
                "pitfalls": existing_pitfalls,
                "skills": skills_json
            })
        } else {
            json!({
                "style_preferences": existing_prefs,
                "pitfalls": existing_pitfalls
            })
        };
        ModelMessage::ExecutionContext(json!({
            "memory_review": {
                "existing_memory": existing,
                "dialogue": dialogue
            }
        }))
    };

    loop {
        let candidate = build(include_skills, &turns);
        if message_size(&candidate) <= budget {
            let ids = turns.iter().map(|turn| turn.id).collect();
            return Some((ids, candidate));
        }
        // Drop from the tail so only the consumed chronological prefix is marked reviewed.
        if turns.len() > 1 {
            turns.pop();
            continue;
        }
        if include_skills && !skills_json.is_empty() {
            include_skills = false;
            continue;
        }
        // Shrink the single remaining turn proportionally so an oversized turn cannot stall review.
        let single = turns.first_mut()?;
        let max_len = single.user.len().max(single.assistant.len());
        if max_len <= 32 {
            return None;
        }
        let next_cap = max_len / 2;
        single.user = truncate_utf8(&single.user, next_cap);
        single.assistant = truncate_utf8(&single.assistant, next_cap);
    }
}
