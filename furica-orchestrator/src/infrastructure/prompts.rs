//! File access for system and Router prompt templates in the Orchestrator data directory.
use crate::{Error, Result, prompts::render_system};
use std::{io::Read, path::Path};

pub fn load_system(data_dir: &Path, workspace: &Path, max_bytes: usize) -> Result<String> {
    let invalid = || {
        Error::new(
            "invalid_system_prompt",
            "system-prompt.toml must contain exactly one string key named system",
        )
    };
    let mut bytes = Vec::new();
    std::fs::File::open(data_dir.join("system-prompt.toml"))
        .map_err(|_| {
            Error::new(
                "system_prompt_unavailable",
                "could not read system-prompt.toml from the orchestrator data directory",
            )
        })?
        .take(1024 * 1024 + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| invalid())?;
    if bytes.len() > 1024 * 1024 {
        return Err(Error::new(
            "system_prompt_too_large",
            "system-prompt.toml exceeds 1 MiB",
        ));
    }
    let source = String::from_utf8(bytes).map_err(|_| invalid())?;
    let document = source
        .parse::<toml_edit::Document<String>>()
        .map_err(|_| invalid())?;
    if document.iter().count() != 1 {
        return Err(invalid());
    }
    let template = document
        .get("system")
        .and_then(|item| item.as_str())
        .ok_or_else(invalid)?;
    render_system(template, workspace, max_bytes)
}

/// Missing files or scene keys use the caller's built-in template.
pub fn load_router_template(data_dir: &Path, name: &str) -> Result<Option<String>> {
    let file = match std::fs::File::open(data_dir.join("router-prompts.toml")) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(Error::config()),
    };
    let mut bytes = Vec::new();
    file.take(1024 * 1024 + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| Error::config())?;
    if bytes.len() > 1024 * 1024 {
        return Err(Error::config());
    }
    let source = String::from_utf8(bytes).map_err(|_| Error::config())?;
    let document = source
        .parse::<toml_edit::Document<String>>()
        .map_err(|_| Error::config())?;
    document
        .get(name)
        .map(|item| {
            item.as_str()
                .filter(|text| !text.trim().is_empty())
                .map(str::to_owned)
                .ok_or_else(Error::config)
        })
        .transpose()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn example_renders_and_reloading_reads_the_edited_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("system-prompt.toml");
        std::fs::write(&path, include_str!("../../system-prompt.toml")).unwrap();
        let rendered = load_system(dir.path(), Path::new("/work"), 256 * 1024).unwrap();
        assert!(rendered.contains(&crate::prompts::application::timezone_label()));
        assert!(rendered.contains("用户输入时间"));
        assert!(rendered.contains("/work"));
        assert!(!rendered.contains("{{"));
        std::fs::write(path, "system = 'edited'").unwrap();
        assert_eq!(
            load_system(dir.path(), Path::new("/work"), 1024).unwrap(),
            "edited"
        );
    }

    #[test]
    fn missing_malformed_and_non_string_configuration_is_rejected() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(
            load_system(dir.path(), Path::new("/work"), 1024)
                .unwrap_err()
                .code,
            "system_prompt_unavailable"
        );
        for source in [
            "system = '",
            "other = 'text'",
            "system = 42",
            "system = 'text'\nextra = 'unused'",
            "system = 'one'\nsystem = 'two'",
        ] {
            std::fs::write(dir.path().join("system-prompt.toml"), source).unwrap();
            assert_eq!(
                load_system(dir.path(), Path::new("/work"), 1024)
                    .unwrap_err()
                    .code,
                "invalid_system_prompt"
            );
        }
    }

    #[test]
    fn router_overrides_are_optional_and_reread_for_each_request() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(load_router_template(dir.path(), "route").unwrap(), None);
        let path = dir.path().join("router-prompts.toml");
        std::fs::write(&path, "route = 'first'").unwrap();
        assert_eq!(
            load_router_template(dir.path(), "route")
                .unwrap()
                .as_deref(),
            Some("first")
        );
        assert_eq!(load_router_template(dir.path(), "summary").unwrap(), None);
        std::fs::write(&path, "route = 'edited'").unwrap();
        assert_eq!(
            load_router_template(dir.path(), "route")
                .unwrap()
                .as_deref(),
            Some("edited")
        );
    }

    #[test]
    fn invalid_or_oversized_router_files_do_not_fall_back_to_defaults() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("router-prompts.toml");
        for source in ["route = '", "route = 42", "route = '   '"] {
            std::fs::write(&path, source).unwrap();
            assert!(load_router_template(dir.path(), "route").is_err());
        }
        std::fs::write(&path, vec![b' '; 1024 * 1024 + 1]).unwrap();
        assert!(load_router_template(dir.path(), "route").is_err());
        std::fs::write(&path, [0xff]).unwrap();
        assert!(load_router_template(dir.path(), "route").is_err());
    }
}
