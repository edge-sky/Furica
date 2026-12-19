//! Relative workspace reads. Symbolic links are not followed.
use crate::{Error, Result};
use rustix::fs::{AtFlags, Dir, FileType, Mode, OFlags};
use serde_json::{Value, json};
use std::{
    ffi::CStr,
    fs::File,
    io::Read,
    os::fd::{AsFd, BorrowedFd, OwnedFd},
    path::{Component, Path, PathBuf},
};

const MAX_ENTRIES: usize = 200;
const MAX_LIST_VISITS: usize = 2_000;
const MAX_RESULTS: usize = 100;
const MAX_VISITS: usize = 4_000;
const MAX_DEPTH: usize = 8;
const MAX_LINES: u64 = 200;
const MAX_LINE_BYTES: usize = 4 * 1024;
const MAX_READ_BYTES: usize = 32 * 1024;
const MAX_SCAN_BYTES: usize = 1024 * 1024;

pub(crate) fn list_directory(root: &Path, database: &Path, path: &str) -> Result<Value> {
    let workspace = open_workspace(root, database)?;
    let relative = normalize(path)?;
    let fd = open_relative(workspace.fd.as_fd(), &relative, true)?;
    let mut directory = Dir::new(fd).map_err(|_| unavailable())?;
    let mut entries = Vec::new();
    let mut visits = 0usize;
    let mut truncated = false;
    while let Some(item) = directory.read() {
        visits += 1;
        if visits > MAX_LIST_VISITS {
            truncated = true;
            break;
        }
        let Ok(entry) = item else {
            truncated = true;
            break;
        };
        let Some(name) = entry_name(entry.file_name()) else {
            continue;
        };
        if name == "." || name == ".." {
            continue;
        }
        let same = same_file(
            directory.fd().map_err(|_| unavailable())?,
            entry.file_name(),
            entry.ino(),
            &workspace.concealed_ids,
        );
        if concealed(&workspace, &relative, &name, same) {
            continue;
        }
        if entries.len() == MAX_ENTRIES {
            truncated = true;
            break;
        }
        let kind = classify(
            directory.fd().map_err(|_| unavailable())?,
            entry.file_name(),
            entry.file_type(),
        );
        entries.push(json!({"name": name, "kind": kind_name(kind)}));
    }
    entries.sort_by(|left, right| left["name"].as_str().cmp(&right["name"].as_str()));
    Ok(json!({"path": display_path(path), "entries": entries, "truncated": truncated}))
}

pub(crate) fn read_file(
    root: &Path,
    database: &Path,
    path: &str,
    offset: Option<u64>,
    limit: Option<u64>,
) -> Result<Value> {
    let offset = offset.unwrap_or(0);
    let limit = limit.unwrap_or(MAX_LINES);
    if limit == 0 || limit > MAX_LINES {
        return Err(Error::new("invalid_tool", "invalid tool arguments"));
    }
    let workspace = open_workspace(root, database)?;
    let relative = normalize(path)?;
    if concealed_path(&workspace, &relative) {
        return Err(missing());
    }
    let fd = open_relative(workspace.fd.as_fd(), &relative, false)?;
    if same_open_file(&fd, &workspace.concealed_ids) {
        return Err(missing());
    }
    let page = read_page(File::from(fd), offset, limit)?;
    Ok(json!({
        "path": display_path(path),
        "offset": offset,
        "lines": page.lines,
        "truncated": page.truncated
    }))
}

