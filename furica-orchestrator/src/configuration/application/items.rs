//! Configuration item rules and the bindings that can edit them.
use super::{ModelReference, ModelsConfig, OrchestratorConfig};
use crate::{Error, Result};
use serde_json::{Value, json};

const MAX_ITEMS: usize = 32;
const MAX_OPTIONS: usize = 64;
const MAX_OPTION_BYTES: usize = 8 * 1024;
const MAX_DESCRIPTION: usize = 512;
const MAX_TEXT: usize = 8192;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Item {
    pub key: String,
    pub description: String,
    pub rule: Rule,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Rule {
    Text {
        max_length: Option<usize>,
    },
    Number {
        minimum: Option<i64>,
        maximum: Option<i64>,
    },
    Boolean,
    /// `None` allows every model currently in the catalog.
    Models {
        allowed: Option<Vec<ModelReference>>,
    },
}

#[derive(Clone, Copy)]
enum Binding {
    ReplyModel,
    RouteModel,
}

impl Binding {
    fn purpose(self) -> &'static str {
        match self {
            Self::ReplyModel => "reply",
            Self::RouteModel => "route",
        }
    }

    fn accepts(self, rule: &Rule) -> bool {
        match self {
            Self::ReplyModel | Self::RouteModel => matches!(rule, Rule::Models { .. }),
        }
    }
}

fn binding(key: &str) -> Option<Binding> {
    match key {
        "reply_model" => Some(Binding::ReplyModel),
        "route_model" => Some(Binding::RouteModel),
        _ => None,
    }
}

pub(crate) fn editable(item: &Item) -> bool {
    binding(&item.key).is_some_and(|bound| bound.accepts(&item.rule))
}

pub(crate) fn list(models: &ModelsConfig, items: &[Item]) -> Result<Value> {
    let mut listed = Vec::new();
    let mut truncated = false;
    for item in items.iter().filter(|item| editable(item)) {
        if listed.len() == MAX_ITEMS {
            truncated = true;
            break;
        }
        listed.push(list_item(item, models));
    }
    let mut body = json!({"items": listed});
    if truncated {
        body["truncated"] = json!(true);
    }
    Ok(body)
}

pub(crate) fn read(models: &ModelsConfig, items: &[Item], key: &str) -> Result<Value> {
    let item = available(items, key)?;
    let bound = binding(&item.key).ok_or_else(unavailable)?;
    let value = match bound {
        Binding::ReplyModel | Binding::RouteModel => models
            .selected(bound.purpose())
            .map(model_json)
            .unwrap_or(Value::Null),
    };
    Ok(json!({"key": item.key, "value": value}))
}

pub(crate) fn assign(
    config: &mut OrchestratorConfig,
    items: &[Item],
    key: &str,
    value: &Value,
) -> Result<Value> {
    let item = available(items, key)?;
    let stored = checked_value(&item.rule, &config.models, value)?;
    let bound = binding(&item.key).ok_or_else(unavailable)?;
    match bound {
        Binding::ReplyModel | Binding::RouteModel => {
            let reference: ModelReference =
                serde_json::from_value(stored.clone()).map_err(|_| rejected())?;
            config
                .models
                .overrides
                .insert(bound.purpose().to_owned(), reference);
        }
    }
    config.models.validate()?;
    Ok(json!({"key": item.key, "value": stored}))
}

fn available<'a>(items: &'a [Item], key: &str) -> Result<&'a Item> {
    items
        .iter()
        .find(|item| item.key == key && editable(item))
        .ok_or_else(unavailable)
}

fn list_item(item: &Item, models: &ModelsConfig) -> Value {
    let mut entry = json!({
        "key": item.key,
        "description": clip(&item.description, MAX_DESCRIPTION),
        "edit": edit_name(&item.rule),
    });
    match &item.rule {
        Rule::Text {
            max_length: Some(limit),
        } => entry["max_length"] = json!(limit),
        Rule::Number { minimum, maximum } => {
            if let Some(minimum) = minimum {
                entry["minimum"] = json!(minimum);
            }
            if let Some(maximum) = maximum {
                entry["maximum"] = json!(maximum);
            }
        }
        Rule::Models { allowed } => {
            if allowed.is_none() {
                entry["options_from"] = json!("models");
            }
            let (options, truncated) = visible_options(models, allowed.as_deref());
            entry["options"] = json!(options);
            entry["options_truncated"] = json!(truncated);
        }
        Rule::Text { max_length: None } | Rule::Boolean => {}
    }
    entry
}

fn edit_name(rule: &Rule) -> &'static str {
    match rule {
        Rule::Text { .. } => "text",
        Rule::Number { .. } => "number",
        Rule::Boolean => "boolean",
        Rule::Models { .. } => "select",
    }
}

fn visible_options(
    models: &ModelsConfig,
    allowed: Option<&[ModelReference]>,
) -> (Vec<Value>, bool) {
    let mut options = Vec::new();
    let mut bytes = 0usize;
    let mut seen = 0usize;
    for provider in &models.providers {
        for model in &provider.models {
            if allowed.is_some_and(|allowed| {
                !allowed
                    .iter()
                    .any(|item| item.provider == provider.id && item.model == model.id)
            }) {
                continue;
            }
            seen += 1;
            if seen > MAX_OPTIONS {
                return (options, true);
            }
            let value = json!({"provider": provider.id, "model": model.id});
            let size = value.to_string().len();
            if bytes.saturating_add(size) > MAX_OPTION_BYTES {
                return (options, true);
            }
            bytes += size;
            options.push(value);
        }
    }
    (options, false)
}

