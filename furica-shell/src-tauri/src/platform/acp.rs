//! Local tools used by Registry installers.
pub(crate) mod registry;

use std::{env, fs, os::unix::fs::PermissionsExt, path::PathBuf};

fn search_paths() -> Vec<PathBuf> {
    let mut paths: Vec<_> = env::split_paths(&env::var_os("PATH").unwrap_or_default())
        .filter(|p| p.is_absolute())
        .collect();
    if let Some(home) = env::var_os("HOME").map(PathBuf::from) {
        for relative in [".local/bin", ".npm-global/bin", ".volta/bin", ".bun/bin"] {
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