pub(crate) fn search_files(root: &Path, database: &Path, pattern: &str) -> Result<Value> {
    validate_pattern(pattern)?;
    let workspace = open_workspace(root, database)?;
    let mut matches = Vec::new();
    let mut visits = 0usize;
    let mut truncated = false;
    let mut pending = vec![(String::new(), 0usize)];
    while let Some((prefix, depth)) = pending.pop() {
        if visits >= MAX_VISITS || matches.len() >= MAX_RESULTS {
            truncated = true;
            break;
        }
        let Ok(fd) = open_relative(workspace.fd.as_fd(), &prefix, true) else {
            continue;
        };
        let Ok(mut directory) = Dir::new(fd) else {
            continue;
        };
        visits += 1;
        let mut children = Vec::new();
        while let Some(item) = directory.read() {
            visits += 1;
            if visits > MAX_VISITS {
                truncated = true;
                break;
            }
            let Ok(entry) = item else {
                truncated = true;
                break;
            };
            let Some(name) = entry_name(entry.file_name()) else {
                continue;
            };
            if name == "." || name == ".." {
                continue;
            }
            let relative = if prefix.is_empty() {
                name.clone()
            } else {
                format!("{prefix}/{name}")
            };
            let parent = directory.fd().map_err(|_| unavailable())?;
            let same = same_file(
                parent,
                entry.file_name(),
                entry.ino(),
                &workspace.concealed_ids,
            );
            if concealed(&workspace, &prefix, &name, same) {
                continue;
            }
            let kind = classify(parent, entry.file_name(), entry.file_type());
            if kind == FileType::Symlink {
                continue;
            }
            if kind == FileType::Directory {
                if depth + 1 < MAX_DEPTH {
                    children.push((relative, depth + 1));
                } else {
                    truncated = true;
                }
            } else if kind == FileType::RegularFile && glob_match(pattern, &name) {
                matches.push(relative);
                if matches.len() >= MAX_RESULTS {
                    truncated = true;
                    break;
                }
            }
        }
        if truncated && (visits > MAX_VISITS || matches.len() >= MAX_RESULTS) {
            break;
        }
        pending.extend(children);
    }
    matches.sort();
    Ok(json!({"pattern": pattern, "matches": matches, "truncated": truncated}))
}