/// Rule check shared by present and future bindings.
fn checked_value(rule: &Rule, models: &ModelsConfig, value: &Value) -> Result<Value> {
    match rule {
        Rule::Text { max_length } => text_value(*max_length, value),
        Rule::Number { minimum, maximum } => number_value(*minimum, *maximum, value),
        Rule::Boolean => boolean_value(value),
        Rule::Models { allowed } => {
            let reference = model_reference(models, allowed.as_deref(), value)?;
            Ok(model_json(&reference))
        }
    }
}

fn text_value(max_length: Option<usize>, value: &Value) -> Result<Value> {
    let text = value
        .as_str()
        .filter(|text| !text.contains('\0'))
        .ok_or_else(rejected)?;
    if text.len() > MAX_TEXT || max_length.is_some_and(|limit| text.chars().count() > limit) {
        return Err(rejected());
    }
    Ok(json!(text))
}

fn number_value(minimum: Option<i64>, maximum: Option<i64>, value: &Value) -> Result<Value> {
    let number = value.as_i64().ok_or_else(rejected)?;
    if minimum.is_some_and(|minimum| number < minimum)
        || maximum.is_some_and(|maximum| number > maximum)
    {
        return Err(rejected());
    }
    Ok(json!(number))
}

fn boolean_value(value: &Value) -> Result<Value> {
    value
        .as_bool()
        .map(|value| json!(value))
        .ok_or_else(rejected)
}

fn model_reference(
    models: &ModelsConfig,
    allowed: Option<&[ModelReference]>,
    value: &Value,
) -> Result<ModelReference> {
    let reference: ModelReference =
        serde_json::from_value(value.clone()).map_err(|_| rejected())?;
    let permitted = allowed.is_none_or(|allowed| allowed.contains(&reference));
    if permitted && models.resolve(&reference).is_some() {
        Ok(reference)
    } else {
        Err(rejected())
    }
}

fn model_json(reference: &ModelReference) -> Value {
    json!({"provider": reference.provider, "model": reference.model})
}

fn clip(text: &str, max: usize) -> String {
    if text.len() <= max {
        return text.to_owned();
    }
    let mut end = max;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    text[..end].to_owned()
}

fn unavailable() -> Error {
    Error::new("invalid_tool", "config item is unavailable")
}

fn rejected() -> Error {
    Error::new("invalid_tool", "config value is not allowed")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn static_whitelist_hides_existing_models_that_are_not_allowed() {
        let items = crate::infrastructure::config_items::parse(
            "[[item]]\nkey='reply_model'\ndescription='回复模型'\nedit='select'\noptions=[{provider='test',model='fast'},{provider='test',model='extra'},{provider='test',model='gone'}]\n[[item]]\nkey='route_model'\ndescription='分流'\nedit='select'\noptions_from='models'\n[[item]]\nkey='theme'\ndescription='主题'\nedit='text'\n",
        )
        .unwrap();
        let mut config = sample(&["test", "fast", "extra"]);
        let listed = list(&config.models, &items).unwrap();
        let reply = &listed["items"][0];
        assert_eq!(reply["key"], "reply_model");
        assert!(reply.get("options_from").is_none());
        assert_eq!(
            reply["options"],
            json!([
                {"provider":"test","model":"fast"},
                {"provider":"test","model":"extra"}
            ])
        );
        assert!(!listed.to_string().contains("super-secret-key"));
        assert!(assign(&mut config, &items, "theme", &json!("浅色")).is_err());
        assert!(
            assign(
                &mut config,
                &items,
                "reply_model",
                &json!({"provider":"test","model":"test"})
            )
            .is_err()
        );
        let saved = assign(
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
        let listed = list(&config.models, &items).unwrap();
        assert_eq!(
            listed["items"][0]["options"],
            json!([{"provider":"test","model":"extra"}])
        );
        assert!(
            assign(
                &mut config,
                &items,
                "reply_model",
                &json!({"provider":"test","model":"fast"})
            )
            .is_err()
        );
    }

    #[test]
    fn uneditable_rules_stay_unlisted() {
        let items = crate::infrastructure::config_items::parse(
            "[[item]]\nkey='reply_model'\ndescription='回复'\nedit='text'\nmax_length=8\n",
        )
        .unwrap();
        let mut config = sample(&["test"]);
        assert!(
            list(&config.models, &items).unwrap()["items"]
                .as_array()
                .unwrap()
                .is_empty()
        );
        assert!(assign(&mut config, &items, "reply_model", &json!("fast")).is_err());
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
    fn dynamic_options_are_capped() {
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
        let listed = list(&config.models, &items).unwrap();
        assert_eq!(listed["items"][0]["options"].as_array().unwrap().len(), 64);
        assert_eq!(listed["items"][0]["options_truncated"], true);
        assert_eq!(listed["items"][0]["options"][0]["model"], "m00");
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
        let listed = list(&config.models, &items).unwrap();
        let options = listed["items"][0]["options"].as_array().unwrap();
        assert_eq!(options.len(), 2);
        assert_eq!(listed["items"][0]["options_truncated"], true);
        let bytes: usize = options.iter().map(|value| value.to_string().len()).sum();
        assert!(bytes <= MAX_OPTION_BYTES);
        assert_eq!(
            options[0]["model"].as_str().unwrap(),
            format!("{}0", "m".repeat(3_000))
        );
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
}
