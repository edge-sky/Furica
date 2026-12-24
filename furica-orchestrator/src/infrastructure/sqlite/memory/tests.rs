use super::*;
use furica_executor::{
    conversation::{MessageRole, MessageRoute, MessageSource, MessageState},
    text_model::ToolCall,
};
use rusqlite::Connection;
use std::path::Path;

fn test_store(dir: &Path) -> (JournalStore, Connection) {
    let path = dir.join("memory.sqlite3");
    let db = connection(&path, true).unwrap();
    super::super::journal::create_tables(&db).unwrap();
    let store = JournalStore::new(&path, 64 * 1024 * 1024);
    store.initialize_routing().unwrap();
    (store, db)
}

struct Seed<'a> {
    seq: u64,
    category: MessageCategory,
    route: Option<MessageRoute>,
    tags: &'a [&'a str],
    role: MessageRole,
    content: MessageContent,
    state: MessageState,
    queue_state: Option<&'a str>,
}

fn seed(db: &Connection, item: Seed<'_>) -> Uuid {
    let id = Uuid::new_v4();
    let msg = Message {
        category: item.category,
        route: item.route,
        tags: item.tags.iter().map(|s| (*s).to_owned()).collect(),
        id,
        source_message_id: None,
        sequence: item.seq,
        role: item.role,
        source: match item.role {
            MessageRole::User => MessageSource::UserText,
            MessageRole::Assistant => MessageSource::Model {
                source: "test".into(),
            },
            MessageRole::Tool => MessageSource::Tool { name: None },
            MessageRole::System => MessageSource::System,
        },
        content: item.content,
        state: item.state,
        created_at_ms: 1_700_000_000_000 + item.seq * 1000,
        updated_at_ms: 1_700_000_000_000 + item.seq * 1000,
    };
    db.execute(
        "INSERT INTO messages(id, sequence, document) VALUES(?1, ?2, ?3)",
        params![
            id.to_string(),
            item.seq,
            serde_json::to_string(&msg).unwrap()
        ],
    )
    .unwrap();
    if let Some(qstate) = item.queue_state {
        db.execute(
            "INSERT INTO main_inputs(message_id, state) VALUES(?1, ?2)",
            params![id.to_string(), qstate],
        )
        .unwrap();
    }
    id
}

fn user(db: &Connection, seq: u64, tags: &[&str], text: &str, queue_state: &str) -> Uuid {
    seed(
        db,
        Seed {
            seq,
            category: MessageCategory::UserInput,
            route: Some(MessageRoute::Direct),
            tags,
            role: MessageRole::User,
            content: MessageContent::Model(ModelMessage::User(text.into())),
            state: MessageState::Complete,
            queue_state: Some(queue_state),
        },
    )
}

fn reply(db: &Connection, seq: u64, tags: &[&str], text: &str) -> Uuid {
    seed(
        db,
        Seed {
            seq,
            category: MessageCategory::ExecutionResult,
            route: None,
            tags,
            role: MessageRole::Assistant,
            content: MessageContent::Model(ModelMessage::Assistant(AssistantMessage {
                content: vec![ModelContent::Text(text.into())],
                continuation: None,
            })),
            state: MessageState::Complete,
            queue_state: None,
        },
    )
}

fn event(
    db: &Connection,
    seq: u64,
    route: MessageRoute,
    tags: &[&str],
    payload: serde_json::Value,
    queue_state: Option<&str>,
) -> Uuid {
    seed(
        db,
        Seed {
            seq,
            category: MessageCategory::Event,
            route: Some(route),
            tags,
            role: MessageRole::System,
            content: MessageContent::Model(ModelMessage::ExecutionContext(payload)),
            state: MessageState::Complete,
            queue_state,
        },
    )
}

fn ids_of(loaded: &LoadedMemory) -> Vec<Uuid> {
    loaded.messages.iter().filter_map(|(id, _)| *id).collect()
}

