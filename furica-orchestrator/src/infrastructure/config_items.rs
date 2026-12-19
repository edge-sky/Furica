//! Bounded read and parse of `config-items.toml`.
use crate::{
    Error, Result,
    configuration::application::{
        ModelReference,
        items::{Item, Rule},
    },
};
use std::{collections::HashSet, io::Read, path::Path};

pub(crate) const DEFAULT_ITEMS: &str = include_str!("../../config-items.toml");
const FILE_NAME: &str = "config-items.toml";
const MAX_BYTES: usize = 1024 * 1024;
/// The two-item file copied by builds before the full item list. Byte-identical copies use the shipped definition.
const LEGACY_DEFAULT: &str = "# 数据目录里的同名文件会覆盖这份默认定义。\n# 同一项不能同时写 options 和 options_from。只有声明且程序已绑定的 key 可以读写。\n\n[[item]]\nkey = \"reply_model\"\ndescription = \"后续 Main 与子任务使用的回复模型。当前任务继续使用提交时的模型。\"\nedit = \"select\"\noptions_from = \"models\"\n\n[[item]]\nkey = \"route_model\"\ndescription = \"后续话题标签与后台分流使用的模型。当前任务继续使用提交时的模型。\"\nedit = \"select\"\noptions_from = \"models\"\n";

pub(crate) fn load(data_dir: &Path) -> Result<Vec<Item>> {
    let path = data_dir.join(FILE_NAME);
    let source = match std::fs::File::open(&path) {
        Ok(file) => read_limited(file)?,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return parse(DEFAULT_ITEMS);
        }
        Err(_) => return Err(invalid()),
    };
    // A byte-identical old default is the shipped definition. The file is not rewritten.
    if source == LEGACY_DEFAULT {
        parse(DEFAULT_ITEMS)
    } else {
        parse(&source)
    }
}

pub(crate) fn parse(source: &str) -> Result<Vec<Item>> {
    let document = source
        .parse::<toml_edit::Document<String>>()
        .map_err(|_| invalid())?;
    if document.iter().any(|(key, _)| key != "item") {
        return Err(invalid());
    }
    let Some(items) = document.get("item") else {
        return Ok(Vec::new());
    };
    let tables = items.as_array_of_tables().ok_or_else(invalid)?;
    let mut parsed = Vec::with_capacity(tables.len());
    for table in tables {
        if table.iter().any(|(key, _)| {
            !matches!(
                key,
                "key"
                    | "description"
                    | "edit"
                    | "options"
                    | "options_from"
                    | "max_length"
                    | "minimum"
                    | "maximum"
            )
        }) {
            return Err(invalid());
        }
        let key = text_field(table, "key")?;
        if key.len() > 64 {
            return Err(invalid());
        }
        let description = text_field(table, "description")?;
        if parsed.iter().any(|item: &Item| item.key == key) {
            return Err(invalid());
        }
        let edit = text_field(table, "edit")?;
        let has_options = table.contains_key("options");
        let has_from = table.contains_key("options_from");
        if has_options && has_from {
            return Err(invalid());
        }
        let rule = match edit.as_str() {
            "text" => {
                if has_options
                    || has_from
                    || table.contains_key("minimum")
                    || table.contains_key("maximum")
                {
                    return Err(invalid());
                }
                Rule::Text {
                    max_length: optional_usize(table, "max_length")?,
                }
            }
            "boolean" => {
                if has_options
                    || has_from
                    || table.contains_key("max_length")
                    || table.contains_key("minimum")
                    || table.contains_key("maximum")
                {
                    return Err(invalid());
                }
                Rule::Boolean
            }
            "number" => {
                if has_options || has_from || table.contains_key("max_length") {
                    return Err(invalid());
                }
                let minimum = optional_i64(table, "minimum")?;
                let maximum = optional_i64(table, "maximum")?;
                if minimum.is_some_and(|min| maximum.is_some_and(|max| min > max)) {
                    return Err(invalid());
                }
                Rule::Number { minimum, maximum }
            }
            "select" if has_from && !has_options => {
                if table.get("options_from").and_then(toml_edit::Item::as_str) != Some("models")
                    || table.contains_key("max_length")
                    || table.contains_key("minimum")
                    || table.contains_key("maximum")
                {
                    return Err(invalid());
                }
                Rule::Models { allowed: None }
            }
            "readonly" | "document" => {
                if has_options
                    || has_from
                    || table.contains_key("max_length")
                    || table.contains_key("minimum")
                    || table.contains_key("maximum")
                {
                    return Err(invalid());
                }
                if edit == "readonly" {
                    Rule::Readonly
                } else {
                    Rule::Document
                }
            }
            "select" if has_options && !has_from => {
                if table.contains_key("max_length")
                    || table.contains_key("minimum")
                    || table.contains_key("maximum")
                {
                    return Err(invalid());
                }
                Rule::Models {
                    allowed: Some(model_options(table.get("options"))?),
                }
            }
            _ => return Err(invalid()),
        };
        parsed.push(Item {
            key,
            description,
            rule,
        });
    }
    Ok(parsed)
}