struct Workspace {
    fd: OwnedFd,
    /// File name of the configuration database, compared without ASCII case.
    database_name: String,
    /// Directory of the database relative to the workspace. `Some("")` is the workspace root.
    /// `None` means the database is outside the workspace, so only inode checks apply.
    database_dir: Option<String>,
    /// Inodes of the database, its sidecar files, and the lock file. Symlinks are omitted.
    concealed_ids: Vec<FileId>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct FileId {
    dev: u64,
    ino: u64,
}

fn open_workspace(root: &Path, database: &Path) -> Result<Workspace> {
    let canonical = std::fs::canonicalize(root).map_err(|_| unavailable())?;
    let fd = open_directory(&canonical)?;
    let database = canonical_leaf(database);
    let database_name = database
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("")
        .to_owned();
    let concealed_ids = concealed_ids(&database, &database_name);
    Ok(Workspace {
        fd,
        database_name,
        database_dir: database_directory(&canonical, &database),
        concealed_ids,
    })
}

fn open_directory(path: &Path) -> Result<OwnedFd> {
    // macOS rejects O_NOFOLLOW together with O_NOFOLLOW_ANY. The latter covers
    // every component of this absolute directory path.
    #[cfg(target_os = "macos")]
    let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC | OFlags::NOFOLLOW_ANY;
    #[cfg(not(target_os = "macos"))]
    let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC | OFlags::NOFOLLOW;
    rustix::fs::open(path, flags, Mode::empty()).map_err(|_| unavailable())
}

fn canonical_leaf(path: &Path) -> PathBuf {
    path.parent()
        .and_then(|parent| std::fs::canonicalize(parent).ok())
        .map(|parent| parent.join(path.file_name().unwrap_or_default()))
        .unwrap_or_else(|| path.to_path_buf())
}

fn same_open_file(fd: &OwnedFd, concealed: &[FileId]) -> bool {
    !concealed.is_empty()
        && rustix::fs::fstat(fd).is_ok_and(|stat| concealed.contains(&file_id(&stat)))
}

fn normalize(raw: &str) -> Result<String> {
    if raw.len() > 4096 || raw.contains('\0') || Path::new(raw).is_absolute() {
        return Err(escaped());
    }
    let mut parts = Vec::new();
    for component in Path::new(raw).components() {
        match component {
            Component::Normal(name) => {
                let Some(name) = name.to_str() else {
                    return Err(escaped());
                };
                parts.push(name.to_owned());
            }
            Component::CurDir => {}
            Component::ParentDir => {
                if parts.pop().is_none() {
                    return Err(escaped());
                }
            }
            Component::RootDir | Component::Prefix(_) => return Err(escaped()),
        }
    }
    Ok(parts.join("/"))
}

fn open_relative(root: BorrowedFd<'_>, relative: &str, directory: bool) -> Result<OwnedFd> {
    let parts: Vec<&str> = if relative.is_empty() {
        Vec::new()
    } else {
        relative.split('/').collect()
    };
    if parts.is_empty() {
        return if directory {
            duplicate_directory(root)
        } else {
            Err(Error::new(
                "invalid_path",
                "only a regular file can be read",
            ))
        };
    }
    let last = parts.len() - 1;
    let mut current = open_child(root, parts[0], last != 0 || directory)?;
    for (index, name) in parts.iter().enumerate().skip(1) {
        current = open_child(current.as_fd(), name, index != last || directory)?;
    }
    if !directory {
        ensure_regular(&current)?;
    }
    Ok(current)
}

fn duplicate_directory(dir: BorrowedFd<'_>) -> Result<OwnedFd> {
    open_child(dir, ".", true)
}

fn open_child(dir: BorrowedFd<'_>, name: &str, directory: bool) -> Result<OwnedFd> {
    rustix::fs::openat(dir, name, open_flags(directory), Mode::empty())
        .map_err(|error| map_open(error, directory))
}

fn open_flags(directory: bool) -> OFlags {
    // Each component is opened from its parent descriptor, so O_NOFOLLOW on that
    // component rejects a symlink planted in place of an intermediate directory.
    let mut flags = OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NOFOLLOW;
    if directory {
        flags |= OFlags::DIRECTORY;
    } else {
        flags |= OFlags::NONBLOCK;
    }
    flags
}

fn ensure_regular(fd: &OwnedFd) -> Result<()> {
    let stat = rustix::fs::fstat(fd).map_err(|_| unavailable())?;
    if FileType::from_raw_mode(stat.st_mode) == FileType::RegularFile {
        Ok(())
    } else {
        Err(Error::new(
            "invalid_path",
            "only a regular file can be read",
        ))
    }
}

fn classify(dir: BorrowedFd<'_>, name: &CStr, hinted: FileType) -> FileType {
    if hinted != FileType::Unknown {
        return hinted;
    }
    rustix::fs::statat(dir, name, AtFlags::SYMLINK_NOFOLLOW)
        .map(|stat| FileType::from_raw_mode(stat.st_mode))
        .unwrap_or(FileType::Unknown)
}

fn kind_name(kind: FileType) -> &'static str {
    match kind {
        FileType::Directory => "directory",
        FileType::RegularFile => "file",
        FileType::Symlink => "symlink",
        _ => "other",
    }
}

fn entry_name(name: &CStr) -> Option<String> {
    let name = name.to_str().ok()?;
    if name.len() > 1024 {
        None
    } else {
        Some(name.to_owned())
    }
}

fn same_file(dir: BorrowedFd<'_>, name: &CStr, ino: u64, concealed: &[FileId]) -> bool {
    if concealed.is_empty() || (ino != 0 && !concealed.iter().any(|id| id.ino == ino)) {
        return false;
    }
    rustix::fs::statat(dir, name, AtFlags::SYMLINK_NOFOLLOW)
        .is_ok_and(|stat| concealed.contains(&file_id(&stat)))
}

fn file_id(stat: &rustix::fs::Stat) -> FileId {
    FileId {
        dev: stat.st_dev as u64,
        ino: stat.st_ino,
    }
}

fn concealed(workspace: &Workspace, parent: &str, name: &str, same: bool) -> bool {
    same || name_in_store(workspace, parent, name)
}

fn concealed_path(workspace: &Workspace, relative: &str) -> bool {
    if relative.is_empty() {
        return false;
    }
    let (parent, name) = relative.rsplit_once('/').unwrap_or(("", relative));
    name_in_store(workspace, parent, name)
}

/// Name checks apply only in the database directory. Inodes hide hard links anywhere.
fn name_in_store(workspace: &Workspace, parent: &str, name: &str) -> bool {
    workspace.database_dir.as_deref() == Some(parent)
        && protected_name(name, &workspace.database_name)
}