#[test]
fn recent_ten_unions_earlier_tag_matches_and_deduplicates_chronologically() {
    let dir = tempfile::tempdir().unwrap();
    let (store, db) = test_store(dir.path());

    let m1 = user(&db, 1, &["alpha"], "m1-early-match", "consumed");
    let _m2 = reply(&db, 2, &["other"], "m2-old-miss");
    let m3 = reply(&db, 3, &["alpha"], "m3-early-match");
    let _m4 = user(&db, 4, &["other"], "m4-11th-miss", "consumed");

    let m5 = user(&db, 5, &["beta"], "m5", "consumed");
    let m6 = reply(&db, 6, &["gamma"], "m6");
    let m7 = user(&db, 7, &["alpha", "beta"], "m7-overlap", "consumed");
    let m8 = reply(&db, 8, &["delta"], "m8");
    let m9 = event(
        &db,
        9,
        MessageRoute::Direct,
        &["epsilon"],
        json!({"e": 9}),
        None,
    );
    db.execute(
        "UPDATE messages SET document = json_set(document, '$.route', 'output') WHERE id = ?1",
        [m9.to_string()],
    )
    .unwrap();
    let m10 = reply(&db, 10, &["zeta"], "m10");
    let m11 = user(&db, 11, &["eta"], "m11", "consumed");
    let m12 = reply(&db, 12, &["alpha"], "m12-overlap");
    let m13 = user(&db, 13, &["theta"], "m13", "consumed");
    let m14 = reply(&db, 14, &["iota"], "m14");
    let target = user(&db, 15, &["alpha"], "target", "assigned");

    let loaded = store
        .load_memory(target, false, true, &HashSet::new(), 50, 1024 * 1024)
        .unwrap();
    assert_eq!(
        ids_of(&loaded),
        vec![m1, m3, m5, m6, m7, m8, m9, m10, m11, m12, m13, m14, target]
    );
}

#[test]
fn ineligible_messages_do_not_consume_recent_ten_slots() {
    let dir = tempfile::tempdir().unwrap();
    let (store, db) = test_store(dir.path());

    let mut seq = 1u64;
    let mut eligible = Vec::new();
    let assistant = |text: &str| {
        MessageContent::Model(ModelMessage::Assistant(AssistantMessage {
            content: vec![ModelContent::Text(text.into())],
            continuation: None,
        }))
    };

    for idx in 0..11 {
        eligible.push(if idx % 2 == 0 {
            user(&db, seq, &["other"], &format!("e{idx}"), "consumed")
        } else {
            reply(&db, seq, &["other"], &format!("e{idx}"))
        });
        seq += 1;

        match idx {
            1 => {
                seed(
                    &db,
                    Seed {
                        seq,
                        category: MessageCategory::ExecutionResult,
                        route: None,
                        tags: &["other"],
                        role: MessageRole::Assistant,
                        content: assistant("streaming"),
                        state: MessageState::Streaming,
                        queue_state: None,
                    },
                );
            }
            2 => {
                seed(
                    &db,
                    Seed {
                        seq,
                        category: MessageCategory::ExecutionResult,
                        route: None,
                        tags: &["other"],
                        role: MessageRole::Assistant,
                        content: assistant("interrupted"),
                        state: MessageState::Interrupted,
                        queue_state: None,
                    },
                );
            }
            3 => {
                seed(
                    &db,
                    Seed {
                        seq,
                        category: MessageCategory::ExecutionResult,
                        route: None,
                        tags: &["other"],
                        role: MessageRole::Assistant,
                        content: MessageContent::Model(ModelMessage::Assistant(AssistantMessage {
                            content: vec![ModelContent::ToolCall(ToolCall {
                                call_id: "c1".into(),
                                name: "list_directory".into(),
                                arguments: json!({"path": "."}),
                            })],
                            continuation: None,
                        })),
                        state: MessageState::Complete,
                        queue_state: None,
                    },
                );
            }
            4 => {
                event(
                    &db,
                    seq,
                    MessageRoute::Direct,
                    &["other"],
                    json!({"acp_question": {"id": "q1"}}),
                    Some("consumed"),
                );
            }
            5 => {
                event(
                    &db,
                    seq,
                    MessageRoute::Ignore,
                    &["other"],
                    json!({"ignored": true}),
                    None,
                );
            }
            6 => {
                event(
                    &db,
                    seq,
                    MessageRoute::Wait,
                    &["other"],
                    json!({"wait": true}),
                    None,
                );
            }
            7 => {
                user(&db, seq, &["other"], "waiting", "waiting");
            }
            8 => {
                user(&db, seq, &["other"], "failed", "failed");
            }
            9 => {
                seed(
                    &db,
                    Seed {
                        seq,
                        category: MessageCategory::ExecutionResult,
                        route: None,
                        tags: &["other"],
                        role: MessageRole::System,
                        content: MessageContent::System("sys".into()),
                        state: MessageState::Complete,
                        queue_state: None,
                    },
                );
            }
            10 => {
                seed(
                    &db,
                    Seed {
                        seq,
                        category: MessageCategory::Record,
                        route: None,
                        tags: &["other"],
                        role: MessageRole::Assistant,
                        content: assistant("record"),
                        state: MessageState::Complete,
                        queue_state: None,
                    },
                );
                seq += 1;
                seed(
                    &db,
                    Seed {
                        seq,
                        category: MessageCategory::ExecutionResult,
                        route: None,
                        tags: &["other"],
                        role: MessageRole::Tool,
                        content: MessageContent::ToolResult(Uuid::new_v4()),
                        state: MessageState::Complete,
                        queue_state: None,
                    },
                );
            }
            _ => continue,
        }
        seq += 1;
    }

    let target = user(&db, seq, &["target-only"], "target", "assigned");
    let loaded = store
        .load_memory(target, false, true, &HashSet::new(), 50, 1024 * 1024)
        .unwrap();
    let mut expected = eligible[1..].to_vec();
    expected.push(target);
    assert_eq!(ids_of(&loaded), expected);
}