pub(crate) fn invalid() -> Error {
    Error::new(
        "invalid_configuration",
        "config-items.toml is missing required fields or mixes options with options_from",
    )
}

fn read_limited(file: std::fs::File) -> Result<String> {
    let mut bytes = Vec::new();
    file.take(MAX_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| invalid())?;
    if bytes.len() > MAX_BYTES {
        return Err(invalid());
    }
    String::from_utf8(bytes).map_err(|_| invalid())
}

fn text_field(table: &toml_edit::Table, key: &str) -> Result<String> {
    table
        .get(key)
        .and_then(toml_edit::Item::as_str)
        .filter(|text| !text.trim().is_empty() && !text.contains('\0'))
        .map(str::to_owned)
        .ok_or_else(invalid)
}

fn optional_usize(table: &toml_edit::Table, key: &str) -> Result<Option<usize>> {
    match table.get(key) {
        None => Ok(None),
        Some(item) => item
            .as_integer()
            .and_then(|value| usize::try_from(value).ok())
            .filter(|value| *value > 0 && *value <= 8192)
            .map(Some)
            .ok_or_else(invalid),
    }
}

fn optional_i64(table: &toml_edit::Table, key: &str) -> Result<Option<i64>> {
    match table.get(key) {
        None => Ok(None),
        Some(item) => item.as_integer().map(Some).ok_or_else(invalid),
    }
}

fn model_options(item: Option<&toml_edit::Item>) -> Result<Vec<ModelReference>> {
    let array = item
        .and_then(toml_edit::Item::as_array)
        .filter(|array| !array.is_empty() && array.len() <= 256)
        .ok_or_else(invalid)?;
    let mut options = Vec::with_capacity(array.len());
    let mut seen = HashSet::new();
    for value in array {
        let table = value.as_inline_table().ok_or_else(invalid)?;
        if table.len() != 2 {
            return Err(invalid());
        }
        let provider = inline_text(table, "provider")?;
        let model = inline_text(table, "model")?;
        let reference = ModelReference { provider, model };
        if !seen.insert(reference.clone()) {
            return Err(invalid());
        }
        options.push(reference);
    }
    Ok(options)
}