fn protected_name(name: &str, database: &str) -> bool {
    !database.is_empty()
        && (name.eq_ignore_ascii_case(database)
            || name.eq_ignore_ascii_case(".host.lock.sqlite3")
            || sidecar_name(name, database))
}

fn sidecar_name(name: &str, database: &str) -> bool {
    let name = name.as_bytes();
    let database = database.as_bytes();
    name.len() > database.len()
        && name[database.len()] == b'-'
        && name[..database.len()].eq_ignore_ascii_case(database)
}

fn database_directory(root: &Path, database: &Path) -> Option<String> {
    let parent = database.parent()?;
    let relative = parent.strip_prefix(root).ok()?;
    let mut parts = Vec::new();
    for component in relative.components() {
        match component {
            Component::Normal(name) => parts.push(name.to_str()?.to_owned()),
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => return None,
        }
    }
    Some(parts.join("/"))
}

fn concealed_ids(database: &Path, database_name: &str) -> Vec<FileId> {
    // A fixed set of lstats. Walking this directory would bypass the list and
    // read limits whenever the database lives in the workspace.
    let mut ids = Vec::new();
    if database_name.is_empty() {
        return ids;
    }
    remember(&mut ids, database);
    let Some(parent) = database.parent() else {
        return ids;
    };
    for suffix in ["-wal", "-shm", "-journal"] {
        remember(&mut ids, &parent.join(format!("{database_name}{suffix}")));
    }
    remember(&mut ids, &parent.join(".host.lock.sqlite3"));
    ids
}

fn remember(ids: &mut Vec<FileId>, path: &Path) {
    if let Ok(stat) = rustix::fs::lstat(path) {
        push_regular(ids, &stat);
    }
}

fn push_regular(ids: &mut Vec<FileId>, stat: &rustix::fs::Stat) {
    if FileType::from_raw_mode(stat.st_mode) != FileType::RegularFile {
        return;
    }
    let id = file_id(stat);
    if !ids.contains(&id) {
        ids.push(id);
    }
}

struct Page {
    lines: Vec<String>,
    truncated: bool,
}

struct LineBuf {
    text: String,
    pending: Vec<u8>,
    discard: bool,
}

impl LineBuf {
    fn push(&mut self, byte: u8) -> Result<bool> {
        if self.discard {
            return Ok(false);
        }
        self.pending.push(byte);
        match std::str::from_utf8(&self.pending) {
            Ok(text) => {
                if self.text.len() + text.len() > MAX_LINE_BYTES {
                    self.discard = true;
                    self.pending.clear();
                    return Ok(true);
                }
                self.text.push_str(text);
                self.pending.clear();
                Ok(false)
            }
            Err(error) if error.error_len().is_none() && self.pending.len() < 4 => Ok(false),
            Err(_) => Err(Error::new("invalid_path", "file is not valid UTF-8")),
        }
    }

    fn finish(&mut self) -> Result<String> {
        if !self.pending.is_empty() {
            return Err(Error::new("invalid_path", "file is not valid UTF-8"));
        }
        if self.text.ends_with('\r') {
            self.text.pop();
        }
        Ok(std::mem::take(&mut self.text))
    }
}

enum Step {
    Continue,
    Filled,
    Stop,
}

