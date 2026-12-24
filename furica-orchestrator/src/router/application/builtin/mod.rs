//! Synchronous Main tools. Each call returns its result on the current tool exchange.
mod skills;

use super::*;
use crate::{
    configuration::application::{OrchestratorConfig, items},
    infrastructure::config_items,
};
use furica_executor::text_model::ToolDefinition;

pub(super) const NAMES: &[&str] = &[
    "list_config",
    "read_config",
    "edit_config",
    "list_directory",
    "read_file",
    "search_files",
    "skills_list",
    "skill_view",
];

pub(super) fn definitions() -> Vec<ToolDefinition> {
    let key = json!({"type":"string","minLength":1,"maxLength":64});
    let path = json!({"type":"string","minLength":0,"maxLength":4096,"description":"Workspace-relative path. Empty or \".\" is the workspace root."});
    vec![
        tool(
            "list_config",
            "List configuration items with access, effect, pending and the allowed input fields. It does not include the model catalog, saved values or ACP arguments. Use read_config for one item. Workspace, service addresses, ACP command and args are read-only. At most 32 items; truncated marks items left out. Takes no arguments.",
            json!({}),
            json!([]),
        ),
        tool(
            "read_config",
            "Read one listed key, including its saved value, allowed input, access, effect and pending state. For providers, optional target is a provider id or provider/model id. A large provider returns bounded model ids and marks truncation; one model id still returns that model. Secrets appear only as {\"configured\":true|false}.",
            json!({"key": key, "target": {"type":"string","minLength":1,"maxLength":512,"description":"Optional provider id, or provider id/model id."}}),
            json!(["key"]),
        ),
        tool(
            "edit_config",
            "Save one writable key. Send only the fields to change. Model selections are {\"provider\",\"model\"}; null clears an override only when the fallback is allowed. On an existing provider, send id with name, protocol, connect_timeout_ms, version, model, add_model, or remove_model. add_model and remove_model change one model id and keep the rest; a referenced model cannot be removed. Do not replace the provider list or the models array, and do not add or remove a provider. Only stt and tts reject a provider field. Do not send base_url, endpoint, command, args, workspace, or api_key. A hot-published model edit is not pending. Speech, ACP, and other limits reload unless a startup field is still unapplied, in which case they stay pending until restart. channel_capacity and context_max_bytes are saved with effect restart. The running task keeps its model.",
            json!({"key": key, "value": {"description":"Value allowed by the item's edit rule. Null clears a model override."}}),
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
        tool(
            "skills_list",
            "List available skill metadata (name, source, description) from app skills and read-only global ~/.agents/skills, deduplicated with app taking precedence. Does not return skill bodies. Takes no arguments.",
            json!({}),
            json!([]),
        ),
        tool(
            "skill_view",
            "Load one skill body on demand by name. Defaults to app over global; pass optional source (\"app\" or \"global\") or \"<source>:<name>\" to select a specific source.",
            json!({
                "name": {"type":"string","minLength":1,"maxLength":128},
                "source": {"type":"string","enum":["app","global"]}
            }),
            json!(["name"]),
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
                let target = optional_string(&args, "target")?;
                reject_unknown(&args, &["key", "target"])?;
                self.read_config(&key, target.as_deref()).await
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
            "skills_list" => {
                object(args)?;
                self.skills_list().await
            }
            "skill_view" => {
                let name = required_string(&args, "name")?;
                let source = optional_string(&args, "source")?;
                reject_unknown(&args, &["name", "source"])?;
                self.skill_view(&name, source.as_deref()).await
            }
            _ => Err(Error::new("invalid_tool", "unavailable tool")),
        }
    }

    async fn list_config(&self) -> Result<Value> {
        let items = load_config_items(self).await?;
        let (saved, live) = saved_and_live(self).await?;
        items::list(&saved, &live, &items)
    }

    async fn read_config(&self, key: &str, target: Option<&str>) -> Result<Value> {
        let items = load_config_items(self).await?;
        let (saved, live) = saved_and_live(self).await?;
        items::read(&saved, &live, &items, key, target)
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

async fn saved_and_live(router: &Router) -> Result<(OrchestratorConfig, OrchestratorConfig)> {
    let saved = router.saved_configuration().await?;
    let live = router.components.current().config.clone();
    Ok((saved, live))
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

fn optional_string(value: &Value, key: &str) -> Result<Option<String>> {
    match value.get(key) {
        None => Ok(None),
        Some(Value::String(text))
            if !text.is_empty() && text.len() <= 512 && !text.contains('\0') =>
        {
            Ok(Some(text.clone()))
        }
        Some(_) => Err(Error::new("invalid_tool", "invalid tool arguments")),
    }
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
