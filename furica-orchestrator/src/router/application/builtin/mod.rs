//! Synchronous Main tools. Each call returns its result on the current tool exchange.
use super::*;
use crate::{configuration::application::items, infrastructure::config_items};
use furica_executor::text_model::ToolDefinition;

pub(super) const NAMES: &[&str] = &[
    "list_config",
    "read_config",
    "edit_config",
    "list_directory",
    "read_file",
    "search_files",
];

pub(super) fn definitions() -> Vec<ToolDefinition> {
    let key = json!({"type":"string","minLength":1,"maxLength":64});
    let path = json!({"type":"string","minLength":0,"maxLength":4096,"description":"Workspace-relative path. Empty or \".\" is the workspace root."});
    vec![
        tool(
            "list_config",
            "List editable configuration items, their descriptions, edit rules and current options. Secrets are omitted. Takes no arguments.",
            json!({}),
            json!([]),
        ),
        tool(
            "read_config",
            "Read the effective value of one listed configuration key.",
            json!({"key": key}),
            json!(["key"]),
        ),
        tool(
            "edit_config",
            "Validate, save and return the stored value of one listed key. reply_model and route_model take {\"provider\",\"model\"} from the latest list_config options. The running task keeps its model; later tasks use the saved value.",
            json!({"key": key, "value": {"description":"Value allowed by the item's edit rule."}}),
            json!(["key", "value"]),
        ),
        tool(
            "list_directory",
            "List one workspace directory. Paths are relative. Symbolic links are not followed. At most 200 entries are returned.",
            json!({"path": path}),
            json!(["path"]),
        ),
        tool(
            "read_file",
            "Read a UTF-8 text page. offset is the zero-based line and limit defaults to 200, at most 200 lines and 32 KiB. The first page of a longer file is still returned. Does not follow symbolic links.",
            json!({"path": path, "offset": {"type":"integer","minimum":0}, "limit": {"type":"integer","minimum":1,"maximum":200}}),
            json!(["path"]),
        ),
        tool(
            "search_files",
            "Find regular files by file name. pattern is a file-name glob using * and ?, not a path and not file contents. Results are relative and capped.",
            json!({"pattern": {"type":"string","minLength":1,"maxLength":128}}),
            json!(["pattern"]),
        ),
    ]
}

fn tool(name: &str, description: &str, properties: Value, required: Value) -> ToolDefinition {
    ToolDefinition {
        name: name.to_owned(),
        description: Some(description.to_owned()),
        parameters: json!({
            "type": "object",
            "properties": properties,
            "required": required,
            "additionalProperties": false
        }),
    }
}

impl Router {
    pub(super) async fn builtin(self: &Arc<Self>, name: &str, args: Value) -> Result<Value> {
        match name {
            "list_config" => {
                object(args)?;
                self.list_config().await
            }
            "read_config" => {
                let key = required_string(&args, "key")?;
                reject_unknown(&args, &["key"])?;
                self.read_config(&key).await
            }
            "edit_config" => {
                let key = required_string(&args, "key")?;
                let value = args
                    .get("value")
                    .cloned()
                    .ok_or_else(|| Error::new("invalid_tool", "invalid tool arguments"))?;
                reject_unknown(&args, &["key", "value"])?;
                self.edit_config(key, value).await
            }
            "list_directory" => {
                let path = required_string(&args, "path")?;
                reject_unknown(&args, &["path"])?;
                self.workspace(move |root, database| {
                    crate::workspace::list_directory(&root, &database, &path)
                })
                .await
            }
            "read_file" => {
                let path = required_string(&args, "path")?;
                let offset = optional_u64(&args, "offset")?;
                let limit = optional_u64(&args, "limit")?;
                reject_unknown(&args, &["path", "offset", "limit"])?;
                self.workspace(move |root, database| {
                    crate::workspace::read_file(&root, &database, &path, offset, limit)
                })
                .await
            }
            "search_files" => {
                let pattern = required_string(&args, "pattern")?;
                reject_unknown(&args, &["pattern"])?;
                self.workspace(move |root, database| {
                    crate::workspace::search_files(&root, &database, &pattern)
                })
                .await
            }
            _ => Err(Error::new("invalid_tool", "unavailable tool")),
        }
    }

    async fn list_config(&self) -> Result<Value> {
        let items = load_config_items(self).await?;
        let current = self.components.current();
        items::list(&current.config.models, &items)
    }

    async fn read_config(&self, key: &str) -> Result<Value> {
        let items = load_config_items(self).await?;
        let current = self.components.current();
        items::read(&current.config.models, &items, key)
    }

    async fn edit_config(self: &Arc<Self>, key: String, value: Value) -> Result<Value> {
        self.commit_model_edit(key, value).await
    }

    async fn workspace<T>(&self, operation: T) -> Result<Value>
    where
        T: FnOnce(std::path::PathBuf, std::path::PathBuf) -> Result<Value> + Send + 'static,
    {
        let root = self.components.current().config.workspace.clone();
        let database = self.config_store.path().to_owned();
        tokio::task::spawn_blocking(move || operation(root, database))
            .await
            .map_err(|_| Error::new("invalid_tool", "workspace tool failed"))?
    }
}

async fn load_config_items(router: &Router) -> Result<Vec<items::Item>> {
    let directory = router.config_store.directory().to_owned();
    tokio::task::spawn_blocking(move || config_items::load(&directory))
        .await
        .map_err(|_| config_items::invalid())?
}

fn object(value: Value) -> Result<()> {
    if value.as_object().is_some_and(|object| object.is_empty()) {
        Ok(())
    } else {
        Err(Error::new("invalid_tool", "invalid tool arguments"))
    }
}

fn required_string(value: &Value, key: &str) -> Result<String> {
    value
        .get(key)
        .and_then(Value::as_str)
        .filter(|text| !text.contains('\0'))
        .map(str::to_owned)
        .ok_or_else(|| Error::new("invalid_tool", "invalid tool arguments"))
}

fn optional_u64(value: &Value, key: &str) -> Result<Option<u64>> {
    match value.get(key) {
        None => Ok(None),
        Some(Value::Number(number)) => number
            .as_u64()
            .map(Some)
            .ok_or_else(|| Error::new("invalid_tool", "invalid tool arguments")),
        Some(_) => Err(Error::new("invalid_tool", "invalid tool arguments")),
    }
}

fn reject_unknown(value: &Value, keys: &[&str]) -> Result<()> {
    let object = value
        .as_object()
        .ok_or_else(|| Error::new("invalid_tool", "invalid tool arguments"))?;
    if object.keys().all(|key| keys.contains(&key.as_str())) {
        Ok(())
    } else {
        Err(Error::new("invalid_tool", "invalid tool arguments"))
    }
}
