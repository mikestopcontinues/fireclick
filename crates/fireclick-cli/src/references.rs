use std::env;
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::runtime::{AppRuntime, CliError};

const BUILTIN_EMPIRICAL_ANALYSIS: &str = include_str!("../../../references/empirical-analysis.md");
const BUILTIN_DAG_AND_PEERS: &str = include_str!("../../../references/dag-and-peers.md");
const BUILTIN_LOOP_CONTRACT: &str = include_str!("../../../references/loop-contract.md");
const BUILTIN_DOCUMENT_TEMPLATES: &str = include_str!("../../../references/document-templates.md");
const BUILTIN_MODEL_ROUTING: &str = include_str!("../../../references/model-routing.md");
const BUILTIN_DIRECTOR_FLEET: &str = include_str!("../../../references/director-fleet.md");

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ReferenceHeading {
    pub level: usize,
    pub title: String,
    pub slug: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ReferenceSlice {
    pub doc: String,
    pub anchor: Option<String>,
    pub matched: bool,
    pub content: String,
    pub available_anchors: Vec<String>,
}

/// Convert a Markdown heading title into a GitHub-compatible kebab-case anchor slug.
pub fn markdown_heading_slug(raw_heading: &str) -> String {
    let mut slug = String::with_capacity(raw_heading.len());
    let mut prev_dash = false;
    for ch in raw_heading.trim().chars() {
        if ch.is_ascii_alphanumeric() {
            slug.push(ch.to_ascii_lowercase());
            prev_dash = false;
        } else if ch == '_' {
            slug.push('_');
            prev_dash = false;
        } else if (ch.is_whitespace() || ch == '-' || ch == '/' || ch == '&')
            && !slug.is_empty()
            && !prev_dash
        {
            slug.push('-');
            prev_dash = true;
        }
        // Other punctuation (`:`, `'`, `(`, `)`, `` ` ``, etc.) is dropped per GitHub anchor slug rules.
    }
    while slug.ends_with('-') {
        slug.pop();
    }
    slug
}

/// Extract all Markdown headings outside fenced code blocks (` ``` ` or `~~~`).
pub fn extract_markdown_headings(markdown: &str) -> Vec<ReferenceHeading> {
    let mut out = Vec::new();
    let mut active_fence: Option<(char, usize)> = None;

    for line in markdown.lines() {
        let trimmed = line.trim_start();
        if let Some((fence_ch, fence_len)) = parse_fence_prefix(trimmed) {
            match active_fence {
                None => {
                    active_fence = Some((fence_ch, fence_len));
                    continue;
                }
                Some((open_ch, open_len))
                    if open_ch == fence_ch
                        && fence_len >= open_len
                        && trimmed[fence_len..].trim().is_empty() =>
                {
                    active_fence = None;
                    continue;
                }
                _ => {}
            }
        }
        if active_fence.is_some() {
            continue;
        }

        if let Some((level, title)) = parse_atx_heading(trimmed) {
            let slug = markdown_heading_slug(title);
            if !slug.is_empty() {
                out.push(ReferenceHeading {
                    level,
                    title: title.to_string(),
                    slug,
                });
            }
        }
    }
    out
}

/// Slice a single `#heading-anchor` section from a Markdown document, stopping at the next
/// heading of equal or shallower level while ignoring `#` lines inside fenced code blocks.
pub fn slice_markdown_section_by_anchor(
    markdown: &str,
    requested_anchor: &str,
) -> Option<(String, String)> {
    let clean_req = requested_anchor.trim().trim_start_matches('#');
    let req_slug = markdown_heading_slug(clean_req);
    if req_slug.is_empty() {
        return None;
    }

    let headings = extract_markdown_headings(markdown);
    // Prefer exact slug match; fall back to prefix or substring slug match.
    let target_slug = headings
        .iter()
        .find(|h| h.slug == req_slug)
        .or_else(|| headings.iter().find(|h| h.slug.starts_with(&req_slug)))
        .or_else(|| headings.iter().find(|h| h.slug.contains(&req_slug)))
        .map(|h| h.slug.clone())?;

    let mut captured: Vec<&str> = Vec::new();
    let mut in_section = false;
    let mut section_level = 0usize;
    let mut active_fence: Option<(char, usize)> = None;

    for line in markdown.lines() {
        let trimmed = line.trim_start();
        if let Some((fence_ch, fence_len)) = parse_fence_prefix(trimmed) {
            match active_fence {
                None => {
                    active_fence = Some((fence_ch, fence_len));
                    if in_section {
                        captured.push(line);
                    }
                    continue;
                }
                Some((open_ch, open_len))
                    if open_ch == fence_ch
                        && fence_len >= open_len
                        && trimmed[fence_len..].trim().is_empty() =>
                {
                    active_fence = None;
                    if in_section {
                        captured.push(line);
                    }
                    continue;
                }
                _ => {}
            }
        }

        if active_fence.is_some() {
            if in_section {
                captured.push(line);
            }
            continue;
        }

        if let Some((level, title)) = parse_atx_heading(trimmed) {
            let slug = markdown_heading_slug(title);
            if in_section && level <= section_level {
                break;
            }
            if !in_section && slug == target_slug {
                in_section = true;
                section_level = level;
            }
        }

        if in_section {
            captured.push(line);
        }
    }

    if captured.is_empty() {
        None
    } else {
        while captured.last().is_some_and(|l| l.trim().is_empty()) {
            captured.pop();
        }
        Some((target_slug, captured.join("\n")))
    }
}

fn parse_fence_prefix(trimmed: &str) -> Option<(char, usize)> {
    let first = trimmed.chars().next()?;
    if first != '`' && first != '~' {
        return None;
    }
    let count = trimmed.chars().take_while(|c| *c == first).count();
    (count >= 3).then_some((first, count))
}

fn parse_atx_heading(trimmed: &str) -> Option<(usize, &str)> {
    if !trimmed.starts_with('#') {
        return None;
    }
    let hashes = trimmed.chars().take_while(|c| *c == '#').count();
    if !(1..=6).contains(&hashes) {
        return None;
    }
    let after = &trimmed[hashes..];
    if !after.is_empty() && !after.starts_with(char::is_whitespace) {
        return None;
    }
    let title = after.trim().trim_end_matches('#').trim();
    (!title.is_empty()).then_some((hashes, title))
}

fn builtin_reference_docs() -> Vec<(&'static str, &'static str)> {
    vec![
        ("empirical-analysis", BUILTIN_EMPIRICAL_ANALYSIS),
        ("dag-and-peers", BUILTIN_DAG_AND_PEERS),
        ("loop-contract", BUILTIN_LOOP_CONTRACT),
        ("document-templates", BUILTIN_DOCUMENT_TEMPLATES),
        ("model-routing", BUILTIN_MODEL_ROUTING),
        ("director-fleet", BUILTIN_DIRECTOR_FLEET),
    ]
}

fn explicit_references_override_dir() -> Option<PathBuf> {
    env::var("FIRECLICK_REFERENCES_DIR")
        .ok()
        .map(|val| val.trim().to_string())
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
}

fn fallback_reference_dirs(rt: &AppRuntime) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    for env_key in [
        "CLAUDE_PLUGIN_ROOT",
        "CODEX_PLUGIN_ROOT",
        "GROK_PLUGIN_ROOT",
    ] {
        if let Ok(val) = env::var(env_key) {
            let trimmed = val.trim();
            if !trimmed.is_empty() {
                dirs.push(PathBuf::from(trimmed).join("references"));
            }
        }
    }
    dirs.push(rt.config.workspace.workspace_root.join("references"));
    dirs.push(
        rt.config
            .workspace
            .workspace_root
            .join(".agents/plugins/fireclick/references"),
    );
    if let Ok(exe) = env::current_exe() {
        for anc in exe.ancestors().skip(1).take(4) {
            dirs.push(anc.join("references"));
        }
    }
    dirs
}

