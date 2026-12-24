//! File-based skill storage: app-level (<data_dir>/skills) read-only and global (~/.agents/skills) read-only.
//! Symbolic links and path traversal are rejected at every directory component.
use crate::{
    Error, Result,
    memory::domain::{
        MAX_SKILL_BODY_BYTES,
        MAX_SKILL_BODY_FRAMING_BYTES, MAX_SKILL_FILE_BYTES, MAX_SKILL_FRONTMATTER_BYTES,
        ParsedSkillFrontmatter, SkillDocument, SkillMetadata, SkillSource, normalize_skill_name,
        parse_skill_frontmatter,
    },
};
use rustix::fs::{AtFlags, Dir, FileType, Mode, OFlags};
use std::{
    collections::HashSet,
    ffi::CStr,
    fs::File,
    io::{BufRead, BufReader, Read},
    os::fd::{AsFd, BorrowedFd, OwnedFd},
    path::{Path, PathBuf},
};

const MAX_DIR_VISITS: usize = 2_000;

/// Default read-only global skills directory: `~/.agents/skills`.
pub(crate) fn default_global_skills_dir() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .filter(|value| !value.is_empty())
        .map(|home| PathBuf::from(home).join(".agents").join("skills"))
}

pub(crate) fn list_app_skills(data_dir: &Path) -> Result<(Vec<SkillMetadata>, bool)> {
    let mut skills = Vec::new();
    let truncated = walk_skills_root(
        &data_dir.join("skills"),
        SkillSource::App,
        |_, parsed, _| {
            skills.push(parsed.metadata);
            false
        },
    )?;
    Ok((skills, truncated))
}

pub(crate) fn list_global_skills(global_dir: &Path) -> Result<(Vec<SkillMetadata>, bool)> {
    let mut skills = Vec::new();
    let truncated = walk_skills_root(global_dir, SkillSource::Global, |_, parsed, _| {
        skills.push(parsed.metadata);
        false
    })?;
    Ok((skills, truncated))
}

pub(crate) fn has_app_skill(data_dir: &Path, normalized_name: &str) -> Result<bool> {
    has_skill_in_root(&data_dir.join("skills"), SkillSource::App, normalized_name)
}

pub(crate) fn has_global_skill(global_dir: &Path, normalized_name: &str) -> Result<bool> {
    has_skill_in_root(global_dir, SkillSource::Global, normalized_name)
}

pub(crate) fn read_app_skill(
    data_dir: &Path,
    normalized_name: &str,
) -> Result<Option<SkillDocument>> {
    read_skill_in_root(&data_dir.join("skills"), SkillSource::App, normalized_name)
}

pub(crate) fn read_global_skill(
    global_dir: &Path,
    normalized_name: &str,
) -> Result<Option<SkillDocument>> {
    read_skill_in_root(global_dir, SkillSource::Global, normalized_name)
}

fn has_skill_in_root(root: &Path, source: SkillSource, normalized_name: &str) -> Result<bool> {
    let mut found = false;
    let _ = walk_skills_root(root, source, |_, parsed, _| {
        if normalize_skill_name(&parsed.metadata.name) == normalized_name {
            found = true;
            return true;
        }
        false
    })?;
    Ok(found)
}

fn read_skill_in_root(
    root: &Path,
    source: SkillSource,
    normalized_name: &str,
) -> Result<Option<SkillDocument>> {
    let mut selected = None;
    let _ = walk_skills_root(root, source, |_, parsed, open| {
        if normalize_skill_name(&parsed.metadata.name) != normalized_name {
            return false;
        }
        if let Some(body) = read_skill_body(open) {
            selected = Some(SkillDocument {
                name: parsed.metadata.name,
                source: parsed.metadata.source,
                description: parsed.metadata.description,
                body,
            });
        }
        true
    })?;
    Ok(selected)
}

struct OpenSkillBody {
    reader: BufReader<File>,
    remaining_bytes: usize,
}

