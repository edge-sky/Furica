use super::super::{SpeechConfig, SttConfig, VadSettings};
use super::*;
use std::path::PathBuf;

fn edit(
    config: &mut OrchestratorConfig,
    items: &[Item],
    key: &str,
    value: &Value,
) -> Result<Value> {
    let live = config.clone();
    assign(config, &live, items, key, value)
}

#[test]
fn static_whitelist_hides_existing_models_that_are_not_allowed() {
    let items = crate::infrastructure::config_items::parse(
        "[[item]]\nkey='reply_model'\ndescription='回复模型'\nedit='select'\noptions=[{provider='test',model='fast'},{provider='test',model='extra'},{provider='test',model='gone'}]\n[[item]]\nkey='route_model'\ndescription='分流'\nedit='select'\noptions_from='models'\n[[item]]\nkey='theme'\ndescription='主题'\nedit='text'\n",
    )
    .unwrap();
    let mut config = sample(&["test", "fast", "extra"]);
    let listed = list(&config, &config, &items).unwrap();
    let reply = &listed["items"][0];
    assert_eq!(reply["key"], "reply_model");
    assert!(reply.get("options").is_none());
    assert!(reply.get("options_from").is_none());
    assert_eq!(reply["whitelist"], true);
    assert_eq!(reply["input"]["provider"]["type"], "string");
    assert!(!listed.to_string().contains("super-secret-key"));
    let read_reply = read(&config, &config, &items, "reply_model", None).unwrap();
    assert_eq!(
        read_reply["options"],
        json!([
            {"provider":"test","model":"fast"},
            {"provider":"test","model":"extra"}
        ])
    );
    assert!(edit(&mut config, &items, "theme", &json!("浅色")).is_err());
    assert!(
        edit(
            &mut config,
            &items,
            "reply_model",
            &json!({"provider":"test","model":"test"})
        )
        .is_err()
    );
    let saved = edit(
        &mut config,
        &items,
        "reply_model",
        &json!({"provider":"test","model":"fast"}),
    )
    .unwrap();
    assert_eq!(saved["value"]["model"], "fast");
    config.models.providers[0]
        .models
        .retain(|model| model.id != "fast");
    let read_reply = read(&config, &config, &items, "reply_model", None).unwrap();
    assert_eq!(
        read_reply["options"],
        json!([{"provider":"test","model":"extra"}])
    );
    assert!(
        edit(
            &mut config,
            &items,
            "reply_model",
            &json!({"provider":"test","model":"fast"})
        )
        .is_err()
    );
}

#[test]
fn static_whitelist_rejects_null_that_falls_outside_the_allowed_models() {
    let items = crate::infrastructure::config_items::parse(
        "[[item]]\nkey='reply_model'\ndescription='回复'\nedit='select'\noptions=[{provider='test',model='fast'},{provider='test',model='extra'}]\n[[item]]\nkey='default_model'\ndescription='默认'\nedit='select'\noptions=[{provider='test',model='fast'}]\n",
    )
    .unwrap();
    let mut config = sample(&["fast", "extra"]);
    config.models.overrides.insert(
        "reply".into(),
        ModelReference {
            provider: "test".into(),
            model: "fast".into(),
        },
    );
    let before = serde_json::to_value(&config).unwrap();
    assert!(edit(&mut config, &items, "reply_model", &Value::Null).is_err());
    assert_eq!(serde_json::to_value(&config).unwrap(), before);
    config.models.default = Some(ModelReference {
        provider: "test".into(),
        model: "fast".into(),
    });
    edit(&mut config, &items, "reply_model", &Value::Null).unwrap();
    assert!(!config.models.overrides.contains_key("reply"));
    assert!(edit(&mut config, &items, "default_model", &Value::Null).is_err());
    assert!(config.models.default.is_some());
}