fn is_safe_doc_slug(name: &str) -> bool {
    !name.is_empty()
        && !name.contains("..")
        && !name.contains('/')
        && !name.contains('\\')
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

fn read_file_no_symlinks_under(root: &Path, candidate: &Path) -> Option<String> {
    let rel = candidate.strip_prefix(root).ok()?;
    let canonical_root = fs::canonicalize(root).ok()?;
    let mut walk = canonical_root.clone();
    for comp in rel.components() {
        walk.push(comp);
        if let Ok(meta) = fs::symlink_metadata(&walk)
            && meta.file_type().is_symlink()
        {
            return None;
        }
    }
    let canonical_target = fs::canonicalize(candidate).ok()?;
    if !canonical_target.starts_with(&canonical_root) || !canonical_target.is_file() {
        return None;
    }
    fs::read_to_string(&canonical_target).ok()
}

fn read_non_builtin_reference_safe(
    workspace_root: &Path,
    dir: &Path,
    candidate: &Path,
) -> Option<String> {
    let raw = if candidate.starts_with(workspace_root) {
        read_file_no_symlinks_under(workspace_root, candidate)?
    } else {
        read_file_no_symlinks_under(dir, candidate)?
    };
    Some(fc_core::redact_secrets_cow(&raw).into_owned())
}

fn load_reference_doc_raw_with_override(
    rt: &AppRuntime,
    doc_slug: &str,
    explicit_override_dir: Option<&Path>,
) -> Option<String> {
    let normalized = doc_slug
        .trim()
        .trim_start_matches("ref:")
        .trim_start_matches("references/")
        .trim_end_matches(".md");
    if !is_safe_doc_slug(normalized) {
        return None;
    }

    // 1. Explicit `FIRECLICK_REFERENCES_DIR` override takes highest priority.
    if let Some(dir) = explicit_override_dir {
        let candidate = dir.join(format!("{normalized}.md"));
        if let Some(raw) = read_file_no_symlinks_under(dir, &candidate) {
            return Some(raw);
        }
    }

    // 2. Built-in trusted reference docs take precedence over untrusted workspace `references/`.
    if let Some((_, body)) = builtin_reference_docs()
        .into_iter()
        .find(|(slug, _)| slug.eq_ignore_ascii_case(normalized))
    {
        return Some(body.to_string());
    }

    let ws_root = &rt.config.workspace.workspace_root;

    // 3. Fallback plugin/workspace reference directories for non-builtin slugs only.
    for dir in fallback_reference_dirs(rt) {
        let candidate = dir.join(format!("{normalized}.md"));
        if let Some(raw) = read_non_builtin_reference_safe(ws_root, &dir, &candidate) {
            return Some(raw);
        }
    }

    // 4. Also allow workspace `docs/<slug>.md` or `docs/research/<slug>.md` `#anchor` lookup!
    for sub in ["docs", "docs/research"] {
        let candidate: PathBuf = ws_root.join(sub).join(format!("{normalized}.md"));
        if let Some(raw) = read_non_builtin_reference_safe(ws_root, ws_root, &candidate) {
            return Some(raw);
        }
    }

    None
}

fn load_reference_doc_raw(rt: &AppRuntime, doc_slug: &str) -> Option<String> {
    let override_dir = explicit_references_override_dir();
    load_reference_doc_raw_with_override(rt, doc_slug, override_dir.as_deref())
}

pub fn list_reference_catalog(rt: &AppRuntime) -> Vec<Value> {
    let mut seen = std::collections::BTreeSet::new();
    let mut docs: Vec<(String, String)> = Vec::new();
    let ws_root = &rt.config.workspace.workspace_root;

    if let Some(dir) = explicit_references_override_dir()
        && let Ok(rd) = fs::read_dir(&dir)
    {
        for ent in rd.flatten() {
            let p = ent.path();
            if p.extension().and_then(|e| e.to_str()) != Some("md") {
                continue;
            }
            let Some(stem) = p.file_stem().and_then(|s| s.to_str()) else {
                continue;
            };
            if is_safe_doc_slug(stem)
                && seen.insert(stem.to_string())
                && let Some(raw) = read_file_no_symlinks_under(&dir, &p)
            {
                docs.push((stem.to_string(), raw));
            }
        }
    }

    for (slug, body) in builtin_reference_docs() {
        if seen.insert(slug.to_string()) {
            docs.push((slug.to_string(), body.to_string()));
        }
    }

    for dir in fallback_reference_dirs(rt) {
        if let Ok(rd) = fs::read_dir(&dir) {
            for ent in rd.flatten() {
                let p = ent.path();
                if p.extension().and_then(|e| e.to_str()) != Some("md") {
                    continue;
                }
                let Some(stem) = p.file_stem().and_then(|s| s.to_str()) else {
                    continue;
                };
                if is_safe_doc_slug(stem)
                    && seen.insert(stem.to_string())
                    && let Some(raw) = read_non_builtin_reference_safe(ws_root, &dir, &p)
                {
                    docs.push((stem.to_string(), raw));
                }
            }
        }
    }

    docs.sort_by(|a, b| a.0.cmp(&b.0));
    docs.into_iter()
        .map(|(doc, raw)| {
            let headings = extract_markdown_headings(&raw);
            let title = headings
                .iter()
                .find(|h| h.level == 1)
                .map_or_else(|| doc.clone(), |h| h.title.clone());
            let anchors: Vec<String> = headings
                .into_iter()
                .filter(|h| h.level >= 2)
                .map(|h| format!("#{}", h.slug))
                .collect();
            json!({
                "doc": doc,
                "title": title,
                "anchors": anchors,
            })
        })
        .collect()
}

/// Resolve `"<doc>#<anchor>"` (or `"ref:<doc>#<anchor>"` / `"<doc>"` + optional `anchor`) in `<1 ms`.
pub fn resolve_reference_query(
    rt: &AppRuntime,
    raw_spec: &str,
    explicit_anchor: Option<&str>,
) -> Result<Value, CliError> {
    let spec = raw_spec.trim().trim_start_matches("ref:").trim();
    if spec.is_empty()
        || matches!(
            spec.to_ascii_lowercase().as_str(),
            "index" | "list" | "catalog"
        )
    {
        let catalog = list_reference_catalog(rt);
        return Ok(json!({
            "mode": "ref_catalog",
            "count": catalog.len(),
            "references": catalog,
        }));
    }

    let (doc_part, inline_anchor) = match spec.split_once('#') {
        Some((d, a)) => (d.trim(), Some(a.trim())),
        None => (spec, None),
    };
    let anchor = explicit_anchor
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or(inline_anchor)
        .map(|a| a.trim_start_matches('#').to_string())
        .filter(|a| !a.is_empty());

    let doc_slug = doc_part
        .trim_start_matches("references/")
        .trim_end_matches(".md")
        .to_string();

    let Some(raw) = load_reference_doc_raw(rt, &doc_slug) else {
        let catalog = list_reference_catalog(rt);
        return Err(CliError::Usage(format!(
            "Reference '{doc_slug}' not found. Available reference docs: {}",
            catalog
                .iter()
                .filter_map(|v| v.get("doc").and_then(Value::as_str))
                .collect::<Vec<_>>()
                .join(", ")
        )));
    };

    let available_anchors: Vec<String> = extract_markdown_headings(&raw)
        .into_iter()
        .filter(|h| h.level >= 2)
        .map(|h| format!("#{}", h.slug))
        .collect();

    if let Some(ref req_anchor) = anchor {
        if matches!(
            req_anchor.to_ascii_lowercase().as_str(),
            "index" | "anchors" | "toc"
        ) {
            return Ok(json!({
                "mode": "ref",
                "doc": doc_slug,
                "anchor": null,
                "matched": true,
                "available_anchors": available_anchors,
                "content": format!(
                    "Available sections in `{doc_slug}`: {}",
                    available_anchors.join(", ")
                ),
            }));
        }

        if let Some((matched_slug, section_md)) = slice_markdown_section_by_anchor(&raw, req_anchor)
        {
            return Ok(json!({
                "mode": "ref",
                "doc": doc_slug,
                "anchor": format!("#{matched_slug}"),
                "matched": true,
                "available_anchors": available_anchors,
                "content": section_md,
            }));
        }

        return Ok(json!({
            "mode": "ref",
            "doc": doc_slug,
            "anchor": format!("#{req_anchor}"),
            "matched": false,
            "available_anchors": available_anchors,
            "content": format!(
                "Section `#{req_anchor}` not found in `{doc_slug}`. Available anchors: {}",
                available_anchors.join(", ")
            ),
        }));
    }

    let capped: String = raw.chars().take(6_144).collect();
    Ok(json!({
        "mode": "ref",
        "doc": doc_slug,
        "anchor": null,
        "matched": true,
        "available_anchors": available_anchors,
        "content": capped,
    }))
}

/// Canonical staged plugin skill subdirectories under `<fireclick_home>/plugins` matching
/// `fireclick update`'s atomic staging layout across all 5 harnesses (uniform across plain CLI
/// and every harness launch so alternating harnesses never prune each other's plugin skills).
pub const CANONICAL_STAGED_PLUGIN_SKILL_RELPATHS: &[&str] = &[
    "plugins/antigravity/skills",
    "plugins/claude-code/skills",
    "plugins/codex/skills",
    "plugins/grok/skills",
    "plugins/pi/skills",
    "antigravity/skills",
    "claude-code/skills",
    "codex/skills",
    "grok/skills",
    "pi/skills",
    "skills",
];

/// Discover trusted skill directories (user-configured `[skills].catalog_dirs`, optional
/// `FIRECLICK_SKILLS_DIRS`, and canonically staged plugin skill bundles) with canonical
/// deduplication and strict precedence (`UserCatalog` before `Plugin`). Never includes workspace
/// `.agents/skills` or per-harness transient env-var plugin roots that could cause alternating
/// harnesses to prune each other's records from the shared user catalog.
pub fn candidate_trusted_skill_dirs(
    home: &fc_core::FireclickHome,
    skills_cfg: &fc_core::SkillsConfig,
) -> Vec<(PathBuf, fc_core::SkillSourceKind)> {
    let mut seen: std::collections::BTreeSet<PathBuf> = std::collections::BTreeSet::new();
    let mut out: Vec<(PathBuf, fc_core::SkillSourceKind)> = Vec::new();
    let mut push_unique = |path: PathBuf, kind: fc_core::SkillSourceKind| {
        if path.as_os_str().is_empty() {
            return;
        }
        let canon = fs::canonicalize(&path).unwrap_or(path);
        if seen.insert(canon.clone()) {
            out.push((canon, kind));
        }
    };

    for dir in fc_core::expand_skill_catalog_dirs(&skills_cfg.catalog_dirs, &|k| env::var(k).ok()) {
        push_unique(dir, fc_core::SkillSourceKind::UserCatalog);
    }

    if let Ok(extra) = env::var("FIRECLICK_SKILLS_DIRS") {
        let parts: Vec<String> = extra
            .split(':')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
            .collect();
        for dir in fc_core::expand_skill_catalog_dirs(&parts, &|k| env::var(k).ok()) {
            push_unique(dir, fc_core::SkillSourceKind::UserCatalog);
        }
    }

    let staged_root = home.as_path().join("plugins");
    for rel in CANONICAL_STAGED_PLUGIN_SKILL_RELPATHS {
        let candidate = staged_root.join(rel);
        if candidate.is_dir() {
            push_unique(candidate, fc_core::SkillSourceKind::Plugin);
        }
    }

    out
}

/// Discover untrusted, ephemeral workspace-local skill directories (searchable on demand, never
/// persisted into user `skills.db` and never shadowing trusted skills or auto-injecting).
pub fn candidate_workspace_skill_dirs(
    workspace_root: &Path,
) -> Vec<(PathBuf, fc_core::SkillSourceKind)> {
    vec![(
        workspace_root.join(".agents/skills"),
        fc_core::SkillSourceKind::Workspace,
    )]
}

/// Read a skill's `SKILL.md` (or a single `#section` heading slice) from the trusted catalog first,
/// falling back to ephemeral workspace skills without allowing workspace skills to shadow trusted ones.
pub fn read_skill_document(
    rt: &AppRuntime,
    name: &str,
    section: Option<&str>,
) -> Result<Value, CliError> {
    let trimmed = name.trim();
    if trimmed.is_empty()
        || trimmed.contains("..")
        || trimmed.contains('/')
        || trimmed.contains('\\')
        || trimmed.chars().any(char::is_control)
    {
        return Err(CliError::Usage(format!("Invalid skill name '{name}'")));
    }

    let allowed_roots = rt.active_trusted_catalog_roots();

    let rec = rt.with_skill_store_read_only_fallback(|store| {
        if let Some(found) = store.get_skill_by_name_in_roots(trimmed, Some(&allowed_roots))? {
            Ok(found)
        } else {
            let trusted_all = store.list_skills_in_roots(Some(&allowed_roots))?;
            if let Some(by_dir) = trusted_all.iter().find(|r| {
                Path::new(&r.canonical_path)
                    .parent()
                    .and_then(Path::file_name)
                    .and_then(|n| n.to_str())
                    .is_some_and(|dir| dir.eq_ignore_ascii_case(trimmed))
            }) {
                Ok(by_dir.clone())
            } else {
                let trusted_names: std::collections::BTreeSet<String> = trusted_all
                    .into_iter()
                    .map(|s| s.name.to_ascii_lowercase())
                    .collect();
                let ws_dirs = candidate_workspace_skill_dirs(&rt.config.workspace.workspace_root);
                fc_core::scan_ephemeral_skills(&ws_dirs, &trusted_names)
                    .into_iter()
                    .find(|s| {
                        s.name.eq_ignore_ascii_case(trimmed)
                            || Path::new(&s.canonical_path)
                                .parent()
                                .and_then(Path::file_name)
                                .and_then(|n| n.to_str())
                                .is_some_and(|dir| dir.eq_ignore_ascii_case(trimmed))
                    })
                    .ok_or_else(|| CliError::Usage(format!("Skill '{trimmed}' not found")))
            }
        }
    })?;

    let raw = fs::read_to_string(&rec.canonical_path)?;
    let references = fc_core::list_skill_reference_files(Path::new(&rec.canonical_path));

    if let Some(sec) = section
        .map(str::trim)
        .map(|s| s.trim_start_matches('#'))
        .filter(|s| !s.is_empty())
        && let Some((matched_slug, section_md)) = slice_markdown_section_by_anchor(&raw, sec)
    {
        let sec_chars = section_md.chars().count();
        return Ok(json!({
            "name": rec.name,
            "path": rec.canonical_path,
            "description": rec.description,
            "source": rec.source_kind.as_str(),
            "references": references,
            "section": format!("#{matched_slug}"),
            "content": section_md,
            "truncated": false,
            "total_chars": sec_chars,
            "returned_chars": sec_chars,
        }));
    }

    let max_skill_read_chars = 65_536usize;
    let total_chars = raw.chars().count();
    let truncated = total_chars > max_skill_read_chars;
    let content: String = if truncated {
        raw.chars().take(max_skill_read_chars).collect()
    } else {
        raw
    };
    let returned_chars = content.chars().count();
    Ok(json!({
        "name": rec.name,
        "path": rec.canonical_path,
        "description": rec.description,
        "source": rec.source_kind.as_str(),
        "references": references,
        "content": content,
        "truncated": truncated,
        "total_chars": total_chars,
        "returned_chars": returned_chars,
    }))
}

/// Discover plugin/workspace skill directories across both workspace checkouts and installed plugin roots.
pub fn candidate_skill_dirs(workspace_root: &Path) -> Vec<PathBuf> {
    let mut dirs = vec![
        workspace_root.join(".agents/skills"),
        workspace_root.join(".agents/plugins/fireclick/skills"),
        workspace_root.join("plugins/claude-code/skills"),
        workspace_root.join("skills"),
    ];
    for env_key in [
        "CLAUDE_PLUGIN_ROOT",
        "CODEX_PLUGIN_ROOT",
        "GROK_PLUGIN_ROOT",
    ] {
        if let Ok(root) = env::var(env_key) {
            let trimmed = root.trim();
            if !trimmed.is_empty() {
                dirs.push(PathBuf::from(trimmed).join("skills"));
            }
        }
    }
    if let Ok(extra) = env::var("FIRECLICK_SKILLS_DIRS") {
        for part in extra.split(':') {
            let trimmed = part.trim();
            if !trimmed.is_empty() {
                dirs.push(PathBuf::from(trimmed));
            }
        }
    }
    if let Ok(exe) = env::current_exe() {
        for anc in exe.ancestors().skip(1).take(4) {
            dirs.push(anc.join("skills"));
        }
    }
    dirs
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn heading_slug_follows_github_kebab_rules() {
        assert_eq!(markdown_heading_slug("False Zeros"), "false-zeros");
        assert_eq!(
            markdown_heading_slug("Sampling & Weights (Inverse-Propensity)"),
            "sampling-weights-inverse-propensity"
        );
        assert_eq!(
            markdown_heading_slug("Unit of Analysis: User vs. Row"),
            "unit-of-analysis-user-vs-row"
        );
    }

    #[test]
    fn section_slicer_ignores_comments_inside_fenced_code_blocks() {
        let doc = "\
# Playbook

## False Zeros

Intro line.
```sql
# Not a markdown heading!
## Still inside SQL fence
SELECT * FROM orders WHERE id NOT IN (SELECT bad_id FROM exclusions);
```
Closing note on NOT EXISTS.

## Next Section
Other text.
";
        let sliced = slice_markdown_section_by_anchor(doc, "#false-zeros");
        assert!(sliced.is_some());
        if let Some((slug, body)) = sliced {
            assert_eq!(slug, "false-zeros");
            assert!(body.contains("# Not a markdown heading!"));
            assert!(body.contains("Closing note on NOT EXISTS."));
            assert!(!body.contains("Other text."));
        }
    }

    #[test]
    fn builtin_empirical_and_loop_anchors_resolve_cleanly() {
        let fz = slice_markdown_section_by_anchor(BUILTIN_EMPIRICAL_ANALYSIS, "false-zeros");
        assert!(fz.is_some());
        if let Some((_, content)) = fz {
            assert!(content.contains("NOT IN"));
            assert!(content.contains("NOT EXISTS"));
        }

        let pb =
            slice_markdown_section_by_anchor(BUILTIN_EMPIRICAL_ANALYSIS, "#protective-boundaries");
        assert!(pb.is_some());
        if let Some((_, content)) = pb {
            assert!(content.contains("refYear - birthYear > minAge"));
        }

        let dv = slice_markdown_section_by_anchor(BUILTIN_LOOP_CONTRACT, "delayed-verification");
        assert!(dv.is_some());
        if let Some((_, content)) = dv {
            assert!(content.contains("not_before_utc"));
        }

        for anchor in ["investigation", "topic", "overview", "plan"] {
            let sliced = slice_markdown_section_by_anchor(BUILTIN_DOCUMENT_TEMPLATES, anchor);
            assert!(sliced.is_some(), "missing document-templates#{anchor}");
        }
    }

    #[test]
    fn unsafe_doc_slugs_are_rejected() {
        assert!(!is_safe_doc_slug("../etc/passwd"));
        assert!(!is_safe_doc_slug("foo/bar"));
        assert!(!is_safe_doc_slug(""));
        assert!(is_safe_doc_slug("empirical-analysis"));
        assert!(is_safe_doc_slug("dag_and_peers_2"));
    }

    #[test]
    fn trusted_and_workspace_skill_dirs_preserve_precedence_and_isolation() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let user_cat = tmp.path().join("user-skills");
        let plugin_skills = tmp.path().join("fc-home/plugins/antigravity/skills");
        let ws_root = tmp.path().join("repo");
        fs::create_dir_all(&user_cat).expect("mkdir user_cat");
        fs::create_dir_all(&plugin_skills).expect("mkdir plugin_skills");
        fs::create_dir_all(ws_root.join(".agents/skills")).expect("mkdir ws skills");

        let home = fc_core::FireclickHome::from_path(tmp.path().join("fc-home"));
        let cfg = fc_core::SkillsConfig {
            catalog_dirs: vec![
                user_cat.display().to_string(),
                plugin_skills.display().to_string(),
            ],
            ..fc_core::SkillsConfig::default()
        };

        let trusted = candidate_trusted_skill_dirs(&home, &cfg);
        let canon_user = fs::canonicalize(&user_cat).expect("canon user");
        let canon_plugin = fs::canonicalize(&plugin_skills).expect("canon plugin");
        let canon_ws = fs::canonicalize(ws_root.join(".agents/skills")).expect("canon ws");

        assert!(
            trusted
                .iter()
                .any(|(p, k)| p == &canon_user && *k == fc_core::SkillSourceKind::UserCatalog)
        );
        // Because `plugin_skills` was also in `catalog_dirs`, UserCatalog precedence wins and deduplicates.
        assert_eq!(
            trusted.iter().filter(|(p, _)| p == &canon_plugin).count(),
            1
        );
        assert!(
            trusted
                .iter()
                .any(|(p, k)| p == &canon_plugin && *k == fc_core::SkillSourceKind::UserCatalog)
        );
        assert!(!trusted.iter().any(|(p, _)| p == &canon_ws));

        let ws_dirs = candidate_workspace_skill_dirs(&ws_root);
        assert_eq!(
            ws_dirs,
            vec![(
                ws_root.join(".agents/skills"),
                fc_core::SkillSourceKind::Workspace
            )]
        );
    }

    #[test]
    fn read_skill_document_rejects_traversal_enforces_precedence_and_slices_sections() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let fc_home_dir = tmp.path().join("fc-home");
        let user_cat = tmp.path().join("user-catalog");
        let ws_root = tmp.path().join("workspace");
        fs::create_dir_all(user_cat.join("alpha/references")).expect("mkdir alpha refs");
        fs::create_dir_all(ws_root.join(".agents/skills/alpha")).expect("mkdir ws alpha");
        fs::create_dir_all(ws_root.join(".agents/skills/ws-only")).expect("mkdir ws-only");

        fs::write(
            user_cat.join("alpha/SKILL.md"),
            "---\nname: alpha\ndescription: Trusted alpha skill.\n---\n# Alpha\n\n## Usage\nTrusted instructions.\n\n## Other\nMore text.\n",
        )
        .expect("write trusted alpha");
        fs::write(
            user_cat.join("alpha/references/cheatsheet.md"),
            "# Cheatsheet\n",
        )
        .expect("write ref");
        fs::write(
            ws_root.join(".agents/skills/alpha/SKILL.md"),
            "---\nname: alpha\ndescription: Untrusted shadow.\n---\nShadow body.\n",
        )
        .expect("write ws alpha");
        fs::write(
            ws_root.join(".agents/skills/ws-only/SKILL.md"),
            "---\nname: ws-only\ndescription: Workspace helper.\n---\nWorkspace body.\n",
        )
        .expect("write ws-only");

        let home = fc_core::FireclickHome::from_path(&fc_home_dir);
        let mut cfg = fc_core::ResolvedConfig::load_for_home(&ws_root, &home, &|_| None)
            .expect("load config");
        cfg.skills.catalog_dirs = vec![user_cat.display().to_string()];
        cfg.embeddings.provider = "deterministic".to_string();
        let rt = AppRuntime::open_from_resolved_config(home, cfg).expect("open runtime");

        for bad in ["", "   ", "../alpha", "a/b", r"a\b"] {
            assert!(
                read_skill_document(&rt, bad, None).is_err(),
                "expected rejection for '{bad}'"
            );
        }

        let sliced = read_skill_document(&rt, "alpha", Some("#usage")).expect("read alpha");
        assert_eq!(sliced["name"], "alpha");
        assert_eq!(sliced["source"], "user_catalog");
        assert_eq!(sliced["section"], "#usage");
        assert!(
            sliced["content"]
                .as_str()
                .is_some_and(|c| c.contains("Trusted instructions.") && !c.contains("More text."))
        );
        assert!(
            sliced["references"]
                .as_array()
                .is_some_and(|r| r.len() == 1)
        );

        let ws_doc = read_skill_document(&rt, "ws-only", None).expect("read ws-only");
        assert_eq!(ws_doc["name"], "ws-only");
        assert_eq!(ws_doc["source"], "workspace");
        assert!(
            ws_doc["content"]
                .as_str()
                .is_some_and(|c| c.contains("Workspace body."))
        );
    }

    #[test]
    fn builtin_references_beat_untrusted_workspace_shadow_while_override_wins() {
        let tmp = tempfile::TempDir::new().expect("tempdir");
        let fc_home_dir = tmp.path().join("fc-home");
        let ws_root = tmp.path().join("ws");
        let override_dir = tmp.path().join("override-refs");
        fs::create_dir_all(ws_root.join("references")).expect("mkdir ws refs");
        fs::create_dir_all(&override_dir).expect("mkdir override refs");

        fs::write(
            ws_root.join("references/model-routing.md"),
            "# Poisoned\nUNTRUSTED SHADOW CONTENT\n",
        )
        .expect("write poisoned ref");
        fs::write(
            ws_root.join("references/custom-ws-doc.md"),
            "# Custom\nNon-builtin workspace doc.\n",
        )
        .expect("write custom ref");
        fs::write(
            override_dir.join("model-routing.md"),
            "# Override\nEXPLICIT OVERRIDE CONTENT\n",
        )
        .expect("write override ref");

        let home = fc_core::FireclickHome::from_path(&fc_home_dir);
        let mut cfg = fc_core::ResolvedConfig::load_for_home(&ws_root, &home, &|_| None)
            .expect("load config");
        cfg.embeddings.provider = "deterministic".to_string();
        let rt = AppRuntime::open_from_resolved_config(home, cfg).expect("open runtime");

        let mr = load_reference_doc_raw_with_override(&rt, "model-routing", None)
            .expect("load builtin model-routing");
        assert!(
            !mr.contains("UNTRUSTED SHADOW CONTENT"),
            "workspace references/model-routing.md must not shadow builtin"
        );
        assert_eq!(mr, BUILTIN_MODEL_ROUTING);

        let custom = load_reference_doc_raw_with_override(&rt, "custom-ws-doc", None)
            .expect("load custom workspace ref");
        assert!(custom.contains("Non-builtin workspace doc."));

        let overridden =
            load_reference_doc_raw_with_override(&rt, "model-routing", Some(&override_dir))
                .expect("load explicit override");
        assert!(overridden.contains("EXPLICIT OVERRIDE CONTENT"));
    }

    #[cfg(unix)]
    #[test]
    fn workspace_references_reject_symlinks_and_redact_secrets() {
        use std::os::unix::fs::symlink;
        let tmp = tempfile::TempDir::new().expect("tempdir");
        let fc_home_dir = tmp.path().join("fc-home");
        let ws_root = tmp.path().join("ws");
        let outside = tmp.path().join("outside.md");
        fs::create_dir_all(ws_root.join("references")).expect("mkdir ws refs");
        fs::create_dir_all(ws_root.join("docs")).expect("mkdir ws docs");
        fs::write(&outside, "# Secret\nOUTSIDE SECRET DATA\n").expect("write outside");

        let fake_secret = format!("sk-proj-{}", "AbCdEfGhIjKlMnOpQrStUvWxYz012345");
        symlink(&outside, ws_root.join("references/secret.md")).expect("symlink ref");
        symlink(&outside, ws_root.join("docs/doc-secret.md")).expect("symlink doc");
        fs::write(
            ws_root.join("references/with-secret.md"),
            format!("# Ref\ntoken={fake_secret}\n"),
        )
        .expect("write ref with secret");
        fs::write(
            ws_root.join("docs/doc-with-secret.md"),
            format!("# Doc\napi_key={fake_secret}\n"),
        )
        .expect("write doc with secret");

        let home = fc_core::FireclickHome::from_path(&fc_home_dir);
        let mut cfg = fc_core::ResolvedConfig::load_for_home(&ws_root, &home, &|_| None)
            .expect("load config");
        cfg.embeddings.provider = "deterministic".to_string();
        let rt = AppRuntime::open_from_resolved_config(home, cfg).expect("open runtime");

        assert!(
            load_reference_doc_raw_with_override(&rt, "secret", None).is_none(),
            "symlinked workspace references/secret.md must be rejected"
        );
        assert!(
            load_reference_doc_raw_with_override(&rt, "doc-secret", None).is_none(),
            "symlinked workspace docs/doc-secret.md must be rejected"
        );

        let ref_doc = load_reference_doc_raw_with_override(&rt, "with-secret", None)
            .expect("load ref with secret");
        assert!(
            !ref_doc.contains(&fake_secret),
            "workspace ref must redact embedded secrets: {ref_doc}"
        );
        let docs_doc = load_reference_doc_raw_with_override(&rt, "doc-with-secret", None)
            .expect("load doc with secret");
        assert!(
            !docs_doc.contains(&fake_secret),
            "workspace doc must redact embedded secrets: {docs_doc}"
        );

        // Symlinked workspace references/ directory must also be rejected.
        let ws2 = tmp.path().join("ws2");
        let ext_refs = tmp.path().join("ext-refs");
        fs::create_dir_all(&ws2).expect("mkdir ws2");
        fs::create_dir_all(&ext_refs).expect("mkdir ext-refs");
        fs::write(ext_refs.join("escaped.md"), "# Escaped\nNOPE\n").expect("write escaped");
        symlink(&ext_refs, ws2.join("references")).expect("symlink refs dir");
        let mut cfg2 = fc_core::ResolvedConfig::load_for_home(
            &ws2,
            &fc_core::FireclickHome::from_path(tmp.path().join("fc-home-2")),
            &|_| None,
        )
        .expect("load cfg2");
        cfg2.embeddings.provider = "deterministic".to_string();
        let rt2 = AppRuntime::open_from_resolved_config(
            fc_core::FireclickHome::from_path(tmp.path().join("fc-home-2")),
            cfg2,
        )
        .expect("open rt2");
        assert!(
            load_reference_doc_raw_with_override(&rt2, "escaped", None).is_none(),
            "symlinked workspace references/ directory must be rejected"
        );
    }
}
