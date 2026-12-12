//! Discover local ACP entry points without running a shell or starting an agent.
pub(crate) mod registry;

use serde_json::{Value, json};
use std::{env, fs, os::unix::fs::PermissionsExt, path::PathBuf};

pub(crate) fn detect() -> Value {
    detect_in(&search_paths())
}

fn search_paths() -> Vec<PathBuf> {
    let mut paths: Vec<_> = env::split_paths(&env::var_os("PATH").unwrap_or_default())
        .filter(|p| p.is_absolute())
        .collect();
    if let Some(home) = env::var_os("HOME").map(PathBuf::from) {
        for relative in [
            ".local/bin",
            ".opencode/bin",
            ".npm-global/bin",
            ".volta/bin",
            ".bun/bin",
        ] {
            paths.push(home.join(relative));
        }
        let nvm = env::var_os("NVM_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join(".nvm"));
        if let Ok(versions) = fs::read_dir(nvm.join("versions/node")) {
            let mut versions: Vec<_> = versions.flatten().map(|v| v.path().join("bin")).collect();
            versions.sort();
            paths.extend(versions.into_iter().rev());
        }
    }
    paths.extend(["/opt/homebrew/bin", "/usr/local/bin"].map(PathBuf::from));
    paths
}

fn executable(paths: &[PathBuf], binary: &str) -> Option<String> {
    paths
        .iter()
        .filter(|dir| dir.is_absolute())
        .map(|dir| dir.join(binary))
        .find(|p| fs::metadata(p).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0))
        .and_then(|p| p.into_os_string().into_string().ok())
}

fn detect_in(paths: &[PathBuf]) -> Value {
    let mut agents = Vec::new();
    for (name, id, binary, args) in [
        ("Claude", "claude", "claude-agent-acp", &[][..]),
        ("Codex", "codex", "codex-acp", &[]),
        ("Gemini CLI", "gemini", "gemini", &["--acp"]),
        ("OpenCode", "opencode", "opencode", &["acp"]),
    ] {
        let command = executable(paths, binary);
        let present = |name: &str| {
            paths
                .iter()
                .any(|dir| dir.is_absolute() && dir.join(name).is_file())
        };
        let binary_found = command.is_some() || present(binary);
        let installed = binary_found || (binary != id && present(id));
        agents.push(json!({
            "name": name, "agent_id": id, "binary": binary, "args": args,
            "command": command, "installed": installed, "binary_found": binary_found,
        }));
    }
    Value::Array(agents)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn discovery_requires_executable_acp_entry_points() {
        let dir = tempfile::tempdir().unwrap();
        for (name, mode) in [
            ("codex", 0o755),
            ("gemini", 0o644),
            ("opencode", 0o755),
            ("claude-agent-acp", 0o755),
        ] {
            let path = dir.path().join(name);
            fs::write(&path, "not a program").unwrap();
            fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
        }
        let found = detect_in(&[dir.path().into(), dir.path().into()]);
        assert_eq!(found.as_array().unwrap().len(), 4);
        assert_eq!(found[0]["agent_id"], "claude");
        assert!(found[0]["command"].is_string());
        assert_eq!(found[1]["installed"], true);
        assert_eq!(found[1]["binary_found"], false);
        assert!(found[1]["command"].is_null());
        assert_eq!(found[2]["installed"], true);
        assert_eq!(found[2]["binary_found"], true);
        assert!(found[2]["command"].is_null());
        assert_eq!(found[3]["args"], json!(["acp"]));
        let missing = detect_in(&[]);
        assert!(
            missing
                .as_array()
                .unwrap()
                .iter()
                .all(|p| p["installed"] == false && p["command"].is_null())
        );
    }
}