fn inline_text(table: &toml_edit::InlineTable, key: &str) -> Result<String> {
    let text = table
        .get(key)
        .and_then(toml_edit::Value::as_str)
        .filter(|text| !text.is_empty() && text.len() <= 256 && !text.contains('\0'))
        .ok_or_else(invalid)?;
    Ok(text.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_file_binds_the_full_non_secret_surface() {
        let items = parse(DEFAULT_ITEMS).unwrap();
        assert_eq!(
            items
                .iter()
                .map(|item| item.key.as_str())
                .collect::<Vec<_>>(),
            [
                "workspace",
                "default_model",
                "reply_model",
                "route_model",
                "clarify_model",
                "summary_model",
                "description_judgment_model",
                "description_model",
                "providers",
                "vad",
                "stt",
                "tts",
                "acp",
                "acp_fallbacks",
                "limits",
            ]
        );
        assert!(matches!(items[0].rule, Rule::Readonly));
        assert!(items.iter().any(|item| matches!(item.rule, Rule::Document)));
        assert!(
            items
                .iter()
                .filter(|item| item.key.ends_with("_model"))
                .all(|item| matches!(item.rule, Rule::Models { allowed: None }))
        );
    }

    #[test]
    fn static_model_tables_and_other_rules_parse_without_string_options() {
        for source in [
            "[[item]]\nkey='theme'\ndescription='Theme'\nedit='select'\noptions=[{provider='test',model='fast'}]\noptions_from='models'\n",
            "[[item]]\nkey='theme'\ndescription='Theme'\nedit='select'\n",
            "[[item]]\nkey='theme'\ndescription='Theme'\nedit='select'\noptions=['浅色','深色']\n",
            "[[item]]\nkey='theme'\ndescription='Theme'\nedit='text'\noptions=[{provider='test',model='fast'}]\n",
            "[[item]]\nkey='theme'\ndescription='Theme'\nedit='number'\noptions_from='models'\n",
            "[[item]]\nkey='theme'\ndescription='Theme'\nedit='boolean'\nminimum=1\n",
            "[[item]]\nkey='workspace'\ndescription='路径'\nedit='readonly'\noptions_from='models'\n",
            "[[item]]\nkey='limits'\ndescription='限制'\nedit='document'\nmaximum=1\n",
            "[[item]]\nkey='reply_model'\ndescription='A'\nedit='select'\noptions_from='models'\n[[item]]\nkey='reply_model'\ndescription='B'\nedit='select'\noptions_from='models'\n",
            "extra=true\n[[item]]\nkey='theme'\ndescription='Theme'\nedit='boolean'\n",
        ] {
            assert!(parse(source).is_err(), "{source}");
        }
        let items = parse(
            "[[item]]\nkey='reply_model'\ndescription='回复'\nedit='select'\noptions=[{provider='test',model='fast'}]\n[[item]]\nkey='limit'\ndescription='上限'\nedit='number'\nminimum=1\nmaximum=9\n[[item]]\nkey='note'\ndescription='备注'\nedit='text'\nmax_length=32\n",
        )
        .unwrap();
        assert_eq!(
            items[0].rule,
            Rule::Models {
                allowed: Some(vec![ModelReference {
                    provider: "test".into(),
                    model: "fast".into()
                }])
            }
        );
        assert!(matches!(
            items[1].rule,
            Rule::Number {
                minimum: Some(1),
                maximum: Some(9)
            }
        ));
        assert!(matches!(
            items[2].rule,
            Rule::Text {
                max_length: Some(32)
            }
        ));
    }

    #[test]
    fn missing_file_uses_the_bundle_and_a_present_file_is_bounded() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(load(dir.path()).unwrap().len(), 15);
        let path = dir.path().join(FILE_NAME);
        std::fs::write(&path, "not toml [[[").unwrap();
        assert!(load(dir.path()).is_err());
        let file = std::fs::File::create(&path).unwrap();
        file.set_len(MAX_BYTES as u64 + 2).unwrap();
        assert!(load(dir.path()).is_err());
    }

    #[test]
    fn untouched_legacy_file_is_interpreted_and_any_other_file_stays() {
        assert_eq!(LEGACY_DEFAULT.len(), 534);
        assert_eq!(LEGACY_DEFAULT.matches("[[item]]").count(), 2);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(FILE_NAME);
        std::fs::write(&path, LEGACY_DEFAULT).unwrap();
        assert_eq!(load(dir.path()).unwrap().len(), 15);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), LEGACY_DEFAULT);
        let custom = "[[item]]\nkey='reply_model'\ndescription='只留一项'\nedit='select'\noptions=[{provider='test',model='fast'}]\n";
        std::fs::write(&path, custom).unwrap();
        let loaded = load(dir.path()).unwrap();
        assert_eq!(loaded.len(), 1);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), custom);
        let mut tweaked = LEGACY_DEFAULT.to_owned();
        tweaked.push('\n');
        std::fs::write(&path, &tweaked).unwrap();
        assert_eq!(load(dir.path()).unwrap().len(), 2);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), tweaked);
    }
}