fn walk_skills_root(
    root: &Path,
    source: SkillSource,
    on_skill: impl FnMut(&str, ParsedSkillFrontmatter, OpenSkillBody) -> bool,
) -> Result<bool> {
    let Some(root_fd) = open_skills_root_readonly(root) else {
        return Ok(false);
    };
    walk_skills_fd(root_fd, source, on_skill)
}

/// Open a skills root directory strictly without following symlinks in its final components.
fn open_skills_root_readonly(root: &Path) -> Option<OwnedFd> {
    // Open parent canonically, then traverse the final leaf (`skills` or `.agents/skills`) with O_NOFOLLOW.
    if root.file_name().and_then(|n| n.to_str()) == Some("skills")
        && root
            .parent()
            .and_then(|p| p.file_name())
            .and_then(|n| n.to_str())
            == Some(".agents")
        && let Some(base) = root.parent().and_then(Path::parent)
    {
        let canonical = std::fs::canonicalize(base).ok()?;
        let base_fd = open_directory_no_symlink(&canonical).ok()?;
        let agents_fd = open_child(base_fd.as_fd(), ".agents", true).ok()?;
        return open_child(agents_fd.as_fd(), "skills", true).ok();
    }
    if let (Some(parent), Some(leaf)) = (root.parent(), root.file_name().and_then(|n| n.to_str())) {
        let canonical = std::fs::canonicalize(parent).ok()?;
        let parent_fd = open_directory_no_symlink(&canonical).ok()?;
        return open_child(parent_fd.as_fd(), leaf, true).ok();
    }
    open_directory_no_symlink(root).ok()
}