fn read_page(mut file: File, offset: u64, limit: u64) -> Result<Page> {
    let mut scanned = 0usize;
    let mut index = 0u64;
    let mut lines = Vec::new();
    let mut bytes = 0usize;
    let mut truncated = false;
    let mut line = LineBuf {
        text: String::new(),
        pending: Vec::new(),
        discard: false,
    };
    let mut page_full = false;
    let mut buf = [0u8; 8192];
    let mut eof = false;
    loop {
        if scanned >= MAX_SCAN_BYTES {
            break;
        }
        let room = (MAX_SCAN_BYTES - scanned).min(buf.len());
        let read = file.read(&mut buf[..room]).map_err(|_| unavailable())?;
        if read == 0 {
            eof = true;
            break;
        }
        scanned += read;
        for &byte in &buf[..read] {
            if page_full {
                return Ok(Page {
                    lines,
                    truncated: true,
                });
            }
            if byte == b'\n' {
                match take_line(&mut line, &mut index, &mut lines, &mut bytes, offset, limit)? {
                    Step::Continue => {}
                    Step::Filled => page_full = true,
                    Step::Stop => {
                        return Ok(Page {
                            lines,
                            truncated: true,
                        });
                    }
                }
                line.discard = false;
            } else if line.push(byte)? && index >= offset {
                let text = line.finish()?;
                if lines.len() as u64 == limit
                    || (bytes.saturating_add(text.len()) > MAX_READ_BYTES && !lines.is_empty())
                {
                    return Ok(Page {
                        lines,
                        truncated: true,
                    });
                }
                lines.push(text);
                return Ok(Page {
                    lines,
                    truncated: true,
                });
            }
        }
    }
    if page_full {
        return Ok(Page { lines, truncated });
    }
    if !line.text.is_empty() || !line.pending.is_empty() || line.discard {
        if line.discard && index >= offset && lines.len() as u64 == limit {
            return Ok(Page {
                lines,
                truncated: true,
            });
        }
        match take_line(&mut line, &mut index, &mut lines, &mut bytes, offset, limit)? {
            Step::Stop => truncated = true,
            // The last line completed an exact page and the file ended with it.
            Step::Filled => {}
            Step::Continue => {}
        }
    }
    if !eof && lines.is_empty() && index < offset {
        return Err(Error::new(
            "invalid_path",
            "file is too large to read at this offset",
        ));
    }
    if !eof {
        truncated = true;
    }
    Ok(Page { lines, truncated })
}

fn take_line(
    line: &mut LineBuf,
    index: &mut u64,
    lines: &mut Vec<String>,
    bytes: &mut usize,
    offset: u64,
    limit: u64,
) -> Result<Step> {
    let text = line.finish()?;
    if *index < offset {
        *index += 1;
        return Ok(Step::Continue);
    }
    if lines.len() as u64 == limit {
        return Ok(Step::Stop);
    }
    if bytes.saturating_add(text.len()) > MAX_READ_BYTES && !lines.is_empty() {
        return Ok(Step::Stop);
    }
    *bytes += text.len();
    lines.push(text);
    *index += 1;
    if lines.len() as u64 == limit || *bytes >= MAX_READ_BYTES {
        Ok(Step::Filled)
    } else {
        Ok(Step::Continue)
    }
}

fn validate_pattern(pattern: &str) -> Result<()> {
    if pattern.is_empty()
        || pattern.len() > 128
        || pattern.contains(['/', '\\', '\0'])
        || pattern.contains("..")
    {
        Err(Error::new(
            "invalid_tool",
            "search pattern must be a file name",
        ))
    } else {
        Ok(())
    }
}

fn glob_match(pattern: &str, name: &str) -> bool {
    let pattern: Vec<char> = pattern.chars().collect();
    let name: Vec<char> = name.chars().collect();
    let mut previous = vec![false; name.len() + 1];
    previous[0] = true;
    for token in pattern {
        let mut current = vec![false; name.len() + 1];
        if token == '*' {
            current[0] = previous[0];
            for (index, character) in name.iter().enumerate() {
                current[index + 1] = previous[index + 1] || (*character != '/' && current[index]);
            }
        } else {
            for (index, character) in name.iter().enumerate() {
                let matches = *character != '/' && (token == '?' || token == *character);
                current[index + 1] = matches && previous[index];
            }
        }
        previous = current;
    }
    previous[name.len()]
}

fn display_path(path: &str) -> String {
    let trimmed = path.trim();
    if trimmed.is_empty() || trimmed == "." {
        ".".to_owned()
    } else {
        trimmed.trim_end_matches('/').to_owned()
    }
}

fn map_open(error: rustix::io::Errno, directory: bool) -> Error {
    if error == rustix::io::Errno::NOENT {
        missing()
    } else if error == rustix::io::Errno::LOOP {
        Error::new("invalid_path", "symbolic links are not followed")
    } else if directory && (error == rustix::io::Errno::NOTDIR || error == rustix::io::Errno::ISDIR)
    {
        Error::new("invalid_path", "path is not a directory")
    } else if !directory {
        Error::new("invalid_path", "only a regular file can be read")
    } else {
        unavailable()
    }
}

