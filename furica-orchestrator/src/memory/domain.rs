//! Domain constants, validation, deduplication, frontmatter parsing, and disambiguation.
use crate::{Error, Result};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;

pub(crate) const MAX_LISTED_SKILLS: usize = 128;

pub(crate) const MAX_SKILL_NAME_BYTES: usize = 64;
pub(crate) const MAX_SKILL_DESCRIPTION_BYTES: usize = 1024;
pub(crate) const MAX_SKILL_BODY_BYTES: usize = 16 * 1024;
pub(crate) const MAX_SKILL_BODY_FRAMING_BYTES: usize = 4;
pub(crate) const MAX_SKILL_FILE_BYTES: usize = 32 * 1024;
pub(crate) const MAX_SKILL_FRONTMATTER_BYTES: usize = 4 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum SkillSource {
    App,
    Global,
}

impl SkillSource {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::App => "app",
            Self::Global => "global",
        }
    }

    pub(crate) fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "app" => Some(Self::App),
            "global" => Some(Self::Global),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct SkillMetadata {
    pub name: String,
    pub source: SkillSource,
    pub description: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ParsedSkillFrontmatter {
    pub metadata: SkillMetadata,
    pub managed: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SkillDocument {
    pub name: String,
    pub source: SkillSource,
    pub description: String,
    pub body: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SkillLookup {
    pub normalized_name: String,
    pub source: Option<SkillSource>,
}

/// Validate a skill name (must be safe, single-segment, without path separators or colons).
pub(crate) fn validate_skill_name(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_SKILL_NAME_BYTES {
        return None;
    }
    if trimmed == "." || trimmed == ".." || trimmed.contains("..") {
        return None;
    }
    if trimmed.chars().any(|ch| {
        ch.is_control() || ch.is_whitespace() || matches!(ch, '/' | '\\' | ':' | '\0' | '*' | '?')
    }) {
        return None;
    }
    Some(trimmed.to_owned())
}

pub(crate) fn normalize_skill_name(name: &str) -> String {
    name.trim().to_lowercase()
}

/// Parse `skill_view` name and optional source argument, supporting `<source>:<name>`.
pub(crate) fn parse_skill_lookup(raw_name: &str, raw_source: Option<&str>) -> Result<SkillLookup> {
    let invalid = || Error::new("invalid_tool", "invalid tool arguments");
    let explicit_source = match raw_source {
        Some(source) => Some(SkillSource::parse(source).ok_or_else(invalid)?),
        None => None,
    };
    let trimmed = raw_name.trim();
    if trimmed.is_empty() || trimmed.contains('\0') {
        return Err(invalid());
    }
    let (prefix_source, bare_name) = match trimmed.split_once(':') {
        Some((prefix, rest)) => {
            let source = SkillSource::parse(prefix).ok_or_else(invalid)?;
            (Some(source), rest)
        }
        None => (None, trimmed),
    };
    if let (Some(a), Some(b)) = (prefix_source, explicit_source)
        && a != b
    {
        return Err(Error::new("invalid_tool", "conflicting skill source"));
    }
    let valid_name = validate_skill_name(bare_name).ok_or_else(invalid)?;
    Ok(SkillLookup {
        normalized_name: normalize_skill_name(&valid_name),
        source: explicit_source.or(prefix_source),
    })
}

/// Parse validated skill metadata and managed marker from YAML frontmatter lines (without reading the body).
pub(crate) fn parse_skill_frontmatter(
    source: SkillSource,
    frontmatter: &[&str],
) -> Option<ParsedSkillFrontmatter> {
    let (name_raw, description_raw, managed) = extract_frontmatter_fields(frontmatter)?;
    let name = validate_skill_name(&name_raw)?;
    let description = description_raw
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    if description.is_empty() || description.len() > MAX_SKILL_DESCRIPTION_BYTES {
        return None;
    }
    Some(ParsedSkillFrontmatter {
        metadata: SkillMetadata {
            name,
            source,
            description,
        },
        managed,
    })
}

/// Parse a SKILL.md document with YAML frontmatter (`name` and `description`) and markdown body.
#[cfg(test)]
pub(crate) fn parse_skill_markdown(source: SkillSource, raw: &str) -> Option<SkillDocument> {
    if raw.contains('\0') || raw.len() > MAX_SKILL_FILE_BYTES {
        return None;
    }
    let content = raw.strip_prefix('\u{feff}').unwrap_or(raw);
    let mut lines = content.split('\n');
    let first = lines.next()?.trim_end_matches('\r');
    if first.trim() != "---" {
        return None;
    }
    let mut frontmatter = Vec::new();
    let mut closed = false;
    for line in &mut lines {
        let stripped = line.trim_end_matches('\r');
        let trimmed = stripped.trim();
        if trimmed == "---" || trimmed == "..." {
            closed = true;
            break;
        }
        frontmatter.push(stripped);
    }
    if !closed {
        return None;
    }
    let body = lines.collect::<Vec<_>>().join("\n");
    let body = body.trim();
    if body.is_empty() || body.len() > MAX_SKILL_BODY_BYTES {
        return None;
    }
    let parsed = parse_skill_frontmatter(source, &frontmatter)?;
    Some(SkillDocument {
        name: parsed.metadata.name,
        source: parsed.metadata.source,
        description: parsed.metadata.description,
        body: body.to_owned(),
    })
}

fn extract_frontmatter_fields(lines: &[&str]) -> Option<(String, String, bool)> {
    let mut name = None;
    let mut description = None;
    let mut managed = false;
    let mut index = 0;
    while index < lines.len() {
        let line = lines[index];
        // Only inspect top-level keys (no leading whitespace, not comments).
        if line.is_empty()
            || line.starts_with('#')
            || line.starts_with(' ')
            || line.starts_with('\t')
        {
            index += 1;
            continue;
        }
        let Some((key, rest)) = line.split_once(':') else {
            index += 1;
            continue;
        };
        let key = key.trim();
        let value = rest.trim();
        if matches!(key, "name" | "description") {
            let parsed = if matches!(value, "|" | "|-" | "|+" | ">" | ">-" | ">+") {
                let folded = value.starts_with('>');
                let mut block = Vec::new();
                index += 1;
                while index < lines.len() {
                    let next = lines[index];
                    if next.starts_with(' ') || next.starts_with('\t') || next.trim().is_empty() {
                        block.push(next.trim());
                        index += 1;
                    } else {
                        break;
                    }
                }
                if folded {
                    block.join(" ")
                } else {
                    block.join("\n")
                }
            } else {
                index += 1;
                unquote_yaml_scalar(value)
            };
            if key == "name" {
                name = Some(parsed);
            } else {
                description = Some(parsed);
            }
        } else if key == "managed_by" {
            if unquote_yaml_scalar(value)
                .trim()
                .eq_ignore_ascii_case("furica")
            {
                managed = true;
            }
            index += 1;
        } else {
            index += 1;
        }
    }
    Some((name?, description?, managed))
}

fn unquote_yaml_scalar(raw: &str) -> String {
    if raw.len() >= 2 && raw.starts_with('"') && raw.ends_with('"') {
        let inner = &raw[1..raw.len() - 1];
        let mut out = String::with_capacity(inner.len());
        let mut chars = inner.chars();
        while let Some(ch) = chars.next() {
            if ch == '\\' {
                match chars.next() {
                    Some('n') => out.push('\n'),
                    Some('t') => out.push('\t'),
                    Some('"') => out.push('"'),
                    Some('\\') => out.push('\\'),
                    Some(other) => {
                        out.push('\\');
                        out.push(other);
                    }
                    None => out.push('\\'),
                }
            } else {
                out.push(ch);
            }
        }
        return out;
    }
    if raw.len() >= 2 && raw.starts_with('\'') && raw.ends_with('\'') {
        return raw[1..raw.len() - 1].replace("''", "'");
    }
    raw.to_owned()
}

/// Merge app and global skill catalogs deterministically, deduplicating duplicate names
/// with app taking precedence over global.
pub(crate) fn merge_skill_catalog(
    app: Vec<SkillMetadata>,
    global: Vec<SkillMetadata>,
    source_truncated: bool,
) -> Value {
    let mut by_name: BTreeMap<String, SkillMetadata> = BTreeMap::new();
    for skill in app {
        by_name
            .entry(normalize_skill_name(&skill.name))
            .or_insert(skill);
    }
    for skill in global {
        by_name
            .entry(normalize_skill_name(&skill.name))
            .or_insert(skill);
    }
    let mut combined: Vec<SkillMetadata> = by_name.into_values().collect();
    combined.sort_by(|left, right| {
        normalize_skill_name(&left.name)
            .cmp(&normalize_skill_name(&right.name))
            .then_with(|| left.name.cmp(&right.name))
    });
    let truncated = source_truncated || combined.len() > MAX_LISTED_SKILLS;
    combined.truncate(MAX_LISTED_SKILLS);
    let skills: Vec<Value> = combined
        .into_iter()
        .map(|skill| {
            json!({
                "name": skill.name,
                "source": skill.source.as_str(),
                "description": skill.description
            })
        })
        .collect();
    json!({
        "skills": skills,
        "truncated": truncated
    })
}

/// Format one resolved skill document with optional alternate source metadata.
pub(crate) fn format_skill_view(
    selected: SkillDocument,
    other_source: Option<SkillSource>,
) -> Value {
    let mut payload = json!({
        "name": selected.name,
        "source": selected.source.as_str(),
        "description": selected.description,
        "body": selected.body
    });
    if let Some(other) = other_source
        && let Some(map) = payload.as_object_mut()
    {
        map.insert("other_sources".into(), json!([other.as_str()]));
    }
    payload
}

/// Resolve one skill deterministically across sources (app takes precedence when unspecified).
#[cfg(test)]
pub(crate) fn resolve_skill_view(
    lookup: &SkillLookup,
    app: Option<SkillDocument>,
    global: Option<SkillDocument>,
) -> Result<Value> {
    let (selected, other) = match lookup.source {
        Some(SkillSource::App) => (
            app.ok_or_else(|| Error::new("not_found", "skill does not exist"))?,
            global.map(|_| SkillSource::Global),
        ),
        Some(SkillSource::Global) => (
            global.ok_or_else(|| Error::new("not_found", "skill does not exist"))?,
            app.map(|_| SkillSource::App),
        ),
        None => match (app, global) {
            (Some(a), g) => (a, g.map(|_| SkillSource::Global)),
            (None, Some(g)) => (g, None),
            (None, None) => return Err(Error::new("not_found", "skill does not exist")),
        },
    };
    Ok(format_skill_view(selected, other))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_skill_markdown_handles_quoted_and_multiline_frontmatter() {
        let md = "---\nname: \"deploy-check\"\ndescription: >-\n  Verify build and\n  run smoke tests.\nextra: ignored\n---\n\n# Steps\n1. Check git status\n";
        let doc = parse_skill_markdown(SkillSource::App, md).unwrap();
        assert_eq!(doc.name, "deploy-check");
        assert_eq!(doc.description, "Verify build and run smoke tests.");
        assert_eq!(doc.body, "# Steps\n1. Check git status");

        assert!(parse_skill_markdown(SkillSource::App, "no frontmatter").is_none());
        assert!(
            parse_skill_markdown(
                SkillSource::App,
                "---\nname: ../bad\ndescription: x\n---\nbody"
            )
            .is_none()
        );
        assert!(
            parse_skill_markdown(
                SkillSource::App,
                "---\nname: empty-body\ndescription: x\n---\n   "
            )
            .is_none()
        );
    }

    #[test]
    fn skill_lookup_catalog_dedup_and_disambiguation_prioritize_app_over_global() {
        assert_eq!(
            parse_skill_lookup("app:rust-check", None).unwrap(),
            SkillLookup {
                normalized_name: "rust-check".into(),
                source: Some(SkillSource::App)
            }
        );
        assert_eq!(
            parse_skill_lookup("rust-check", Some("global")).unwrap(),
            SkillLookup {
                normalized_name: "rust-check".into(),
                source: Some(SkillSource::Global)
            }
        );
        assert!(parse_skill_lookup("app:rust-check", Some("global")).is_err());
        assert!(parse_skill_lookup("workspace:rust-check", None).is_err());
        assert!(parse_skill_lookup("learned:rust-check", None).is_err());
        assert!(parse_skill_lookup("../secret", None).is_err());

        // Catalog deduplicates duplicate names with app taking precedence over global.
        let catalog = merge_skill_catalog(
            vec![SkillMetadata {
                name: "shared".into(),
                source: SkillSource::App,
                description: "app desc".into(),
            }],
            vec![
                SkillMetadata {
                    name: "shared".into(),
                    source: SkillSource::Global,
                    description: "global desc".into(),
                },
                SkillMetadata {
                    name: "global-only".into(),
                    source: SkillSource::Global,
                    description: "only global".into(),
                },
            ],
            false,
        );
        assert_eq!(
            catalog["skills"],
            json!([
                {"name": "global-only", "source": "global", "description": "only global"},
                {"name": "shared", "source": "app", "description": "app desc"}
            ])
        );

        let app = SkillDocument {
            name: "shared".into(),
            source: SkillSource::App,
            description: "app desc".into(),
            body: "app body".into(),
        };
        let global = SkillDocument {
            name: "shared".into(),
            source: SkillSource::Global,
            description: "global desc".into(),
            body: "global body".into(),
        };
        let bare = parse_skill_lookup("shared", None).unwrap();
        let resolved = resolve_skill_view(&bare, Some(app.clone()), Some(global.clone())).unwrap();
        assert_eq!(resolved["source"], "app");
        assert_eq!(resolved["body"], "app body");
        assert_eq!(resolved["other_sources"], json!(["global"]));

        let explicit = parse_skill_lookup("global:shared", None).unwrap();
        let resolved = resolve_skill_view(&explicit, Some(app), Some(global)).unwrap();
        assert_eq!(resolved["source"], "global");
        assert_eq!(resolved["body"], "global body");
        assert_eq!(resolved["other_sources"], json!(["app"]));
    }
}