#[test]
fn budgets_prioritize_recent_history_and_reserve_output_headroom() {
    let dir = tempfile::tempdir().unwrap();
    let (store, db) = test_store(dir.path());

    let old_match = reply(&db, 1, &["alpha"], &"A".repeat(100));
    let recent: Vec<Uuid> = (0..10u64)
        .map(|i| reply(&db, 2 + i, &["other"], &"R".repeat(100)))
        .collect();
    let target = user(&db, 12, &["alpha"], "target", "assigned");
    let target_size =
        message_size(&content(&read(&db, target).unwrap(), &local_timezone()).unwrap());

    // Exact target size still succeeds (output reserve must not reject target input).
    let bare = store
        .load_memory(target, false, true, &HashSet::new(), 50, target_size)
        .unwrap();
    assert_eq!(ids_of(&bare), vec![target]);

    // Count budget (limit=6 => 5 history + target): keeps newest 5 recent, drops old_match.
    db.execute(
        "UPDATE main_inputs SET state = 'assigned' WHERE message_id = ?1",
        [target.to_string()],
    )
    .unwrap();
    let tight_count = store
        .load_memory(target, false, true, &HashSet::new(), 6, 1024 * 1024)
        .unwrap();
    assert_eq!(
        ids_of(&tight_count),
        vec![
            recent[5], recent[6], recent[7], recent[8], recent[9], target
        ]
    );

    // Byte budget with 25% output reserve: budget=target_size+440 => reserve=(target_size+440)/4,
    // leaving headroom for replies while fitting newest 3 recent (300B) and dropping old_match.
    let bytes = target_size + 440;
    let reserve = (bytes / 4).min(MAX_MAIN_OUTPUT_RESERVE_BYTES);
    assert!(bytes - target_size - reserve >= 300 && bytes - target_size - reserve < 400);
    let tight_bytes = store
        .load_memory(target, false, true, &HashSet::new(), 50, bytes)
        .unwrap();
    assert_eq!(
        ids_of(&tight_bytes),
        vec![recent[7], recent[8], recent[9], target]
    );

    // Generous budget loads all 10 recent plus earlier tag match in chronological order.
    let full = store
        .load_memory(target, false, true, &HashSet::new(), 12, 1024 * 1024)
        .unwrap();
    let mut expected = vec![old_match];
    expected.extend_from_slice(&recent);
    expected.push(target);
    assert_eq!(ids_of(&full), expected);
}

