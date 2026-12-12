//! Stage one release at a time. Existing configurations keep their previous executable.
use super::super::{executable, search_paths};
use super::{Artifact, Client, Entry, Result};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File},
    io::{self, Read},
    os::unix::fs::{PermissionsExt, symlink},
    path::{Component, Path, PathBuf},
    process::{Command, Stdio},
};

fn tool(name: &str) -> Result<PathBuf> {
    executable(&search_paths(), name)
        .map(PathBuf::from)
        .ok_or_else(|| format!("未找到 {name}，请安装后重试。").into())
}

fn run(cmd: &mut Command) -> Result<()> {
    let output = cmd.stdin(Stdio::null()).stdout(Stdio::null()).output()?;
    if !output.status.success() {
        let message = String::from_utf8_lossy(&output.stderr);
        return Err(format!(
            "{} {}\n{}",
            cmd.get_program().to_string_lossy(),
            output.status,
            message.chars().take(2048).collect::<String>()
        )
        .into());
    }
    Ok(())
}

fn relative(path: &str) -> Result<&Path> {
    let path = Path::new(path);
    if path
        .components()
        .any(|c| !matches!(c, Component::Normal(_) | Component::CurDir))
    {
        return Err("无效的 Registry 文件路径".into());
    }
    Ok(path)
}

fn binary(client: &Client, dir: &Path, artifact: &Artifact) -> Result<PathBuf> {
    let url = artifact.archive.as_deref().ok_or("缺少下载地址")?;
    let target = relative(artifact.cmd.as_deref().ok_or("缺少启动文件")?)?;
    let response = client.get(url).send()?.error_for_status()?;
    unpack(dir, artifact, url, target, response)
}

fn unpack(
    dir: &Path,
    artifact: &Artifact,
    url: &str,
    target: &Path,
    response: impl Read,
) -> Result<PathBuf> {
    let mut archive = tempfile::NamedTempFile::new_in(dir)?;
    const LIMIT: u64 = 1024 * 1024 * 1024;
    if io::copy(&mut response.take(LIMIT + 1), &mut archive)? > LIMIT {
        return Err("Agent 下载文件超过 1 GiB".into());
    }
    if let Some(expected) = &artifact.sha256 {
        let mut hash = Sha256::new();
        io::copy(&mut File::open(archive.path())?, &mut hash)?;
        if !format!("{:x}", hash.finalize()).eq_ignore_ascii_case(expected) {
            return Err("Agent 文件 SHA-256 校验失败".into());
        }
    }
    let payload = dir.join("payload");
    fs::create_dir(&payload)?;
    let path = reqwest::Url::parse(url)?;
    if [".zip", ".tar.gz", ".tgz", ".tar.bz2", ".tbz2"]
        .iter()
        .any(|ext| path.path().ends_with(ext))
    {
        run(Command::new("/usr/bin/tar")
            .args(["-x", "--no-same-owner", "-f"])
            .arg(archive.path())
            .arg("-C")
            .arg(&payload))?;
    } else {
        fs::create_dir_all(payload.join(target).parent().ok_or("无效的启动文件")?)?;
        archive.persist(payload.join(target))?;
    }
    let file = payload.join(target);
    if !file.is_file() || !file.canonicalize()?.starts_with(payload.canonicalize()?) {
        return Err("下载包中未找到有效的启动文件".into());
    }
    fs::set_permissions(&file, fs::Permissions::from_mode(0o755))?;
    Ok(Path::new("payload").join(target))
}

fn package<'a>(artifact: &'a Artifact, suffix: &str) -> Result<(&'a str, &'a str)> {
    let spec = artifact.package.as_deref().ok_or("缺少软件包名称")?;
    let name = spec.strip_suffix(suffix).ok_or("软件包版本与目录不一致")?;
    let valid = |s: &str| {
        s.starts_with(|c: char| c.is_ascii_alphanumeric())
            && s.bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"-_.".contains(&c))
    };
    if !valid(name)
        && !name
            .strip_prefix('@')
            .and_then(|s| s.split_once('/'))
            .is_some_and(|(scope, pkg)| valid(scope) && valid(pkg))
    {
        return Err("无效的软件包名称".into());
    }
    Ok((spec, name))
}