fn missing() -> Error {
    Error::new("not_found", "path does not exist")
}
fn escaped() -> Error {
    Error::new("invalid_path", "path must stay inside the workspace")
}
fn unavailable() -> Error {
    Error::new("invalid_path", "workspace is unavailable")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chinese_pages_stay_inside_the_workspace_and_skip_the_config_store() {
        let root = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        std::fs::write(outside.path().join("secret.txt"), "secret").unwrap();
        let notes = root.path().join("笔记");
        std::fs::create_dir(&notes).unwrap();
        std::fs::write(notes.join("说明.txt"), "第一行\n第二行\n第三行\n").unwrap();
        let database = root.path().join("configuration.sqlite3");
        std::fs::write(&database, "secret-db").unwrap();
        std::fs::write(database.with_file_name("configuration.sqlite3-wal"), "wal").unwrap();
        std::fs::hard_link(&database, root.path().join("hidden-db")).unwrap();
        std::os::unix::fs::symlink(&database, root.path().join("db-link")).unwrap();
        std::os::unix::fs::symlink(outside.path().join("secret.txt"), root.path().join("leak"))
            .unwrap();
        std::os::unix::fs::symlink(outside.path(), root.path().join("outside")).unwrap();
        std::process::Command::new("mkfifo")
            .arg(root.path().join("pipe"))
            .status()
            .unwrap();
        let real = root.path().join("real");
        std::fs::create_dir(&real).unwrap();
        std::fs::write(real.join("inside.txt"), "inside").unwrap();
        std::os::unix::fs::symlink(&real, root.path().join("jump")).unwrap();

        let listed = list_directory(root.path(), &database, ".").unwrap();
        let names = listed["entries"]
            .as_array()
            .unwrap()
            .iter()
            .map(|entry| entry["name"].as_str().unwrap().to_owned())
            .collect::<Vec<_>>();
        assert_eq!(
            names,
            ["db-link", "jump", "leak", "outside", "pipe", "real", "笔记"]
        );
        assert!(!listed.to_string().contains("configuration.sqlite3"));
        assert!(!names.iter().any(|name| name == "hidden-db"));

        let page = read_file(root.path(), &database, "笔记/说明.txt", Some(1), Some(1)).unwrap();
        assert_eq!(page["lines"][0], "第二行");
        assert_eq!(page["truncated"], true);
        let found = search_files(root.path(), &database, "*.txt").unwrap();
        assert_eq!(
            found["matches"],
            json!(["real/inside.txt", "笔记/说明.txt"])
        );
        assert!(!found.to_string().contains("secret"));
        assert!(read_file(root.path(), &database, "jump/inside.txt", None, None).is_err());
        assert_eq!(
            read_file(root.path(), &database, "real/inside.txt", Some(0), Some(1)).unwrap()["lines"]
                [0],
            "inside"
        );

        for path in [
            "../secret.txt",
            outside.path().join("secret.txt").to_str().unwrap(),
            "leak",
            "笔记/../../secret.txt",
            "configuration.sqlite3",
            "configuration.sqlite3-wal",
            "hidden-db",
            "db-link",
            "pipe",
            "outside/secret.txt",
        ] {
            assert!(
                read_file(root.path(), &database, path, None, None).is_err(),
                "{path}"
            );
        }
        let recovered =
            read_file(root.path(), &database, "笔记/说明.txt", Some(0), Some(1)).unwrap();
        assert_eq!(recovered["lines"][0], "第一行");
    }

    #[test]
    fn glob_matches_unicode_names_only() {
        assert!(glob_match("说明.*", "说明.txt"));
        assert!(!glob_match("说明.*", "其他.txt"));
        assert!(glob_match("?件", "文件"));
        assert!(!glob_match("*", "a/b"));
        assert!(glob_match("*", "ab"));
        assert!(validate_pattern("笔记*").is_ok());
        assert!(validate_pattern("../x").is_err());
        assert!(validate_pattern("a/b").is_err());
        let stars = "*".repeat(128);
        assert!(glob_match(&stars, "说明.txt"));
        assert!(!glob_match(&stars, "a/b"));
        let repeated = "a*".repeat(40);
        assert!(glob_match(&repeated, &"a".repeat(40)));
        assert!(!glob_match(&repeated, &"b".repeat(40)));
    }

    #[test]
    fn first_page_of_a_large_file_is_readable() {
        let root = tempfile::tempdir().unwrap();
        let database = root.path().join("configuration.sqlite3");
        std::fs::write(&database, "db").unwrap();
        let mut bytes = "首页\n".as_bytes().to_vec();
        bytes.resize(MAX_SCAN_BYTES + 128, b'x');
        std::fs::write(root.path().join("big.txt"), bytes).unwrap();
        let page = read_file(root.path(), &database, "big.txt", Some(0), Some(1)).unwrap();
        assert_eq!(page["lines"][0], "首页");
        assert_eq!(page["truncated"], true);
        assert!(read_file(root.path(), &database, "big.txt", Some(10_000), Some(1)).is_err());

        std::fs::write(root.path().join("long.txt"), "甲".repeat(3_000)).unwrap();
        let long = read_file(root.path(), &database, "long.txt", Some(0), Some(1)).unwrap();
        let text = long["lines"][0].as_str().unwrap();
        assert!(text.len() <= MAX_LINE_BYTES);
        assert!(text.chars().all(|character| character == '甲'));
        assert_eq!(long["truncated"], true);
    }

    #[test]
    fn large_directories_and_skipped_entries_stop_the_walk() {
        let root = tempfile::tempdir().unwrap();
        let database = root.path().join("configuration.sqlite3");
        std::fs::write(&database, "db").unwrap();
        for index in 0..250 {
            std::fs::write(root.path().join(format!("f{index:04}.txt")), "x").unwrap();
        }
        let listed = list_directory(root.path(), &database, ".").unwrap();
        assert_eq!(listed["entries"].as_array().unwrap().len(), MAX_ENTRIES);
        assert_eq!(listed["truncated"], true);
        assert!(!listed.to_string().contains("configuration.sqlite3"));

        let links = tempfile::tempdir().unwrap();
        let link_db = links.path().join("configuration.sqlite3");
        std::fs::write(&link_db, "db").unwrap();
        for index in 0..MAX_VISITS {
            std::os::unix::fs::symlink("absent", links.path().join(format!("l{index}"))).unwrap();
        }
        std::fs::write(links.path().join("hit.txt"), "x").unwrap();
        let found = search_files(links.path(), &link_db, "hit.txt").unwrap();
        assert_eq!(found["truncated"], true);
    }

    #[test]
    fn exact_limit_without_a_trailing_newline_is_complete() {
        let root = tempfile::tempdir().unwrap();
        let database = root.path().join("configuration.sqlite3");
        std::fs::write(&database, "db").unwrap();
        std::fs::write(root.path().join("exact.txt"), "一\n二").unwrap();
        let page = read_file(root.path(), &database, "exact.txt", Some(0), Some(2)).unwrap();
        assert_eq!(page["lines"], json!(["一", "二"]));
        assert_eq!(page["truncated"], false);

        std::fs::write(root.path().join("nl.txt"), "一\n二\n").unwrap();
        let nl = read_file(root.path(), &database, "nl.txt", Some(0), Some(2)).unwrap();
        assert_eq!(nl["lines"], json!(["一", "二"]));
        assert_eq!(nl["truncated"], false);

        std::fs::write(root.path().join("more.txt"), "一\n二\n三").unwrap();
        let more = read_file(root.path(), &database, "more.txt", Some(0), Some(2)).unwrap();
        assert_eq!(more["lines"], json!(["一", "二"]));
        assert_eq!(more["truncated"], true);
    }

    #[test]
    fn protected_store_names_ignore_ascii_case() {
        assert!(protected_name(
            "CONFIGURATION.sqlite3",
            "configuration.sqlite3"
        ));
        assert!(protected_name(
            "configuration.sqlite3-WAL",
            "configuration.sqlite3"
        ));
        assert!(protected_name(
            ".HOST.LOCK.SQLITE3",
            "configuration.sqlite3"
        ));
        assert!(!protected_name(
            "configuration.sqlite3.bak",
            "configuration.sqlite3"
        ));
        assert!(!protected_name("notes.txt", "configuration.sqlite3"));
        assert!(!protected_name("", "configuration.sqlite3"));
        assert!(!protected_name("configuration.sqlite3", ""));
    }

    #[test]
    fn store_files_and_hard_links_stay_hidden_outside_their_names() {
        let root = tempfile::tempdir().unwrap();
        let database = root.path().join("configuration.sqlite3");
        std::fs::write(&database, "secret-db").unwrap();
        let wal = database.with_file_name("configuration.sqlite3-wal");
        std::fs::write(&wal, "wal").unwrap();
        let shm = database.with_file_name("configuration.sqlite3-shm");
        std::fs::write(&shm, "shm").unwrap();
        let lock = root.path().join(".host.lock.sqlite3");
        std::fs::write(&lock, "lock").unwrap();
        std::fs::hard_link(&database, root.path().join("hidden-db")).unwrap();
        std::fs::hard_link(&wal, root.path().join("hidden-wal")).unwrap();
        std::fs::hard_link(&lock, root.path().join("hidden-lock")).unwrap();
        for alias in [
            "CONFIGURATION.sqlite3",
            "Configuration.sqlite3-wal",
            ".HOST.LOCK.SQLITE3",
        ] {
            let path = root.path().join(alias);
            if std::fs::symlink_metadata(&path).is_err() {
                std::fs::write(&path, "alias").unwrap();
            }
        }
        let other = root.path().join("other");
        std::fs::create_dir(&other).unwrap();
        std::fs::write(other.join("configuration.sqlite3"), "plain-db").unwrap();
        std::fs::write(other.join("configuration.sqlite3-wal"), "plain-wal").unwrap();
        std::fs::write(other.join(".host.lock.sqlite3"), "plain-lock").unwrap();
        std::fs::write(other.join("note.txt"), "note").unwrap();
        std::fs::hard_link(&wal, other.join("linked-wal")).unwrap();

        let listed = list_directory(root.path(), &database, ".").unwrap();
        assert_eq!(entry_names(&listed), ["other"]);
        assert_eq!(
            entry_names(&list_directory(root.path(), &database, "other").unwrap()),
            [
                ".host.lock.sqlite3",
                "configuration.sqlite3",
                "configuration.sqlite3-wal",
                "note.txt"
            ]
        );
        for path in [
            "configuration.sqlite3",
            "configuration.sqlite3-wal",
            "configuration.sqlite3-shm",
            ".host.lock.sqlite3",
            "hidden-db",
            "hidden-wal",
            "hidden-lock",
            "other/linked-wal",
            "CONFIGURATION.sqlite3",
            "Configuration.sqlite3-wal",
            ".HOST.LOCK.SQLITE3",
        ] {
            let error = read_file(root.path(), &database, path, None, None).unwrap_err();
            assert_eq!(error.code, "not_found", "{path}");
        }
        let plain = read_file(
            root.path(),
            &database,
            "other/configuration.sqlite3-wal",
            None,
            None,
        )
        .unwrap();
        assert_eq!(plain["lines"][0], "plain-wal");
        assert_eq!(
            read_file(
                root.path(),
                &database,
                "other/configuration.sqlite3",
                None,
                None
            )
            .unwrap()["lines"][0],
            "plain-db"
        );
        assert_eq!(
            read_file(
                root.path(),
                &database,
                "other/.host.lock.sqlite3",
                None,
                None
            )
            .unwrap()["lines"][0],
            "plain-lock"
        );
        let found = search_files(root.path(), &database, "*").unwrap();
        assert_eq!(
            found["matches"],
            json!([
                "other/.host.lock.sqlite3",
                "other/configuration.sqlite3",
                "other/configuration.sqlite3-wal",
                "other/note.txt"
            ])
        );
    }

    fn entry_names(listed: &Value) -> Vec<String> {
        listed["entries"]
            .as_array()
            .unwrap()
            .iter()
            .map(|entry| entry["name"].as_str().unwrap().to_owned())
            .collect()
    }
}