fn walk_skills_fd(
    root_fd: OwnedFd,
    source: SkillSource,
    mut on_skill: impl FnMut(&str, ParsedSkillFrontmatter, OpenSkillBody) -> bool,
) -> Result<bool> {
    let lookup_fd = duplicate_directory(root_fd.as_fd())?;
    let mut directory = Dir::new(root_fd).map_err(|_| unavailable())?;
    let mut dir_names = Vec::new();
    let mut visits = 0usize;
    let mut truncated = false;
    while let Some(item) = directory.read() {
        visits += 1;
        if visits > MAX_DIR_VISITS {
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
        let Ok(parent) = directory.fd() else {
            continue;
        };
        if classify(parent, entry.file_name(), entry.file_type()) == FileType::Directory {
            dir_names.push(name);
        }
    }
    dir_names.sort();

    let mut seen = HashSet::new();
    for dir_name in dir_names {
        let Ok(skill_dir) = open_child(lookup_fd.as_fd(), &dir_name, true) else {
            continue;
        };
        let Ok(file_fd) = open_child(skill_dir.as_fd(), "SKILL.md", false) else {
            continue;
        };
        let Some((parsed, body)) = open_skill_frontmatter(file_fd, source) else {
            continue;
        };
        let normalized = normalize_skill_name(&parsed.metadata.name);
        if !seen.insert(normalized) {
            continue;
        }
        if on_skill(&dir_name, parsed, body) {
            break;
        }
    }
    Ok(truncated)
}

fn open_skill_frontmatter(
    file_fd: OwnedFd,
    source: SkillSource,
) -> Option<(ParsedSkillFrontmatter, OpenSkillBody)> {
    let stat = rustix::fs::fstat(&file_fd).ok()?;
    if FileType::from_raw_mode(stat.st_mode) != FileType::RegularFile {
        return None;
    }
    let file_size = usize::try_from(stat.st_size).ok()?;
    if file_size == 0 || file_size > MAX_SKILL_FILE_BYTES {
        return None;
    }

    let mut reader = BufReader::with_capacity(1024, File::from(file_fd));
    let mut header_bytes = 0usize;
    let mut first_line = Vec::new();
    let n = read_bounded_line(&mut reader, &mut first_line, MAX_SKILL_FRONTMATTER_BYTES)?;
    if n == 0 {
        return None;
    }
    header_bytes += n;
    let first = std::str::from_utf8(&first_line).ok()?;
    let first = first
        .strip_prefix('\u{feff}')
        .unwrap_or(first)
        .trim_end_matches(['\r', '\n']);
    if first.trim() != "---" {
        return None;
    }

    let mut owned_lines = Vec::new();
    let mut closed = false;
    loop {
        let room = MAX_SKILL_FRONTMATTER_BYTES.saturating_sub(header_bytes);
        if room == 0 {
            return None;
        }
        let mut line_buf = Vec::new();
        let n = read_bounded_line(&mut reader, &mut line_buf, room)?;
        if n == 0 {
            break;
        }
        header_bytes += n;
        if line_buf.contains(&0) {
            return None;
        }
        let text = String::from_utf8(line_buf).ok()?;
        let stripped = text.trim_end_matches(['\r', '\n']);
        let trimmed = stripped.trim();
        if trimmed == "---" || trimmed == "..." {
            closed = true;
            break;
        }
        owned_lines.push(stripped.to_owned());
    }
    if !closed {
        return None;
    }

    let refs: Vec<&str> = owned_lines.iter().map(String::as_str).collect();
    let parsed = parse_skill_frontmatter(source, &refs)?;

    let body_size = file_size.saturating_sub(header_bytes);
    let max_raw_body = MAX_SKILL_BODY_BYTES + MAX_SKILL_BODY_FRAMING_BYTES;
    if body_size == 0 || body_size > max_raw_body {
        return None;
    }
    Some((
        parsed,
        OpenSkillBody {
            reader,
            remaining_bytes: max_raw_body,
        },
    ))
}

fn read_bounded_line(
    reader: &mut BufReader<File>,
    buf: &mut Vec<u8>,
    max_bytes: usize,
) -> Option<usize> {
    let mut total = 0usize;
    loop {
        let available = reader.fill_buf().ok()?;
        if available.is_empty() {
            return Some(total);
        }
        if let Some(pos) = available.iter().position(|&b| b == b'\n') {
            let take = pos + 1;
            if total + take > max_bytes {
                return None;
            }
            buf.extend_from_slice(&available[..take]);
            reader.consume(take);
            return Some(total + take);
        }
        let take = available.len();
        if total + take > max_bytes {
            return None;
        }
        buf.extend_from_slice(available);
        reader.consume(take);
        total += take;
    }
}

fn read_skill_body(open: OpenSkillBody) -> Option<String> {
    let mut bytes = Vec::new();
    open.reader
        .take((open.remaining_bytes + 1) as u64)
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes.len() > open.remaining_bytes || bytes.contains(&0) {
        return None;
    }
    let text = String::from_utf8(bytes).ok()?;
    let trimmed = text.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_SKILL_BODY_BYTES {
        return None;
    }
    Some(trimmed.to_owned())
}

fn open_directory_no_symlink(path: &Path) -> Result<OwnedFd> {
    #[cfg(target_os = "macos")]
    let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC | OFlags::NOFOLLOW_ANY;
    #[cfg(not(target_os = "macos"))]
    let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC | OFlags::NOFOLLOW;
    rustix::fs::open(path, flags, Mode::empty()).map_err(|_| unavailable())
}

fn duplicate_directory(dir: BorrowedFd<'_>) -> Result<OwnedFd> {
    open_child(dir, ".", true)
}

fn open_child(dir: BorrowedFd<'_>, name: &str, directory: bool) -> Result<OwnedFd> {
    let mut flags = OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NOFOLLOW;
    if directory {
        flags |= OFlags::DIRECTORY;
    } else {
        flags |= OFlags::NONBLOCK;
    }
    rustix::fs::openat(dir, name, flags, Mode::empty()).map_err(|_| unavailable())
}

fn classify(dir: BorrowedFd<'_>, name: &CStr, hinted: FileType) -> FileType {
    if hinted != FileType::Unknown {
        return hinted;
    }
    rustix::fs::statat(dir, name, AtFlags::SYMLINK_NOFOLLOW)
        .map(|stat| FileType::from_raw_mode(stat.st_mode))
        .unwrap_or(FileType::Unknown)
}

fn entry_name(name: &CStr) -> Option<String> {
    let name = name.to_str().ok()?;
    if name.len() > 1024 {
        None
    } else {
        Some(name.to_owned())
    }
}

fn unavailable() -> Error {
    Error::new("invalid_path", "skills directory is unavailable")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn app_and_global_skills_enforce_symlinks_size_frontmatter_only() {
        let data_dir = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let skills_root = data_dir.path().join("skills");
        std::fs::create_dir_all(&skills_root).unwrap();

        // Valid hand-written skill.
        let handwritten_dir = skills_root.join("manual");
        std::fs::create_dir(&handwritten_dir).unwrap();
        let handwritten_md =
            "---\nname: manual\ndescription: Hand-written app skill\n---\nKeep me untouched.\n";
        std::fs::write(handwritten_dir.join("SKILL.md"), handwritten_md).unwrap();

        // Valid frontmatter with invalid UTF-8 deep in the body (proves list_app_skills is frontmatter-only).
        let alpha_dir = skills_root.join("alpha");
        std::fs::create_dir(&alpha_dir).unwrap();
        let mut alpha_bytes =
            b"---\nname: alpha\ndescription: Frontmatter only skill\n---\nheader\n".to_vec();
        alpha_bytes.resize(8192, b'a');
        alpha_bytes.extend_from_slice(&[0xff, 0xfe]);
        std::fs::write(alpha_dir.join("SKILL.md"), &alpha_bytes).unwrap();

        // Body exceeding 16 KiB while file < 32 KiB must be excluded from both list and view.
        let long_body_dir = skills_root.join("long-body");
        std::fs::create_dir(&long_body_dir).unwrap();
        let mut long_body =
            String::from("---\nname: long-body\ndescription: Body exceeds 16 KiB\n---\n");
        long_body.push_str(&"b".repeat(MAX_SKILL_BODY_BYTES + 256));
        assert!(long_body.len() < MAX_SKILL_FILE_BYTES);
        std::fs::write(long_body_dir.join("SKILL.md"), &long_body).unwrap();

        // Symlinked directory and symlinked SKILL.md must be rejected.
        let outside_skill = outside.path().join("outside-skill");
        std::fs::create_dir(&outside_skill).unwrap();
        std::fs::write(
            outside_skill.join("SKILL.md"),
            "---\nname: outside\ndescription: leaked\n---\nsecret",
        )
        .unwrap();
        std::os::unix::fs::symlink(&outside_skill, skills_root.join("sym-dir")).unwrap();
        let sym_file_dir = skills_root.join("sym-file");
        std::fs::create_dir(&sym_file_dir).unwrap();
        std::os::unix::fs::symlink(
            outside_skill.join("SKILL.md"),
            sym_file_dir.join("SKILL.md"),
        )
        .unwrap();

        let (listed, truncated) = list_app_skills(data_dir.path()).unwrap();
        assert!(!truncated);
        let names: Vec<&str> = listed.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names, ["alpha", "manual"]);
        assert!(has_app_skill(data_dir.path(), "alpha").unwrap());
        assert!(read_app_skill(data_dir.path(), "alpha").unwrap().is_none());
        assert_eq!(
            read_app_skill(data_dir.path(), "manual")
                .unwrap()
                .unwrap()
                .body,
            "Keep me untouched."
        );
        assert!(
            read_app_skill(data_dir.path(), "long-body")
                .unwrap()
                .is_none()
        );
        assert!(
            read_app_skill(data_dir.path(), "outside")
                .unwrap()
                .is_none()
        );
    }
}