fn npm(dir: &Path, artifact: &Artifact, version: &str) -> Result<PathBuf> {
    let (spec, name) = package(artifact, &format!("@{version}"))?;
    let npm = tool("npm")?;
    let paths = std::env::join_paths(search_paths())?;
    run(Command::new(npm)
        .current_dir(dir)
        .env("PATH", paths)
        .args([
            "install",
            "--no-audit",
            "--no-fund",
            "--no-save",
            "--fetch-retries=1",
            "--prefix",
        ])
        .arg(dir)
        .arg(spec))?;
    let pkg = Path::new("node_modules").join(name);
    let manifest: Value =
        serde_json::from_reader(File::open(dir.join(&pkg).join("package.json"))?)?;
    let bin = &manifest["bin"];
    let short = name.rsplit('/').next().unwrap_or(name);
    let target = bin
        .as_str()
        .or_else(|| bin[short].as_str())
        .or_else(|| {
            let bins = bin.as_object()?;
            let first = bins.values().next()?;
            bins.values().all(|b| b == first).then_some(first)?.as_str()
        })
        .ok_or("软件包未指定唯一可执行入口")?;
    let path = pkg.join(relative(target)?);
    if !dir.join(&path).is_file() {
        return Err("未找到 npm 启动文件".into());
    }
    // Furica puts the launcher's directory first on PATH, even when opened from Finder.
    symlink(tool("node")?, dir.join("node"))?;
    Ok(path)
}

pub(super) fn prepare(client: &Client, root: &Path, entry: &Entry) -> Result<Value> {
    let id = &entry.id;
    let version = &entry.version;
    if !id.starts_with(|c: char| c.is_ascii_lowercase())
        || !id
            .bytes()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-')
        || version.split('.').count() != 3
        || !version.split('.').all(|s| s.parse::<u32>().is_ok())
    {
        return Err("无效的 Registry ID 或版本".into());
    }
    let (kind, artifact) = entry.source().ok_or("当前平台没有可用的版本")?;
    let parent = root.join(id);
    let release = parent.join(version);
    let command = release.join("launch");
    if !command.is_file() {
        fs::create_dir_all(&parent)?;
        let stage = tempfile::tempdir_in(&parent)?;
        let dir = stage.path();
        let mut args = Vec::new();
        for (key, value) in &artifact.env {
            if key.is_empty() || key.starts_with('-') || key.contains('=') {
                return Err("无效的环境变量名称".into());
            }
            args.push(format!("{key}={value}"));
        }
        match kind {
            "binary" => args.push(
                release
                    .join(binary(client, dir, artifact)?)
                    .to_string_lossy()
                    .into_owned(),
            ),
            "npx" => args.push(
                release
                    .join(npm(dir, artifact, version)?)
                    .to_string_lossy()
                    .into_owned(),
            ),
            "uvx" => {
                let (spec, name) = package(artifact, &format!("=={version}"))?;
                args.push(tool("uvx")?.to_string_lossy().into_owned());
                args.extend(["--from".to_owned(), spec.to_owned(), name.to_owned()]);
            }
            _ => unreachable!(),
        }
        args.extend(artifact.args.clone());
        // Use literal argv, including environment defaults. No shell evaluation.
        symlink("/usr/bin/env", dir.join("launch"))?;
        fs::write(dir.join("args.json"), serde_json::to_vec(&args)?)?;
        fs::rename(dir, &release)?;
    }
    let args: Vec<String> = serde_json::from_reader(File::open(release.join("args.json"))?)?;
    let mut config =
        json!({"agent_id": format!("registry:{id}"), "command": command, "args": args});
    if kind == "uvx" {
        config["handshake_timeout_ms"] = json!(120_000);
    }
    Ok(config)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_entry_with_spaces_is_checked_before_use() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let dir = tmp.path();
        let target = relative("./sample tool")?;
        fs::write(dir.join(target), b"test payload")?;
        let zip = Command::new("/usr/bin/tar")
            .current_dir(dir)
            .args(["--format=zip", "-cf", "-"])
            .arg(target)
            .output()?;
        assert!(zip.status.success(), "{zip:?}");
        let url = "https://example.org/demo.zip";
        let mut artifact: Artifact = serde_json::from_value(json!({"sha256":"invalid"}))?;
        assert!(unpack(dir, &artifact, url, target, &zip.stdout[..]).is_err());
        assert!(!dir.join("payload").exists());
        artifact.sha256 = Some(format!("{:x}", Sha256::digest(&zip.stdout)));
        let path = unpack(dir, &artifact, url, target, &zip.stdout[..])?;
        assert_eq!(fs::read(dir.join(&path))?, b"test payload");
        assert_ne!(
            fs::metadata(dir.join(path))?.permissions().mode() & 0o111,
            0
        );
        Ok(())
    }

    #[test]
    fn rejects_external_paths_and_unpinned_packages() {
        for bad in ["/tmp/tool", "../bin/tool", "dir/../../bin"] {
            assert!(relative(bad).is_err());
        }
        for bad in ["test@latest", "test@2.0.0", "--bad@1.0.0", "../test@1.0.0"] {
            let artifact: Artifact = serde_json::from_value(json!({"package":bad})).unwrap();
            assert!(package(&artifact, "@1.0.0").is_err());
        }
    }
}
