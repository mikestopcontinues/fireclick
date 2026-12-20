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

fn candidate_reference_dirs(rt: &AppRuntime) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    for env_key in [
        "FIRECLICK_REFERENCES_DIR",
        "CLAUDE_PLUGIN_ROOT",
        "CODEX_PLUGIN_ROOT",
        "GROK_PLUGIN_ROOT",
    ] {
        if let Ok(val) = env::var(env_key) {
            let trimmed = val.trim();
            if !trimmed.is_empty() {
                let p = PathBuf::from(trimmed);
                if env_key == "FIRECLICK_REFERENCES_DIR" {
                    dirs.push(p);
                } else {
                    dirs.push(p.join("references"));
                }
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

fn load_reference_doc_raw(rt: &AppRuntime, doc_slug: &str) -> Option<String> {
    let normalized = doc_slug
        .trim()
        .trim_start_matches("ref:")
        .trim_start_matches("references/")
        .trim_end_matches(".md");
    if !is_safe_doc_slug(normalized) {
        return None;
    }

    for dir in candidate_reference_dirs(rt) {
        let candidate = dir.join(format!("{normalized}.md"));
        if candidate.is_file()
            && let Ok(raw) = fs::read_to_string(&candidate)
        {
            return Some(raw);
        }
    }

    // Also allow workspace `docs/<slug>.md` or `docs/research/<slug>.md` `#anchor` lookup!
    for sub in ["docs", "docs/research"] {
        let candidate: PathBuf = rt
            .config
            .workspace
            .workspace_root
            .join(sub)
            .join(format!("{normalized}.md"));
        if candidate.is_file()
            && let Ok(raw) = fs::read_to_string(&candidate)
        {
            return Some(raw);
        }
    }

    builtin_reference_docs()
        .into_iter()
        .find(|(slug, _)| slug.eq_ignore_ascii_case(normalized))
        .map(|(_, body)| body.to_string())
}

pub fn list_reference_catalog(rt: &AppRuntime) -> Vec<Value> {
    let mut seen = std::collections::BTreeSet::new();
    let mut docs: Vec<(String, String)> = Vec::new();

    for dir in candidate_reference_dirs(rt) {
        if let Ok(rd) = fs::read_dir(&dir) {
            for ent in rd.flatten() {
                let p = ent.path();
                if p.extension().and_then(|e| e.to_str()) != Some("md") || !p.is_file() {
                    continue;
                }
                let Some(stem) = p.file_stem().and_then(|s| s.to_str()) else {
                    continue;
                };
                if is_safe_doc_slug(stem)
                    && seen.insert(stem.to_string())
                    && let Ok(raw) = fs::read_to_string(&p)
                {
                    docs.push((stem.to_string(), raw));
                }
            }
        }
    }

    for (slug, body) in builtin_reference_docs() {
        if seen.insert(slug.to_string()) {
            docs.push((slug.to_string(), body.to_string()));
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
}