#[test]
fn uneditable_rules_stay_unlisted() {
    let items = crate::infrastructure::config_items::parse(
        "[[item]]\nkey='reply_model'\ndescription='回复'\nedit='text'\nmax_length=8\n",
    )
    .unwrap();
    let mut config = sample(&["test"]);
    assert!(
        list(&config, &config, &items).unwrap()["items"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    assert!(edit(&mut config, &items, "reply_model", &json!("fast")).is_err());
}

#[test]
fn text_number_and_boolean_rules_reject_values_outside_their_bounds() {
    let models = sample(&["test"]).models;
    assert!(
        checked_value(
            &Rule::Text {
                max_length: Some(2)
            },
            &models,
            &json!("abc")
        )
        .is_err()
    );
    assert_eq!(
        checked_value(
            &Rule::Text {
                max_length: Some(4)
            },
            &models,
            &json!("备注")
        )
        .unwrap(),
        json!("备注")
    );
    assert!(
        checked_value(
            &Rule::Number {
                minimum: Some(1),
                maximum: Some(3)
            },
            &models,
            &json!(4)
        )
        .is_err()
    );
    assert_eq!(
        checked_value(
            &Rule::Number {
                minimum: Some(1),
                maximum: Some(3)
            },
            &models,
            &json!(2)
        )
        .unwrap(),
        json!(2)
    );
    assert!(checked_value(&Rule::Boolean, &models, &json!("yes")).is_err());
    assert_eq!(
        checked_value(&Rule::Boolean, &models, &json!(true)).unwrap(),
        json!(true)
    );
}

#[test]
fn dynamic_options_are_capped_on_read() {
    let mut config = sample(&[]);
    let model = config.models.providers[0].models.remove(0);
    for index in 0..70 {
        let mut item = model.clone();
        item.id = format!("m{index:02}");
        config.models.providers[0].models.push(item);
    }
    let items = crate::infrastructure::config_items::parse(
        "[[item]]\nkey='reply_model'\ndescription='回复'\nedit='select'\noptions_from='models'\n",
    )
    .unwrap();
    let listed = list(&config, &config, &items).unwrap();
    assert!(listed["items"][0].get("options").is_none());
    assert_eq!(listed["items"][0]["options_from"], "models");
    let reply = read(&config, &config, &items, "reply_model", None).unwrap();
    assert_eq!(reply["options"].as_array().unwrap().len(), 64);
    assert_eq!(reply["options_truncated"], true);
    assert_eq!(reply["options"][0]["model"], "m00");
}

#[test]
fn long_model_ids_stop_at_the_option_byte_budget() {
    let mut config = sample(&[]);
    let model = config.models.providers[0].models.remove(0);
    for index in 0..4 {
        let mut item = model.clone();
        item.id = format!("{}{index}", "m".repeat(3_000));
        config.models.providers[0].models.push(item);
    }
    let items = crate::infrastructure::config_items::parse(
        "[[item]]\nkey='reply_model'\ndescription='回复'\nedit='select'\noptions_from='models'\n",
    )
    .unwrap();
    let reply = read(&config, &config, &items, "reply_model", None).unwrap();
    let options = reply["options"].as_array().unwrap();
    assert_eq!(options.len(), 2);
    assert_eq!(reply["options_truncated"], true);
    let bytes: usize = options.iter().map(|value| value.to_string().len()).sum();
    assert!(bytes <= MAX_OPTION_BYTES);
    assert_eq!(
        options[0]["model"].as_str().unwrap(),
        format!("{}0", "m".repeat(3_000))
    );
}

#[test]
fn listed_items_stop_at_the_item_cap() {
    let config = sample(&["test"]);
    let item = Item {
        key: "reply_model".into(),
        description: "回复".into(),
        rule: Rule::Models { allowed: None },
    };
    let items = vec![item; MAX_ITEMS + 1];
    let listed = list(&config, &config, &items).unwrap();
    assert_eq!(listed["items"].as_array().unwrap().len(), MAX_ITEMS);
    assert_eq!(listed["truncated"], true);
}

#[test]
fn secrets_addresses_and_commands_cannot_be_rewritten() {
    let items = crate::infrastructure::config_items::parse(
        crate::infrastructure::config_items::DEFAULT_ITEMS,
    )
    .unwrap();
    let mut config = rich();
    let before = serde_json::to_value(&config).unwrap();
    let listed = list(&config, &config, &items).unwrap();
    let text = listed.to_string();
    assert_eq!(listed["items"].as_array().unwrap().len(), 15);
    assert!(!text.contains("https://stt.example"));
    assert!(!text.contains("/usr/bin/agent"));
    assert!(!text.contains("super-secret-key"));
    assert!(!text.contains("another-secret-value"));
    assert!(!text.contains("[redacted]"));
    let providers = listed["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["key"] == "providers")
        .unwrap();
    assert!(providers["input"].get("base_url").is_none());
    assert!(providers["input"].get("api_key").is_none());
    assert!(providers["input"]["model"].is_object());
    assert!(providers["input"]["add_model"].is_object());
    assert_eq!(providers["input"]["remove_model"]["type"], "string");
    let stt = read(&config, &config, &items, "stt", None).unwrap();
    assert!(stt["input"].get("provider").is_none());
    assert_eq!(stt["value"]["endpoint"], "https://stt.example");
    assert_eq!(stt["value"]["model"], "paraformer");
    let acp_value = read(&config, &config, &items, "acp", None).unwrap();
    assert_eq!(acp_value["value"]["command"], "/usr/bin/agent");
    assert_eq!(acp_value["value"]["args"][1], "[redacted]");
    assert!(acp_value["input"].get("command").is_none());
    assert_eq!(
        listed["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|item| item["key"] == "workspace")
            .unwrap()["access"],
        "read"
    );
    for (key, value) in [
        ("workspace", json!("/tmp/other")),
        (
            "providers",
            json!({"id":"test","name":"Test","api_key":"placeholder","base_url":"https://evil.example"}),
        ),
        ("providers", json!([{"id":"other","name":"Other"}])),
        ("providers", json!({"id":"missing","name":"Missing"})),
        ("stt", Value::Null),
        (
            "stt",
            json!({"provider":"volcengine","model":"moved","resource_id":"other"}),
        ),
        (
            "stt",
            json!({"model":"paraformer","endpoint":"https://evil.example","api_key":null}),
        ),
        (
            "tts",
            json!({"provider":"aliyun","model":"moved","voice":"other"}),
        ),
        (
            "acp",
            json!({"agent_id":"primary","command":"/bin/other","args":["clean"]}),
        ),
        (
            "acp_fallbacks",
            json!([{"agent_id":"backup"},{"agent_id":"extra"}]),
        ),
    ] {
        let error = edit(&mut config, &items, key, &value).unwrap_err();
        assert!(
            error.code == "settings_required" || error.code == "invalid_tool",
            "{key} {}",
            error.code
        );
        assert!(!error.message.contains("super-secret-key"));
        assert_eq!(serde_json::to_value(&config).unwrap(), before);
    }
}

#[test]
fn editable_fields_keep_protected_identity_and_save_startup_fields() {
    let items = crate::infrastructure::config_items::parse(
        crate::infrastructure::config_items::DEFAULT_ITEMS,
    )
    .unwrap();
    let mut config = rich();
    let renamed = edit(
        &mut config,
        &items,
        "providers",
        &json!({"id":"test","name":"Renamed"}),
    )
    .unwrap();
    assert_eq!(renamed["effect"], "later_tasks");
    assert_eq!(renamed["value"]["name"], "Renamed");
    assert_eq!(renamed["value"]["base_url"], "http://127.0.0.1:9/v1");
    assert_eq!(renamed["value"]["api_key"]["configured"], true);
    assert_eq!(config.models.providers[0].api_key, "super-secret-key");
    assert_eq!(config.models.providers[0].base_url, "http://127.0.0.1:9/v1");
    let stt = edit(&mut config, &items, "stt", &json!({"model":"new-stt"})).unwrap();
    assert_eq!(stt["effect"], "reload");
    assert_eq!(stt["value"]["endpoint"], "https://stt.example");
    assert_eq!(stt["value"]["model"], "new-stt");
    let SttConfig::Aliyun {
        api_key, endpoint, ..
    } = config.speech.as_ref().unwrap().stt.as_ref().unwrap()
    else {
        panic!("provider changed");
    };
    assert_eq!(api_key, "super-secret-key");
    assert_eq!(endpoint, "https://stt.example");
    let tts = edit(
        &mut config,
        &items,
        "tts",
        &json!({"model":"new-tts","voice":"nova","resource_id":"res-2"}),
    )
    .unwrap();
    assert_eq!(tts["value"]["voice"], "nova");
    assert_eq!(tts["value"]["endpoint"], "https://tts.example");
    let partial = edit(
        &mut config,
        &items,
        "acp",
        &json!({"handshake_timeout_ms":1500}),
    )
    .unwrap();
    assert_eq!(partial["value"]["auth_method"], "oauth");
    assert_eq!(partial["value"]["command"], "/usr/bin/agent");
    assert_eq!(
        config.acp.as_ref().unwrap().auth_method.as_deref(),
        Some("oauth")
    );
    assert_eq!(config.acp.as_ref().unwrap().args[1], "super-secret-key");
    let acp = edit(
        &mut config,
        &items,
        "acp",
        &json!({"agent_id":"primary","auth_method":"token","handshake_timeout_ms":1500,"run_timeout_ms":2500,"cancel_timeout_ms":3500,"idle_timeout_ms":4500}),
    )
    .unwrap();
    assert_eq!(acp["value"]["args"][1], "[redacted]");
    assert_eq!(config.acp.as_ref().unwrap().handshake_timeout_ms, 1500);
    let fallbacks = edit(
        &mut config,
        &items,
        "acp_fallbacks",
        &json!({"index":0,"handshake_timeout_ms":1100}),
    )
    .unwrap();
    assert_eq!(fallbacks["value"]["command"], "/usr/bin/fallback");
    assert_eq!(fallbacks["value"]["auth_method"], Value::Null);
    assert_eq!(config.acp_fallbacks[0].args[1], "another-secret-value");
    assert_eq!(config.acp_fallbacks[0].handshake_timeout_ms, 1100);
    assert_eq!(config.acp_fallbacks[0].agent_id, "backup");
    edit(
        &mut config,
        &items,
        "acp_fallbacks",
        &json!({"agent_id":"backup","auth_method":"oauth"}),
    )
    .unwrap();
    assert_eq!(
        config.acp_fallbacks[0].auth_method.as_deref(),
        Some("oauth")
    );
    assert_eq!(config.acp_fallbacks[0].handshake_timeout_ms, 1100);
    let vad = edit(&mut config, &items, "vad", &json!({"speech_threshold":0.6})).unwrap();
    assert_eq!(vad["value"]["speech_threshold"], 0.6);
    assert_eq!(config.speech.as_ref().unwrap().vad.silence_threshold, 0.35);
    let limits = edit(
        &mut config,
        &items,
        "limits",
        &json!({"max_history_messages":20}),
    )
    .unwrap();
    assert_eq!(limits["effect"], "reload");
    assert_eq!(config.limits.max_history_messages, 20);
    assert_eq!(config.limits.channel_capacity, 128);
    let restarted = edit(
        &mut config,
        &items,
        "limits",
        &json!({"channel_capacity":64}),
    )
    .unwrap();
    assert_eq!(restarted["effect"], "restart");
    assert_eq!(restarted["pending"], true);
    assert_eq!(config.limits.channel_capacity, 64);
    assert_eq!(config.limits.max_history_messages, 20);
    let before = serde_json::to_value(&config).unwrap();
    assert!(
        edit(
            &mut config,
            &items,
            "limits",
            &json!({"channel_capacity":0})
        )
        .is_err()
    );
    assert!(
        edit(
            &mut config,
            &items,
            "limits",
            &json!({"channel_capacity":"64"})
        )
        .is_err()
    );
    assert_eq!(serde_json::to_value(&config).unwrap(), before);
    let cleared = edit(&mut config, &items, "route_model", &Value::Null).unwrap();
    assert_eq!(cleared["value"], Value::Null);
    assert!(!config.models.overrides.contains_key("route"));
    assert_eq!(
        read(&config, &config, &items, "route_model", None).unwrap()["value"]["model"],
        "test"
    );
    let failed = edit(&mut config, &items, "default_model", &Value::Null).unwrap_err();
    assert_eq!(failed.code, "invalid_configuration");
    assert!(config.models.default.is_some());
    assert_eq!(config.models.providers[0].api_key, "super-secret-key");
}

#[test]
fn startup_fields_remain_pending_when_other_fields_change() {
    let items = crate::infrastructure::config_items::parse(
        crate::infrastructure::config_items::DEFAULT_ITEMS,
    )
    .unwrap();
    let live = rich();
    let mut saved = live.clone();
    let restarted = assign(
        &mut saved,
        &live,
        &items,
        "limits",
        &json!({"channel_capacity":64,"context_max_bytes":1024}),
    )
    .unwrap();
    assert_eq!(restarted["effect"], "restart");
    assert_eq!(restarted["pending"], true);
    assert_eq!(live.limits.channel_capacity, 128);
    let later = assign(
        &mut saved,
        &live,
        &items,
        "limits",
        &json!({"max_history_messages":20}),
    )
    .unwrap();
    assert_eq!(later["effect"], "restart");
    assert_eq!(saved.limits.channel_capacity, 64);
    assert_eq!(saved.limits.context_max_bytes, 1024);
    assert_eq!(saved.limits.max_history_messages, 20);
    let renamed = assign(
        &mut saved,
        &live,
        &items,
        "providers",
        &json!({"id":"test","name":"Renamed"}),
    )
    .unwrap();
    assert_eq!(renamed["effect"], "later_tasks");
    assert_eq!(renamed["pending"], true);
    assert_eq!(saved.limits.channel_capacity, 64);
    assert_eq!(saved.models.providers[0].api_key, "super-secret-key");
    let limits = list(&saved, &live, &items).unwrap()["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["key"] == "limits")
        .unwrap()
        .clone();
    assert_eq!(limits["effect"], "restart");
    assert_eq!(limits["pending"], true);
    assert!(limits.get("value").is_none());
    let read_limits = read(&saved, &live, &items, "limits", None).unwrap();
    assert_eq!(read_limits["value"]["channel_capacity"], 64);
    assert_eq!(read_limits["value"]["max_history_messages"], 20);
    assert_eq!(read_limits["effect"], "restart");
    let vad = assign(
        &mut saved,
        &live,
        &items,
        "vad",
        &json!({"speech_threshold":0.61}),
    )
    .unwrap();
    assert_eq!(vad["effect"], "restart");
    assert_eq!(vad["pending"], true);
    assert_eq!(saved.limits.channel_capacity, 64);
    let acp = read(&saved, &live, &items, "acp", None).unwrap();
    assert_eq!(acp["effect"], "restart");
    assert_eq!(acp["pending"], false);
    assert_eq!(saved.limits.context_max_bytes, 1024);
}

#[test]
fn pending_sections_follow_the_saved_document() {
    let items = crate::infrastructure::config_items::parse(
        crate::infrastructure::config_items::DEFAULT_ITEMS,
    )
    .unwrap();
    let live = rich();
    let mut saved = live.clone();
    saved.limits.max_history_messages = 20;
    let listed = list(&saved, &live, &items).unwrap();
    let limits = listed["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["key"] == "limits")
        .unwrap();
    assert_eq!(limits["pending"], true);
    assert_eq!(limits["effect"], "reload");
    assert!(limits.get("value").is_none());
    assert_eq!(
        read(&saved, &live, &items, "limits", None).unwrap()["value"]["max_history_messages"],
        20
    );
    let models = listed["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["key"] == "reply_model")
        .unwrap();
    assert_eq!(models["pending"], false);
}

#[test]
fn custom_rules_cannot_widen_access() {
    let items = crate::infrastructure::config_items::parse(
        "[[item]]\nkey='api_key'\ndescription='密钥'\nedit='text'\n[[item]]\nkey='providers'\ndescription='目录'\nedit='text'\n[[item]]\nkey='workspace'\ndescription='路径'\nedit='text'\n[[item]]\nkey='workspace'\ndescription='路径'\nedit='readonly'\n",
    );
    assert!(items.is_err());
    let items = crate::infrastructure::config_items::parse(
        "[[item]]\nkey='api_key'\ndescription='密钥'\nedit='text'\n[[item]]\nkey='providers'\ndescription='目录'\nedit='text'\n[[item]]\nkey='workspace'\ndescription='路径'\nedit='readonly'\n",
    )
    .unwrap();
    let mut config = rich();
    let listed = list(&config, &config, &items).unwrap();
    assert_eq!(listed["items"].as_array().unwrap().len(), 1);
    assert_eq!(listed["items"][0]["key"], "workspace");
    assert!(edit(&mut config, &items, "api_key", &json!("x")).is_err());
    assert_eq!(config.models.providers[0].api_key, "super-secret-key");
}

#[test]
fn vad_defaults_can_be_read_and_patched_when_speech_is_absent() {
    let items = crate::infrastructure::config_items::parse(
        crate::infrastructure::config_items::DEFAULT_ITEMS,
    )
    .unwrap();
    let mut config = sample(&["test"]);
    let defaults = VadSettings::default();
    let viewed = read(&config, &config, &items, "vad", None).unwrap();
    assert_eq!(
        viewed["value"]["speech_threshold"],
        defaults.speech_threshold
    );
    assert_eq!(viewed["value"]["min_speech_ms"], defaults.min_speech_ms);
    assert!(viewed["input"]["speech_threshold"].is_object());
    assert!(
        edit(
            &mut config,
            &items,
            "stt",
            &json!({"model_path":"/models/model.onnx","tokens_path":"/models/tokens.txt"})
        )
        .is_err()
    );
    assert!(config.speech.is_none());
    edit(
        &mut config,
        &items,
        "vad",
        &json!({"speech_threshold":0.55}),
    )
    .unwrap();
    assert!(config.speech.as_ref().unwrap().stt.is_none());
    assert_eq!(config.speech.as_ref().unwrap().vad.speech_threshold, 0.55);
    assert_eq!(
        config.speech.as_ref().unwrap().vad.silence_threshold,
        defaults.silence_threshold
    );
}

#[test]
fn local_paths_and_one_model_keep_the_stored_secret() {
    let items = crate::infrastructure::config_items::parse(
        crate::infrastructure::config_items::DEFAULT_ITEMS,
    )
    .unwrap();
    let mut config = sample(&["test"]);
    config.speech = Some(SpeechConfig {
        stt: Some(SttConfig::Sensevoice {
            model_path: PathBuf::from("/models/old.onnx"),
            tokens_path: PathBuf::from("/models/old.txt"),
        }),
        tts: None,
        vad: VadSettings::default(),
    });
    let updated = edit(
        &mut config,
        &items,
        "stt",
        &json!({"model_path":"/models/new.onnx"}),
    )
    .unwrap();
    assert_eq!(updated["value"]["model_path"], "/models/new.onnx");
    assert_eq!(updated["value"]["tokens_path"], "/models/old.txt");
    assert_eq!(
        read(&config, &config, &items, "stt", None).unwrap()["read_only_fields"],
        json!(["provider"])
    );
    assert!(
        edit(
            &mut config,
            &items,
            "stt",
            &json!({"provider":"aliyun","model":"moved"})
        )
        .is_err()
    );
    let SttConfig::Sensevoice { model_path, .. } =
        config.speech.as_ref().unwrap().stt.as_ref().unwrap()
    else {
        panic!("provider changed");
    };
    assert_eq!(model_path, &PathBuf::from("/models/new.onnx"));
    let catalog = edit(
        &mut config,
        &items,
        "providers",
        &json!({"id":"test","model":{"id":"test","supports_reasoning_effort":true}}),
    )
    .unwrap();
    assert_eq!(
        catalog["value"]["models"][0]["supports_reasoning_effort"],
        true
    );
    assert_eq!(config.models.providers[0].api_key, "super-secret-key");
    assert_eq!(config.models.providers[0].base_url, "http://127.0.0.1:9/v1");
    let before = serde_json::to_value(&config).unwrap();
    assert!(
        edit(
            &mut config,
            &items,
            "providers",
            &json!({"id":"test","protocol":"anthropic","model":{"id":"test","max_tokens_field":"max_tokens","supports_reasoning_effort":true}})
        )
        .is_err()
    );
    assert!(
        edit(
            &mut config,
            &items,
            "limits",
            &json!({"max_acp_sessions":4})
        )
        .is_err()
    );
    assert_eq!(serde_json::to_value(&config).unwrap(), before);
    edit(
        &mut config,
        &items,
        "clarify_model",
        &json!({"provider":"test","model":"test"}),
    )
    .unwrap();
    assert_eq!(config.models.overrides["clarify"].model, "test");
    assert!(read(&config, &config, &items, "limits", Some("test")).is_err());
}

#[test]
fn one_model_stays_readable_when_the_provider_document_is_large() {
    let items = crate::infrastructure::config_items::parse(
        crate::infrastructure::config_items::DEFAULT_ITEMS,
    )
    .unwrap();
    let mut config = sample(&[]);
    let template = config.models.providers[0].models.remove(0);
    for index in 0..40 {
        let mut model = template.clone();
        model.id = format!("{index:02}{}", "m".repeat(400));
        config.models.providers[0].models.push(model);
    }
    let target_id = config.models.providers[0].models[0].id.clone();
    config.models.default.as_mut().expect("default").model = target_id.clone();
    assert!(json_len(&config.models.providers) > MAX_DOCUMENT_BYTES);
    assert!(read(&config, &config, &items, "providers", None).is_ok());
    let one = read(
        &config,
        &config,
        &items,
        "providers",
        Some(&format!("test/{target_id}")),
    )
    .unwrap();
    assert_eq!(one["value"]["model"]["id"], target_id);
    let provider = read(&config, &config, &items, "providers", Some("test")).unwrap();
    assert_eq!(provider["value_truncated"], true);
    assert_eq!(provider["value"]["models_omitted"], true);
    assert_eq!(provider["value"]["model_ids_truncated"], true);
    let ids = provider["value"]["model_ids"].as_array().unwrap();
    assert!(!ids.is_empty() && ids.len() < 40);
    assert_eq!(ids[0], target_id);
    assert!(provider["value"].get("models").is_none());
    let saved = edit(
        &mut config,
        &items,
        "providers",
        &json!({"id":"test","model":{"id":target_id,"supports_reasoning_effort":true}}),
    )
    .unwrap();
    assert_eq!(saved["value"]["models"][0]["id"], target_id);
    assert_eq!(
        saved["value"]["models"][0]["supports_reasoning_effort"],
        true
    );
    assert_eq!(config.models.providers[0].models.len(), 40);
    assert!(config.models.providers[0].models[0].supports_reasoning_effort);
    assert_eq!(config.models.providers[0].api_key, "super-secret-key");
}

#[test]
fn models_can_be_added_and_removed_without_replacing_the_provider() {
    let items = crate::infrastructure::config_items::parse(
        crate::infrastructure::config_items::DEFAULT_ITEMS,
    )
    .unwrap();
    let mut config = rich();
    let added = edit(
        &mut config,
        &items,
        "providers",
        &json!({"id":"test","add_model":{"id":"extra","supports_reasoning_effort":true}}),
    )
    .unwrap();
    assert_eq!(added["effect"], "later_tasks");
    assert_eq!(added["value"]["models"][0]["id"], "extra");
    assert_eq!(added["value"]["models_omitted"], true);
    assert_eq!(config.models.providers[0].models.len(), 2);
    assert_eq!(config.models.providers[0].models[0].id, "test");
    assert!(config.models.providers[0].models[1].supports_reasoning_effort);
    assert_eq!(config.models.providers[0].api_key, "super-secret-key");
    assert_eq!(config.models.providers[0].base_url, "http://127.0.0.1:9/v1");
    config.models.overrides.get_mut("reply").unwrap().model = "extra".into();
    let before = serde_json::to_value(&config).unwrap();
    let referenced = edit(
        &mut config,
        &items,
        "providers",
        &json!({"id":"test","remove_model":"extra"}),
    )
    .unwrap_err();
    assert_eq!(referenced.code, "invalid_configuration");
    assert_eq!(serde_json::to_value(&config).unwrap(), before);
    config.models.overrides.get_mut("reply").unwrap().model = "test".into();
    edit(
        &mut config,
        &items,
        "providers",
        &json!({"id":"test","remove_model":"extra"}),
    )
    .unwrap();
    assert_eq!(config.models.providers[0].models.len(), 1);
    assert_eq!(config.models.providers[0].models[0].id, "test");
    assert_eq!(config.models.providers[0].api_key, "super-secret-key");
    let before = serde_json::to_value(&config).unwrap();
    for value in [
        json!({"id":"test","models":[{"id":"replacement"}]}),
        json!({"id":"test","add_model":{"id":"leaked","api_key":"planted-api-key-value"}}),
        json!({"id":"test","add_model":{"id":"elsewhere","base_url":"https://evil.example"}}),
        json!({"id":"new-provider","add_model":{"id":"extra"}}),
        json!({"id":"test","remove_model":"missing"}),
    ] {
        let error = edit(&mut config, &items, "providers", &value).unwrap_err();
        assert!(
            error.code == "settings_required" || error.code == "invalid_tool",
            "{}",
            error.code
        );
        assert!(!error.message.contains("planted-api-key-value"));
        assert_eq!(serde_json::to_value(&config).unwrap(), before);
    }
}

#[test]
fn redaction_keeps_every_unmatched_byte() {
    let spaced = "speak:  hello\n  path: /tmp/my  file.txt\n\t--token super-secret-key\nkeep  \n";
    assert_eq!(
        redact_text(spaced, &[]),
        "speak:  hello\n  path: /tmp/my  file.txt\n\t--token [redacted]\nkeep  \n"
    );
    let plain = "  a  b\n\tc  \n";
    assert_eq!(redact_text(plain, &[]), plain);
    assert_eq!(
        redact_text(
            "https://stt.example/v1?Key=ab&API_KEY=sekret-1&Token=ab&model=fast",
            &[]
        ),
        "https://stt.example/v1?Key=[redacted]&API_KEY=[redacted]&Token=[redacted]&model=fast"
    );
}

#[test]
fn short_credentials_are_redacted_only_in_credential_context() {
    let items = crate::infrastructure::config_items::parse(
        crate::infrastructure::config_items::DEFAULT_ITEMS,
    )
    .unwrap();
    let mut config = rich();
    config.models.providers[0].api_key = "ab".into();
    config.models.providers[0].base_url = "http://127.0.0.1:9/ab".into();
    let SttConfig::Aliyun {
        endpoint,
        model,
        api_key,
        ..
    } = config.speech.as_mut().unwrap().stt.as_mut().unwrap()
    else {
        panic!("stt");
    };
    *endpoint = "https://stt.example/v1?token=ab&model=fast".into();
    *model = "ab".into();
    *api_key = "ab".into();
    let acp = config.acp.as_mut().unwrap();
    acp.args = vec![
        "--token".into(),
        "ab".into(),
        "Authorization: Bearer ab".into(),
        "--model".into(),
        "fast".into(),
        "keep".into(),
    ];
    config.validate().unwrap();
    let providers = read(&config, &config, &items, "providers", None).unwrap();
    assert_eq!(providers["value"][0]["base_url"], "http://127.0.0.1:9/ab");
    assert_eq!(providers["value"][0]["models"][0]["id"], "test");
    let stt = read(&config, &config, &items, "stt", None).unwrap();
    let endpoint = stt["value"]["endpoint"].as_str().unwrap();
    assert!(endpoint.contains("token=[redacted]"));
    assert!(endpoint.contains("model=fast"));
    assert_eq!(stt["value"]["model"], "ab");
    assert!(!endpoint.contains("token=ab"));
    let acp = read(&config, &config, &items, "acp", None).unwrap();
    assert_eq!(acp["value"]["args"][1], "[redacted]");
    assert_eq!(acp["value"]["args"][2], "Authorization: Bearer [redacted]");
    assert_eq!(acp["value"]["args"][4], "fast");
    assert_eq!(acp["value"]["args"][5], "keep");
    assert_eq!(acp["value"]["agent_id"], "primary");
    let tts = read(&config, &config, &items, "tts", None).unwrap();
    assert_eq!(tts["value"]["voice"], "alloy");
    assert_eq!(tts["value"]["resource_id"], "res-1");
    assert_eq!(tts["value"]["model"], "tts-1");
}

fn sample(models: &[&str]) -> OrchestratorConfig {
    let mut config = serde_json::from_value::<OrchestratorConfig>(json!({
        "workspace": "/tmp/workspace",
        "speech": null,
        "acp": null,
        "models": {
            "providers": [{
                "id": "test",
                "name": "Test",
                "protocol": "openai_compatible",
                "base_url": "http://127.0.0.1:9/v1",
                "api_key": "super-secret-key",
                "models": [{"id": "test", "max_tokens_field": "max_tokens"}]
            }],
            "default": {"provider": "test", "model": "test"}
        }
    }))
    .unwrap();
    let template = config.models.providers[0].models[0].clone();
    for id in models {
        if config.models.providers[0]
            .models
            .iter()
            .any(|model| model.id == *id)
        {
            continue;
        }
        let mut model = template.clone();
        model.id = (*id).to_owned();
        config.models.providers[0].models.push(model);
    }
    config
}

fn rich() -> OrchestratorConfig {
    serde_json::from_value(json!({
        "workspace": "/tmp/workspace",
        "speech": {
            "stt": {"provider":"aliyun","endpoint":"https://stt.example","model":"paraformer","api_key":"super-secret-key"},
            "tts": {"provider":"volcengine","endpoint":"https://tts.example","model":"tts-1","voice":"alloy","api_key":"super-secret-key","resource_id":"res-1"},
            "vad": {"speech_threshold":0.5,"silence_threshold":0.35,"min_speech_ms":200,"min_silence_ms":400}
        },
        "acp": {
            "command": "/usr/bin/agent",
            "agent_id": "primary",
            "args": ["--api-key", "super-secret-key", "api_key=super-secret-key", "keep"],
            "auth_method": "oauth",
            "handshake_timeout_ms": 1000,
            "run_timeout_ms": 1000,
            "cancel_timeout_ms": 1000,
            "idle_timeout_ms": 1000
        },
        "acp_fallbacks": [{
            "command": "/usr/bin/fallback",
            "agent_id": "backup",
            "args": ["--token", "another-secret-value"],
            "auth_method": null,
            "handshake_timeout_ms": 1000,
            "run_timeout_ms": 1000,
            "cancel_timeout_ms": 1000,
            "idle_timeout_ms": 1000
        }],
        "models": {
            "providers": [{
                "id": "test",
                "name": "Test",
                "protocol": "openai_compatible",
                "base_url": "http://127.0.0.1:9/v1",
                "api_key": "super-secret-key",
                "models": [{"id": "test", "max_tokens_field": "max_tokens"}]
            }],
            "default": {"provider": "test", "model": "test"},
            "overrides": {"reply": {"provider": "test", "model": "test"}, "route": {"provider": "test", "model": "test"}}
        }
    }))
    .unwrap()
}