#[test]
fn pending_events_preserve_priority_and_user_input_only_wait() {
    let dir = tempfile::tempdir().unwrap();
    let (store, db) = test_store(dir.path());

    let wait_match = event(
        &db,
        1,
        MessageRoute::Wait,
        &["alpha"],
        json!({"w": "a"}),
        None,
    );
    let wait_other = event(
        &db,
        2,
        MessageRoute::Wait,
        &["other"],
        json!({"w": "o"}),
        None,
    );
    let r1 = reply(&db, 3, &["beta"], "r1");
    let r2 = reply(&db, 4, &["beta"], "r2");

    db.execute(
        "INSERT INTO long_term_memories(kind, normalized_key, content, updated_at_ms)
         VALUES('style_preference', 'concise', 'be concise', 100)",
        [],
    )
    .unwrap();
    let ignore_event_id = Uuid::new_v4();
    db.execute(
        "INSERT INTO attention_ignore_events(event_id, attention_id, title, created_at_ms)
         VALUES(?1, ?2, 'ignored', 100)",
        params![ignore_event_id.to_string(), Uuid::new_v4().to_string()],
    )
    .unwrap();
    db.execute(
        "INSERT INTO main_inputs(message_id, state) VALUES(?1, 'pending_injection')",
        [ignore_event_id.to_string()],
    )
    .unwrap();

    let is_consumed = |id: Uuid| -> bool {
        db.query_row(
            "SELECT count(*) FROM main_inputs WHERE message_id = ?1 AND state = 'consumed'",
            [id.to_string()],
            |r| r.get::<_, i64>(0),
        )
        .unwrap()
            == 1
    };

    // Event target with matching tag and non-matching UserInput must not consume pending waits.
    let ev = event(
        &db,
        5,
        MessageRoute::Direct,
        &["alpha"],
        json!({"e": 1}),
        Some("assigned"),
    );
    let loaded_ev = store
        .load_memory(ev, false, false, &HashSet::new(), 20, 1024 * 1024)
        .unwrap();
    assert!(!ids_of(&loaded_ev).contains(&wait_match));
    assert!(!is_consumed(wait_match));

    let miss = user(&db, 6, &["gamma"], "unrelated", "assigned");
    let loaded_miss = store
        .load_memory(miss, false, false, &HashSet::new(), 20, 1024 * 1024)
        .unwrap();
    assert!(!ids_of(&loaded_miss).contains(&wait_match));
    assert!(!ids_of(&loaded_miss).contains(&wait_other));
    assert!(!is_consumed(wait_match));

    // Matching UserInput with limit=4: pending_injection + pending wait + newest recent + target.
    let hit = user(&db, 7, &["alpha"], "matching", "assigned");
    let loaded_hit = store
        .load_memory(hit, false, true, &HashSet::new(), 4, 1024 * 1024)
        .unwrap();
    assert!(!loaded_hit.has_long_term);
    assert_eq!(ids_of(&loaded_hit), vec![wait_match, miss, hit]);
    assert!(matches!(
        &loaded_hit.messages[2],
        (None, ModelMessage::ExecutionContext(v)) if v.get("attention_ignored").is_some()
    ));
    assert!(is_consumed(wait_match) && !is_consumed(wait_other) && is_consumed(ignore_event_id));

    // Follow-up recalls consumed wait_match once as ordinary history and loads long-term memory.
    let next = user(&db, 8, &["alpha"], "followup", "assigned");
    let loaded_next = store
        .load_memory(next, false, true, &HashSet::new(), 20, 1024 * 1024)
        .unwrap();
    assert!(loaded_next.has_long_term);
    assert_eq!(
        ids_of(&loaded_next),
        vec![wait_match, r1, r2, ev, miss, hit, next]
    );
}

#[test]
fn seen_dedup_does_not_slide_recent_window_and_classify_unchanged() {
    let dir = tempfile::tempdir().unwrap();
    let (store, db) = test_store(dir.path());

    let m1 = reply(&db, 1, &["alpha"], "m1-tag-match");
    for seq in 2..=5u64 {
        reply(&db, seq, &["other"], &format!("m{seq}"));
    }
    let recent: Vec<Uuid> = (6..=15u64)
        .map(|seq| reply(&db, seq, &["other"], &format!("m{seq}")))
        .collect();

    let first = user(&db, 16, &["beta"], "initial", "assigned");
    let initial = store
        .load_memory(first, false, true, &HashSet::new(), 50, 1024 * 1024)
        .unwrap();
    let mut seen: HashSet<Uuid> = ids_of(&initial).into_iter().collect();
    let mut expected = recent.clone();
    expected.push(first);
    assert_eq!(ids_of(&initial), expected);

    // Steering with same tag must not slide back into seqs 2..=5.
    let steer_beta = user(&db, 17, &["beta"], "steer-beta", "assigned");
    let loaded_beta = store
        .load_memory(steer_beta, false, false, &seen, 50, 1024 * 1024)
        .unwrap();
    assert_eq!(ids_of(&loaded_beta), vec![steer_beta]);
    seen.insert(steer_beta);

    // Steering with tag alpha still recalls unseen earlier tag match m1 without sliding window.
    let steer_alpha = user(&db, 18, &["alpha"], "steer-alpha", "assigned");
    let loaded_alpha = store
        .load_memory(steer_alpha, false, false, &seen, 50, 1024 * 1024)
        .unwrap();
    assert_eq!(ids_of(&loaded_alpha), vec![m1, steer_alpha]);

    // Classify mode remains unchanged: 10 messages before target, wrapped, no queue mutation.
    let wait_ev = event(
        &db,
        19,
        MessageRoute::Wait,
        &["alpha"],
        json!({"w": 1}),
        None,
    );
    let classify_target = user(&db, 20, &["alpha"], "classify", "assigned");
    let classified = store
        .load_memory(
            classify_target,
            true,
            false,
            &HashSet::new(),
            50,
            1024 * 1024,
        )
        .unwrap();
    assert!(!classified.has_long_term);
    assert_eq!(classified.messages.len(), 11);
    assert!(!ids_of(&classified).contains(&wait_ev));
    assert!(classified.messages[..10].iter().all(|(_, m)| {
        matches!(m, ModelMessage::ExecutionContext(v) if v.get("history").is_some())
    }));
    let state: String = db
        .query_row(
            "SELECT state FROM main_inputs WHERE message_id = ?1",
            [classify_target.to_string()],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(state, "assigned");
}
