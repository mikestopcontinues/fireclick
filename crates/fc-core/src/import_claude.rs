use fs_err::{self as fs, File};
use std::collections::BTreeMap;
use std::io::Read;
use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::config::{VaultConfig, sanitize_slug, short_sha256_hex};
use crate::error::{CoreError, CoreResult};
use crate::redact::redact_secrets;
use crate::sessions::{NewSession, SessionArchive, TurnInput};
use crate::store::{KnowledgeStore, NewEntry};
use crate::types::{Authority, EntryKind, EntryStatus, ScopeKind, ScopeRef};
use crate::vault::{VaultWriteMode, write_vault_note_guarded};

const MAX_ZIP_ENTRY_BYTES: u64 = 512 * 1024 * 1024; // 512 MiB cap against zip bombs

#[derive(Debug, Clone)]
pub struct ClaudeImportOptions<'a> {
    pub project_id: String,
    pub scope: ScopeRef,
    pub dry_run: bool,
    pub export_project_docs_to_vault: Option<(&'a Path, &'a VaultConfig)>,
}

impl ClaudeImportOptions<'_> {
    pub fn new(project_id: impl Into<String>) -> Self {
        let pid = project_id.into();
        Self {
            scope: ScopeRef {
                kind: ScopeKind::Project,
                id: pid.clone(),
            },
            project_id: pid,
            dry_run: false,
            export_project_docs_to_vault: None,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClaudeImportReport {
    pub conversations_total: usize,
    pub conversations_imported: usize,
    pub conversations_unchanged: usize,
    pub conversations_skipped_empty: usize,
    pub turns_imported: usize,
    pub memory_entries_created: usize,
    pub memory_entries_unchanged: usize,
    pub projects_imported: usize,
    pub project_docs_exported: usize,
    pub artifacts_imported: usize,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub manifest_zips_loaded: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub manifest_zips_missing: Vec<String>,
}

#[derive(Debug, Default)]
struct RawClaudeBundle {
    conversations_jsons: Vec<(String, String)>, // (harness_label, json)
    memories_jsons: Vec<String>,
    projects_jsons: Vec<String>,
    profile_jsons: Vec<String>,
    artifact_jsons: Vec<String>,
    markdown_memories: Vec<(String, String)>,
    manifest_zips_loaded: Vec<String>,
    manifest_zips_missing: Vec<String>,
}

pub fn import_claude_export(
    source_path: &Path,
    store: &mut KnowledgeStore,
    archive: &SessionArchive,
    opts: &ClaudeImportOptions<'_>,
) -> CoreResult<ClaudeImportReport> {
    let bundle = load_claude_bundle(source_path)?;
    let mut report = ClaudeImportReport {
        manifest_zips_loaded: bundle.manifest_zips_loaded.clone(),
        manifest_zips_missing: bundle.manifest_zips_missing.clone(),
        ..ClaudeImportReport::default()
    };

    // 1. Project map (`uuid` -> `slug`) from `projects.json` so conversations & project_memories tag cleanly
    let mut project_slugs_by_uuid: BTreeMap<String, String> = BTreeMap::new();
    for raw_projects in &bundle.projects_jsons {
        ingest_projects_json(
            raw_projects,
            store,
            opts,
            &mut project_slugs_by_uuid,
            &mut report,
        )?;
    }

    // 1b. `claude_profile` preferences / custom instructions -> L1 rules
    for raw_profile in &bundle.profile_jsons {
        ingest_profile_json(raw_profile, store, opts, &mut report)?;
    }

    // 2. `memories.json` (handles virtual file array, `conversations_memory` / `project_memories` objects, etc.)
    for raw_memories in &bundle.memories_jsons {
        ingest_memories_json(
            raw_memories,
            store,
            opts,
            &project_slugs_by_uuid,
            &mut report,
        )?;
    }

    // 3. Loose Markdown / verbatim memory prompt dumps
    for (virtual_path, content) in &bundle.markdown_memories {
        ingest_memory_markdown_blob(virtual_path, content, store, opts, &[], &mut report)?;
    }

    // 3b. Standalone `artifact_data` archives -> searchable L2 sessions (`claude-artifact`)
    for raw_art in &bundle.artifact_jsons {
        ingest_artifact_data_json(raw_art, archive, opts, &mut report)?;
    }

    // 4. `conversations.json` (& `claude_code_cloud`) -> L2 `SessionArchive`
    for (harness_label, raw_convs) in &bundle.conversations_jsons {
        ingest_conversations_json_with_harness(
            raw_convs,
            harness_label,
            archive,
            opts,
            &project_slugs_by_uuid,
            &mut report,
        )?;
    }

    Ok(report)
}

fn load_claude_bundle(source_path: &Path) -> CoreResult<RawClaudeBundle> {
    if !source_path.exists() {
        return Err(CoreError::InvalidArgument(format!(
            "Claude export path '{}' does not exist",
            source_path.display()
        )));
    }

    let mut bundle = RawClaudeBundle::default();

    if source_path.is_dir() {
        let conv_p = source_path.join("conversations.json");
        if conv_p.is_file() {
            bundle
                .conversations_jsons
                .push(("claude-chat".to_string(), fs::read_to_string(conv_p)?));
        }
        let mem_p = source_path.join("memories.json");
        if mem_p.is_file() {
            bundle.memories_jsons.push(fs::read_to_string(mem_p)?);
        }
        let proj_p = source_path.join("projects.json");
        if proj_p.is_file() {
            bundle.projects_jsons.push(fs::read_to_string(proj_p)?);
        }
        let mem_dir = source_path.join("memories");
        if mem_dir.is_dir() {
            collect_markdown_files_flat(&mem_dir, &mem_dir, &mut bundle.markdown_memories)?;
        }
        // Also pick up any multi-part `*-000.zip` batch archives inside the directory
        for item in fs::read_dir(source_path)? {
            let item = item?;
            let p = item.path();
            if p.is_file() && p.extension().is_some_and(|e| e.eq_ignore_ascii_case("zip")) {
                let category_hint = p
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .unwrap_or("")
                    .to_ascii_lowercase();
                load_zip_into_bundle(&p, &category_hint, &mut bundle)?;
            }
        }
        return Ok(bundle);
    }

    let ext = source_path
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();

    if ext == "zip" {
        let category_hint = source_path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        load_zip_into_bundle(source_path, &category_hint, &mut bundle)?;
        return Ok(bundle);
    }

    // Single file: inspect JSON root (including multi-part `manifest-*.json`) or Markdown memory dump
    let raw = fs::read_to_string(source_path)?;
    let file_name = source_path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("memory.md")
        .to_ascii_lowercase();

    if ext == "json" {
        let parsed: Value = serde_json::from_str(&raw)?;
        // Multi-part `manifest-*.json` pointing to sibling `data_files[].filename` ZIPs
        if let Some(data_files) = parsed.get("data_files").and_then(Value::as_array) {
            let parent_dir = source_path.parent().unwrap_or_else(|| Path::new("."));
            for df in data_files {
                let Some(fname) = df.get("filename").and_then(Value::as_str) else {
                    continue;
                };
                // Guard against path traversal inside untrusted manifest filenames
                let Some(safe_base) = Path::new(fname).file_name().and_then(|s| s.to_str()) else {
                    continue;
                };
                let category = df
                    .get("category")
                    .and_then(Value::as_str)
                    .unwrap_or(safe_base);
                let zip_candidate = parent_dir.join(safe_base);
                if zip_candidate.is_file() {
                    load_zip_into_bundle(&zip_candidate, category, &mut bundle)?;
                    bundle.manifest_zips_loaded.push(safe_base.to_string());
                } else {
                    bundle.manifest_zips_missing.push(safe_base.to_string());
                }
            }
            return Ok(bundle);
        }

        classify_json_into_bundle(&file_name, "", raw, &parsed, &mut bundle);
    } else {
        bundle.markdown_memories.push((file_name, raw));
    }

    Ok(bundle)
}

fn load_zip_into_bundle(
    zip_path: &Path,
    category_hint: &str,
    bundle: &mut RawClaudeBundle,
) -> CoreResult<()> {
    let file = File::open(zip_path)?;
    let mut zip = zip::ZipArchive::new(file).map_err(|e| {
        CoreError::Archive(format!(
            "failed to open Claude export zip '{}': {e}",
            zip_path.display()
        ))
    })?;

    for idx in 0..zip.len() {
        let mut entry = zip
            .by_index(idx)
            .map_err(|e| CoreError::Archive(format!("invalid zip entry #{idx}: {e}")))?;
        if entry.is_dir() {
            continue;
        }
        if entry.size() > MAX_ZIP_ENTRY_BYTES {
            return Err(CoreError::Archive(format!(
                "zip entry '{}' exceeds 512 MiB safety limit",
                entry.name()
            )));
        }
        let raw_name = entry.name().replace('\\', "/");
        let file_name = Path::new(&raw_name)
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or(&raw_name)
            .to_ascii_lowercase();

        let is_json = Path::new(&file_name)
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("json"));
        let is_md = Path::new(&file_name)
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("md") || ext.eq_ignore_ascii_case("txt"));

        if !is_json && !is_md {
            continue;
        }

        let mut text = String::new();
        if entry
            .by_ref()
            .take(MAX_ZIP_ENTRY_BYTES)
            .read_to_string(&mut text)
            .is_err()
        {
            continue;
        }

        if is_md {
            if category_hint.contains("artifact") {
                bundle.artifact_jsons.push(
                    serde_json::to_string(&serde_json::json!([{
                        "title": raw_name,
                        "content": text,
                    }]))
                    .unwrap_or_default(),
                );
            } else {
                bundle.markdown_memories.push((raw_name, text));
            }
            continue;
        }

        if let Ok(parsed) = serde_json::from_str::<Value>(&text) {
            classify_json_into_bundle(&file_name, category_hint, text, &parsed, bundle);
        }
    }
    Ok(())
}

fn classify_json_into_bundle(
    file_name: &str,
    category_hint: &str,
    raw: String,
    parsed: &Value,
    bundle: &mut RawClaudeBundle,
) {
    let cat = category_hint.to_ascii_lowercase();
    let harness = if cat.contains("claude_code_cloud") || file_name.contains("claude_code") {
        "claude-code-cloud"
    } else {
        "claude-chat"
    };

    if file_name.starts_with("conversations")
        || parsed
            .as_array()
            .and_then(|a| a.first())
            .is_some_and(|first| {
                first.get("chat_messages").is_some() || first.get("messages").is_some()
            })
        || (file_name == "messages.json"
            && parsed
                .get("claude_code_cloud")
                .and_then(Value::as_array)
                .is_some())
    {
        bundle.conversations_jsons.push((harness.to_string(), raw));
    } else if file_name.contains("channel_memory_files") {
        bundle.memories_jsons.push(raw);
    } else if file_name.starts_with("projects")
        || cat == "projects"
        || parsed.get("prompt_template").is_some()
        || parsed
            .as_array()
            .and_then(|a| a.first())
            .is_some_and(|first| {
                first.get("prompt_template").is_some() || first.get("docs").is_some()
            })
    {
        bundle.projects_jsons.push(raw);
    } else if file_name.starts_with("memories")
        || cat == "memories"
        || parsed.get("memories").is_some()
        || parsed.get("memory_files").is_some()
        || parsed.get("conversations_memory").is_some()
        || parsed
            .as_array()
            .and_then(|a| a.first())
            .is_some_and(|first| first.get("conversations_memory").is_some())
    {
        bundle.memories_jsons.push(raw);
    } else if cat.contains("profile")
        || file_name.contains("profile")
        || file_name == "users.json"
        || parsed.get("claude_profile").is_some()
        || parsed.get("reflections").is_some()
    {
        bundle.profile_jsons.push(raw);
    } else if cat.contains("artifact") || file_name.contains("artifact") {
        bundle.artifact_jsons.push(raw);
    }
}

fn collect_markdown_files_flat(
    root: &Path,
    dir: &Path,
    out: &mut Vec<(String, String)>,
) -> CoreResult<()> {
    for item in fs::read_dir(dir)? {
        let item = item?;
        let path = item.path();
        if path.is_dir() {
            collect_markdown_files_flat(root, &path, out)?;
        } else if path
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("md") || e.eq_ignore_ascii_case("txt"))
            && let Ok(text) = fs::read_to_string(&path)
        {
            let rel = path
                .strip_prefix(root)
                .unwrap_or(&path)
                .to_string_lossy()
                .replace('\\', "/");
            out.push((rel, text));
        }
    }
    Ok(())
}

fn ingest_projects_json(
    raw_json: &str,
    store: &mut KnowledgeStore,
    opts: &ClaudeImportOptions<'_>,
    project_slugs_by_uuid: &mut BTreeMap<String, String>,
    report: &mut ClaudeImportReport,
) -> CoreResult<()> {
    let parsed: Value = serde_json::from_str(raw_json)?;
    let items: Vec<&Value> = match &parsed {
        Value::Array(arr) => arr.iter().collect(),
        Value::Object(_) => vec![&parsed],
        Value::Null | Value::Bool(_) | Value::Number(_) | Value::String(_) => return Ok(()),
    };

    for proj in items {
        let uuid = proj
            .get("uuid")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim();
        let name = proj
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or("Claude Project")
            .trim();
        if name.is_empty() {
            continue;
        }
        let slug = sanitize_slug(name);
        if !uuid.is_empty() {
            project_slugs_by_uuid.insert(uuid.to_string(), slug.clone());
        }

        let desc = proj
            .get("description")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim();
        let prompt_template = proj
            .get("prompt_template")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim();

        if !desc.is_empty() || !prompt_template.is_empty() {
            let mut body_parts = Vec::new();
            if !desc.is_empty() {
                body_parts.push(desc.to_string());
            }
            if !prompt_template.is_empty() {
                body_parts.push(format!("Project instructions:\n{prompt_template}"));
            }
            let body = redact_secrets(&body_parts.join("\n\n"));
            let kind = if prompt_template.is_empty() {
                EntryKind::Fact
            } else {
                EntryKind::Rule
            };
            let entry_id = format!(
                "{}/claude-project-{slug}-{}",
                kind.as_str(),
                &short_sha256_hex(if uuid.is_empty() { name } else { uuid })[..8]
            );
            upsert_imported_l1_entry(
                store,
                opts,
                entry_id,
                kind,
                format!("Claude Project: {name}"),
                body,
                vec!["claude-project".to_string(), slug.clone()],
                false,
                report,
            )?;
        }

        if let Some(docs) = proj.get("docs").and_then(Value::as_array)
            && let Some((vault_root, vault_cfg)) = opts.export_project_docs_to_vault
        {
            for doc in docs {
                let doc_name = doc
                    .get("file_name")
                    .or_else(|| doc.get("filename"))
                    .and_then(Value::as_str)
                    .unwrap_or("document.md");
                let doc_content = doc
                    .get("content")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .trim();
                if doc_content.is_empty() {
                    continue;
                }
                if !opts.dry_run {
                    let doc_stem = Path::new(doc_name)
                        .file_stem()
                        .and_then(|s| s.to_str())
                        .unwrap_or("document");
                    let rel_target = format!(
                        "{}/claude-projects/{slug}/{}.md",
                        vault_cfg.inbox_dir.trim_matches('/'),
                        sanitize_slug(doc_stem)
                    );
                    let md_payload = format!(
                        "---\ntags:\n  - claude-import\n  - {slug}\nsource_file: \"{}\"\n---\n\n# {}\n\n{doc_content}\n",
                        doc_name.replace('"', "\\\""),
                        doc_name
                    );
                    write_vault_note_guarded(
                        vault_root,
                        vault_cfg,
                        &rel_target,
                        &md_payload,
                        VaultWriteMode::CreateNew,
                    )?;
                }
                report.project_docs_exported += 1;
            }
        }

        report.projects_imported += 1;
    }

    Ok(())
}

fn ingest_memories_json(
    raw_json: &str,
    store: &mut KnowledgeStore,
    opts: &ClaudeImportOptions<'_>,
    project_slugs_by_uuid: &BTreeMap<String, String>,
    report: &mut ClaudeImportReport,
) -> CoreResult<()> {
    let parsed: Value = serde_json::from_str(raw_json)?;

    // Unwrap `claude_code_cloud: [ { path, content, memory } ]` channel memory files
    if let Some(cc_arr) = parsed.get("claude_code_cloud").and_then(Value::as_array) {
        for item in cc_arr {
            let vpath = item
                .get("path")
                .and_then(Value::as_str)
                .unwrap_or("/channel-memory.md");
            if let Some(content) = item
                .get("content")
                .or_else(|| item.get("memory"))
                .and_then(Value::as_str)
            {
                ingest_memory_markdown_blob(
                    vpath,
                    content,
                    store,
                    opts,
                    &["claude-code-cloud".to_string()],
                    report,
                )?;
            }
        }
        return Ok(());
    }

    // Top-level array variant (`[ { conversations_memory, project_memories, memory_files } ]` or `[ { path, content } ]`)
    if let Some(arr) = parsed.as_array() {
        for item in arr {
            ingest_single_memory_object(item, store, opts, project_slugs_by_uuid, report)?;
        }
        return Ok(());
    }

    ingest_single_memory_object(&parsed, store, opts, project_slugs_by_uuid, report)
}

fn ingest_single_memory_object(
    obj: &Value,
    store: &mut KnowledgeStore,
    opts: &ClaudeImportOptions<'_>,
    project_slugs_by_uuid: &BTreeMap<String, String>,
    report: &mut ClaudeImportReport,
) -> CoreResult<()> {
    // 1. Virtual Markdown file trees (`memory_files` or `memories`) — prefer these rich categorized files!
    let mut saw_memory_files = false;
    for key in ["memory_files", "memories"] {
        if let Some(mem_arr) = obj.get(key).and_then(Value::as_array) {
            for item in mem_arr {
                let vpath = item
                    .get("path")
                    .or_else(|| item.get("name"))
                    .and_then(Value::as_str)
                    .unwrap_or("/memory.md");
                let content = item
                    .get("content")
                    .or_else(|| item.get("text"))
                    .and_then(Value::as_str)
                    .unwrap_or("");
                if !content.trim().is_empty() {
                    saw_memory_files = true;
                    ingest_memory_markdown_blob(vpath, content, store, opts, &[], report)?;
                }
            }
        }
    }

    // 2. Also ingest top-level `conversations_memory` summary (tagging it `summary` when `memory_files` exist)
    if let Some(conv_mem) = obj.get("conversations_memory").and_then(Value::as_str)
        && !conv_mem.trim().is_empty()
    {
        let extra = if saw_memory_files {
            vec!["overview-summary".to_string()]
        } else {
            Vec::new()
        };
        ingest_memory_markdown_blob(
            "/conversations-memory.md",
            conv_mem,
            store,
            opts,
            &extra,
            report,
        )?;
    }

    // 3. `project_memories` map
    if let Some(proj_map) = obj.get("project_memories").and_then(Value::as_object) {
        for (proj_uuid, val) in proj_map {
            if let Some(mem_str) = val.as_str() {
                let extra_tag = project_slugs_by_uuid
                    .get(proj_uuid)
                    .cloned()
                    .unwrap_or_else(|| "claude-project".to_string());
                ingest_memory_markdown_blob(
                    &format!("/projects/{extra_tag}.md"),
                    mem_str,
                    store,
                    opts,
                    std::slice::from_ref(&extra_tag),
                    report,
                )?;
            }
        }
    }

    // 4. Direct `{ path, content }` item
    if !saw_memory_files
        && obj.get("conversations_memory").is_none()
        && let Some(content) = obj
            .get("content")
            .or_else(|| obj.get("memory"))
            .and_then(Value::as_str)
    {
        let vpath = obj
            .get("path")
            .or_else(|| obj.get("category"))
            .and_then(Value::as_str)
            .unwrap_or("/memory.md");
        ingest_memory_markdown_blob(vpath, content, store, opts, &[], report)?;
    }

    Ok(())
}

fn ingest_memory_markdown_blob(
    virtual_path: &str,
    raw_content: &str,
    store: &mut KnowledgeStore,
    opts: &ClaudeImportOptions<'_>,
    extra_tags: &[String],
    report: &mut ClaudeImportReport,
) -> CoreResult<()> {
    let trimmed = strip_outer_code_fence(raw_content.trim());
    if trimmed.is_empty() {
        return Ok(());
    }

    let trimmed_vpath = virtual_path.trim_matches('/');
    let parent_folder_tag = Path::new(trimmed_vpath)
        .parent()
        .and_then(|p| p.file_name())
        .and_then(|s| s.to_str())
        .map(sanitize_slug)
        .filter(|s| !s.is_empty() && s != "project");
    let path_tag = Path::new(trimmed_vpath)
        .file_stem()
        .and_then(|s| s.to_str())
        .map(sanitize_slug)
        .filter(|s| !s.is_empty() && s != "project")
        .unwrap_or_else(|| "profile".to_string());

    let is_core_l0 = matches!(
        trimmed_vpath.to_ascii_lowercase().as_str(),
        "profile.md" | "preferences.md" | "voice.md"
    );

    let sections = split_memory_sections(&path_tag, trimmed);
    for (section_title, section_body) in sections {
        let clean_body = redact_secrets(section_body.trim());
        if clean_body.is_empty() {
            continue;
        }
        let kind = classify_memory_kind(virtual_path, &section_title, &clean_body);
        let mut tags = vec!["claude-memory".to_string(), path_tag.clone()];
        if let Some(ref ptag) = parent_folder_tag
            && !tags.contains(ptag)
        {
            tags.push(ptag.clone());
        }
        for t in extra_tags {
            let st = sanitize_slug(t);
            if !st.is_empty() && !tags.contains(&st) {
                tags.push(st);
            }
        }

        let stable_key = format!("{virtual_path}::{section_title}::{clean_body}");
        let entry_id = format!(
            "{}/claude-mem-{}-{}",
            kind.as_str(),
            sanitize_slug(&section_title),
            &short_sha256_hex(&stable_key)[..10]
        );
        let display_title = if section_title.eq_ignore_ascii_case(&humanize_slug(&path_tag)) {
            section_title
        } else {
            format!("{}: {section_title}", humanize_slug(&path_tag))
        };

        upsert_imported_l1_entry(
            store,
            opts,
            entry_id,
            kind,
            display_title,
            clean_body,
            tags,
            is_core_l0,
            report,
        )?;
    }

    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn upsert_imported_l1_entry(
    store: &mut KnowledgeStore,
    opts: &ClaudeImportOptions<'_>,
    entry_id: String,
    kind: EntryKind,
    title: String,
    body: String,
    tags: Vec<String>,
    always_include: bool,
    report: &mut ClaudeImportReport,
) -> CoreResult<()> {
    if let Ok(Some(existing)) = store.get_entry(&entry_id)
        && existing.status == EntryStatus::Active
        && existing.body == body
    {
        report.memory_entries_unchanged += 1;
        return Ok(());
    }

    if !opts.dry_run {
        let mut entry = NewEntry::new(
            opts.scope.clone(),
            kind,
            Authority::AgentObserved,
            title,
            body,
        );
        entry.id = Some(entry_id);
        entry.tags = tags;
        entry.always_include = always_include;
        store.record_entry(entry)?;
    }
    report.memory_entries_created += 1;
    Ok(())
}

fn strip_outer_code_fence(s: &str) -> &str {
    if let Some(after_open) = s.strip_prefix("```")
        && let Some(nl) = after_open.find('\n')
    {
        let inner = &after_open[nl + 1..];
        if let Some(stripped) = inner.trim_end().strip_suffix("```") {
            return stripped.trim();
        }
    }
    s
}

fn split_memory_sections(default_topic: &str, text: &str) -> Vec<(String, String)> {
    let mut sections: Vec<(String, Vec<String>)> = Vec::new();
    let mut current_heading = humanize_slug(default_topic);
    let mut current_lines: Vec<String> = Vec::new();

    for line in text.lines() {
        let trimmed = line.trim();
        // Check for Markdown headings (`#`, `##`, `###`)
        if let Some(h) = trimmed
            .strip_prefix("### ")
            .or_else(|| trimmed.strip_prefix("## "))
            .or_else(|| trimmed.strip_prefix("# "))
        {
            let h_clean = h.trim().trim_end_matches(':').trim();
            if !h_clean.is_empty() {
                if !current_lines.is_empty() {
                    sections.push((current_heading.clone(), std::mem::take(&mut current_lines)));
                }
                current_heading = h_clean.to_string();
                continue;
            }
        }

        // Check for Anthropic memory-export prompt lines: `[2026-11-20] - memory content`
        if trimmed.starts_with('[')
            && let Some(bracket_close) = trimmed.find(']')
            && bracket_close <= 32
        {
            let rest = trimmed[bracket_close + 1..].trim_start();
            if let Some(mem_item) = rest
                .strip_prefix("- ")
                .or_else(|| rest.strip_prefix("– "))
                .or_else(|| rest.strip_prefix("— "))
            {
                let item_clean = mem_item.trim();
                if !item_clean.is_empty() {
                    let item_title = summarize_first_clause(item_clean, &current_heading);
                    sections.push((item_title, vec![trimmed.to_string()]));
                    continue;
                }
            }
        }

        if !trimmed.is_empty() || !current_lines.is_empty() {
            current_lines.push(line.to_string());
        }
    }

    if !current_lines.is_empty() {
        sections.push((current_heading, current_lines));
    }

    sections
        .into_iter()
        .map(|(title, lines)| (title, lines.join("\n").trim().to_string()))
        .filter(|(_, body)| !body.is_empty())
        .collect()
}

fn summarize_first_clause(text: &str, fallback: &str) -> String {
    let first_sentence = text.split(['.', ';', '\n']).next().unwrap_or(text).trim();
    let words: Vec<&str> = first_sentence.split_whitespace().take(8).collect();
    if words.is_empty() {
        fallback.to_string()
    } else {
        words.join(" ")
    }
}

fn humanize_slug(slug: &str) -> String {
    let mut words = Vec::new();
    for part in slug.split(['-', '_']) {
        if part.is_empty() {
            continue;
        }
        let mut chars = part.chars();
        if let Some(first) = chars.next() {
            let mut w = first.to_ascii_uppercase().to_string();
            w.push_str(chars.as_str());
            words.push(w);
        }
    }
    if words.is_empty() {
        "Claude Memory".to_string()
    } else {
        words.join(" ")
    }
}

fn classify_memory_kind(virtual_path: &str, title: &str, body: &str) -> EntryKind {
    let lower_path = virtual_path.to_ascii_lowercase();
    let lower_title = title.to_ascii_lowercase();
    let lower_body = body.to_ascii_lowercase();

    if lower_path.contains("preference")
        || lower_path.contains("instruction")
        || lower_path.contains("style")
        || lower_title.contains("preference")
        || lower_title.contains("instruction")
        || lower_title.contains("communication")
        || lower_body.contains("always ")
        || lower_body.contains("never ")
        || lower_body.contains("prefers ")
    {
        EntryKind::Rule
    } else if lower_path.contains("decision") || lower_title.contains("decision") {
        EntryKind::Decision
    } else {
        EntryKind::Fact
    }
}

fn ingest_profile_json(
    raw_json: &str,
    store: &mut KnowledgeStore,
    opts: &ClaudeImportOptions<'_>,
    report: &mut ClaudeImportReport,
) -> CoreResult<()> {
    let parsed: Value = serde_json::from_str(raw_json)?;

    // Reflections (`feedback-000.zip` -> `reflections: [{ period, content: { hero_title, hero_body, ... } }]`)
    if let Some(refl_arr) = parsed.get("reflections").and_then(Value::as_array) {
        for r in refl_arr {
            let period = r
                .get("period")
                .and_then(Value::as_str)
                .unwrap_or("reflection");
            if let Some(content) = r.get("content").and_then(Value::as_object) {
                let mut lines = Vec::new();
                for k in [
                    "hero_title",
                    "hero_body",
                    "about_your_time",
                    "expanding_your_skills",
                    "worth_thinking_about",
                ] {
                    if let Some(v) = content.get(k) {
                        if let Some(s) = v.as_str()
                            && !s.trim().is_empty()
                        {
                            lines.push(s.trim().to_string());
                        } else if (v.is_object() || v.is_array())
                            && let Ok(pretty) = serde_json::to_string_pretty(v)
                        {
                            lines.push(pretty);
                        }
                    }
                }
                let body = redact_secrets(&lines.join("\n\n"));
                if !body.is_empty() {
                    let entry_id = format!(
                        "fact/claude-reflection-{}-{}",
                        sanitize_slug(period),
                        &short_sha256_hex(&body)[..8]
                    );
                    upsert_imported_l1_entry(
                        store,
                        opts,
                        entry_id,
                        EntryKind::Fact,
                        format!("Claude Reflection ({period})"),
                        body,
                        vec!["claude-reflection".to_string(), "profile".to_string()],
                        false,
                        report,
                    )?;
                }
            }
        }
    }

    let candidates: Vec<&Value> =
        if let Some(arr) = parsed.get("claude_profile").and_then(Value::as_array) {
            arr.iter().collect()
        } else if let Some(arr) = parsed.as_array() {
            arr.iter().collect()
        } else if parsed.is_object() {
            vec![&parsed]
        } else {
            Vec::new()
        };

    for obj in candidates {
        for (field, label) in [
            ("personal_preferences", "Claude Personal Preferences"),
            ("custom_instructions", "Claude Custom Instructions"),
            (
                "conversation_preferences",
                "Claude Conversation Preferences",
            ),
            ("work_function", "Claude Profile Work Function"),
            ("bio", "Claude Profile Bio"),
            ("phrase", "Claude Profile Tagline"),
        ] {
            if let Some(val) = obj.get(field).and_then(Value::as_str) {
                let clean = redact_secrets(val.trim());
                if clean.is_empty() {
                    continue;
                }
                let kind = if field.contains("preference") || field.contains("instruction") {
                    EntryKind::Rule
                } else {
                    EntryKind::Fact
                };
                let entry_id = format!(
                    "{}/claude-profile-{}-{}",
                    kind.as_str(),
                    sanitize_slug(field),
                    &short_sha256_hex(&clean)[..8]
                );
                upsert_imported_l1_entry(
                    store,
                    opts,
                    entry_id,
                    kind,
                    label.to_string(),
                    clean,
                    vec!["claude-profile".to_string(), "preferences".to_string()],
                    kind == EntryKind::Rule,
                    report,
                )?;
            }
        }
    }
    Ok(())
}

fn ingest_artifact_data_json(
    raw_json: &str,
    archive: &SessionArchive,
    opts: &ClaudeImportOptions<'_>,
    report: &mut ClaudeImportReport,
) -> CoreResult<()> {
    let parsed: Value = serde_json::from_str(raw_json)?;

    // Persistent Artifact collections (`documents: [{ id, collection, data, created_at, updated_at }]`)
    if let Some(docs) = parsed.get("documents").and_then(Value::as_array)
        && docs.first().is_some_and(|d| d.get("data").is_some())
    {
        let mut grouped: BTreeMap<String, Vec<String>> = BTreeMap::new();
        let mut latest_ts: Option<String> = None;
        for doc in docs {
            let col = doc
                .get("collection")
                .and_then(Value::as_str)
                .unwrap_or("documents")
                .to_string();
            let id = doc.get("id").and_then(Value::as_str).unwrap_or("");
            if let Some(ts) = doc.get("updated_at").and_then(Value::as_str) {
                latest_ts = Some(ts.to_string());
            }
            if let Some(data_val) = doc.get("data")
                && let Ok(pretty) = serde_json::to_string_pretty(data_val)
            {
                grouped
                    .entry(col)
                    .or_default()
                    .push(format!("### {id}\n```json\n{pretty}\n```"));
            }
        }
        for (col, entries) in grouped {
            if entries.is_empty() {
                continue;
            }
            if opts.dry_run {
                report.artifacts_imported += 1;
                continue;
            }
            let body = entries.join("\n\n");
            let sid = format!(
                "claude-artifact-col-{}-{}",
                sanitize_slug(&col),
                &short_sha256_hex(&body)[..8]
            );
            let mut meta = NewSession::work(sid, &opts.project_id, "claude-artifact");
            meta.title = Some(format!("[Artifact Data] {col}"));
            let turn = TurnInput::new("assistant", body);
            let (_, changed) = archive.upsert_historical_session(
                meta,
                latest_ts.as_deref(),
                latest_ts.as_deref(),
                &[(turn, latest_ts.clone())],
            )?;
            if changed {
                report.artifacts_imported += 1;
            }
        }
        return Ok(());
    }

    let items: Vec<&Value> = match &parsed {
        Value::Array(arr) => arr.iter().collect(),
        Value::Object(map) => {
            if let Some(Value::Array(arr)) = map.get("artifacts").or_else(|| map.get("items")) {
                arr.iter().collect()
            } else {
                vec![&parsed]
            }
        }
        Value::Null | Value::Bool(_) | Value::Number(_) | Value::String(_) => Vec::new(),
    };

    for art in items {
        let content = art
            .get("content")
            .or_else(|| art.get("text"))
            .or_else(|| art.get("body"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim();
        if content.is_empty() {
            continue;
        }
        let title = art
            .get("title")
            .or_else(|| art.get("name"))
            .or_else(|| art.get("file_name"))
            .and_then(Value::as_str)
            .unwrap_or("Claude Artifact")
            .trim();
        let uuid = art
            .get("uuid")
            .or_else(|| art.get("id"))
            .and_then(Value::as_str)
            .unwrap_or("");
        let created_at = art.get("created_at").and_then(Value::as_str);
        let updated_at = art.get("updated_at").and_then(Value::as_str);

        if opts.dry_run {
            report.artifacts_imported += 1;
            continue;
        }

        let sid = if uuid.is_empty() {
            format!(
                "claude-artifact-{}-{}",
                sanitize_slug(title),
                &short_sha256_hex(content)[..8]
            )
        } else {
            format!("claude-artifact-{}", sanitize_slug(uuid))
        };
        let mut meta = NewSession::work(sid, &opts.project_id, "claude-artifact");
        meta.title = Some(format!("[Artifact] {title}"));
        let turn = TurnInput::new("assistant", format!("# {title}\n\n{content}"));
        let (_, changed) = archive.upsert_historical_session(
            meta,
            created_at,
            updated_at,
            &[(turn, created_at.map(ToString::to_string))],
        )?;
        if changed {
            report.artifacts_imported += 1;
        }
    }
    Ok(())
}

fn ingest_conversations_json_with_harness(
    raw_json: &str,
    harness_label: &str,
    archive: &SessionArchive,
    opts: &ClaudeImportOptions<'_>,
    project_slugs_by_uuid: &BTreeMap<String, String>,
    report: &mut ClaudeImportReport,
) -> CoreResult<()> {
    let parsed: Value = serde_json::from_str(raw_json)?;

    // `claude_code_cloud/channels/messages.json` -> `{ claude_code_cloud: [{ channel_id, text, author_agent_id, created_at }] }`
    if let Some(cc_msgs) = parsed.get("claude_code_cloud").and_then(Value::as_array) {
        let mut by_channel: BTreeMap<String, Vec<&Value>> = BTreeMap::new();
        for m in cc_msgs {
            let cid = m
                .get("channel_id")
                .and_then(Value::as_str)
                .unwrap_or("default")
                .to_string();
            by_channel.entry(cid).or_default().push(m);
        }
        report.conversations_total += by_channel.len();
        for (cid, mut msgs) in by_channel {
            msgs.sort_by_key(|m| m.get("created_at").and_then(Value::as_str).unwrap_or(""));
            let mut turns = Vec::new();
            let mut first_ts: Option<String> = None;
            let mut last_ts: Option<String> = None;
            for m in msgs {
                let text = m.get("text").and_then(Value::as_str).unwrap_or("").trim();
                if text.is_empty() {
                    continue;
                }
                let is_agent = m.get("author_agent_id").is_some_and(|v| !v.is_null())
                    || m.get("author_routine_id").is_some_and(|v| !v.is_null());
                let role = if is_agent { "assistant" } else { "user" };
                let ts = m
                    .get("created_at")
                    .and_then(Value::as_str)
                    .map(ToString::to_string);
                if first_ts.is_none() {
                    first_ts.clone_from(&ts);
                }
                if ts.is_some() {
                    last_ts.clone_from(&ts);
                }
                turns.push((TurnInput::new(role, text), ts));
            }
            if turns.is_empty() {
                report.conversations_skipped_empty += 1;
                continue;
            }
            if opts.dry_run {
                report.conversations_imported += 1;
                report.turns_imported += turns.len();
                continue;
            }
            let sid = format!("claude-channel-{}", sanitize_slug(&cid));
            let mut meta = NewSession::work(sid, &opts.project_id, harness_label);
            meta.title = Some(format!("Claude Cloud Channel ({cid})"));
            let (_, changed) = archive.upsert_historical_session(
                meta,
                first_ts.as_deref(),
                last_ts.as_deref(),
                &turns,
            )?;
            if changed {
                report.conversations_imported += 1;
                report.turns_imported += turns.len();
            } else {
                report.conversations_unchanged += 1;
            }
        }
        return Ok(());
    }

    let Some(convs) = parsed.as_array() else {
        return Ok(());
    };

    report.conversations_total += convs.len();

    for conv in convs {
        let uuid = conv
            .get("uuid")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim();
        if uuid.is_empty() {
            continue;
        }

        let raw_name = conv
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim();
        let project_prefix = conv
            .get("project_uuid")
            .and_then(Value::as_str)
            .and_then(|pu| project_slugs_by_uuid.get(pu));

        let title = match (project_prefix, raw_name.is_empty()) {
            (Some(p), false) => Some(format!("[{p}] {raw_name}")),
            (Some(p), true) => Some(format!("[{p}] Claude Conversation")),
            (None, false) => Some(raw_name.to_string()),
            (None, true) => None,
        };

        let created_at = conv.get("created_at").and_then(Value::as_str);
        let updated_at = conv.get("updated_at").and_then(Value::as_str);

        let messages = conv
            .get("chat_messages")
            .or_else(|| conv.get("messages"))
            .and_then(Value::as_array);
        let Some(messages) = messages else {
            report.conversations_skipped_empty += 1;
            continue;
        };

        let mut turns: Vec<(TurnInput, Option<String>)> = Vec::new();
        for msg in messages {
            let sender = msg
                .get("sender")
                .or_else(|| msg.get("role"))
                .and_then(Value::as_str)
                .unwrap_or("user");
            let role = match sender {
                "human" | "user" => "user",
                "assistant" => "assistant",
                other => other,
            };

            let (text, attached_files) = extract_claude_message_text_and_files(msg);
            if text.trim().is_empty() {
                continue;
            }

            let mut turn = TurnInput::new(role, text);
            turn.file_paths = attached_files;
            let msg_ts = msg
                .get("created_at")
                .or_else(|| msg.get("updated_at"))
                .and_then(Value::as_str)
                .map(ToString::to_string);
            turns.push((turn, msg_ts));
        }

        if turns.is_empty() {
            report.conversations_skipped_empty += 1;
            continue;
        }

        if opts.dry_run {
            report.conversations_imported += 1;
            report.turns_imported += turns.len();
            continue;
        }

        let session_id = format!("claude-{uuid}");
        let mut meta = NewSession::work(session_id, &opts.project_id, harness_label);
        meta.title = title;

        let (_, changed) =
            archive.upsert_historical_session(meta, created_at, updated_at, &turns)?;
        if changed {
            report.conversations_imported += 1;
            report.turns_imported += turns.len();
        } else {
            report.conversations_unchanged += 1;
        }
    }

    Ok(())
}

fn extract_claude_message_text_and_files(msg: &Value) -> (String, Vec<String>) {
    let mut parts: Vec<String> = Vec::new();
    let mut files: Vec<String> = Vec::new();

    if let Some(content_arr) = msg.get("content").and_then(Value::as_array) {
        for block in content_arr {
            let btype = block.get("type").and_then(Value::as_str).unwrap_or("text");
            match btype {
                "text" => {
                    if let Some(t) = block.get("text").and_then(Value::as_str)
                        && !t.trim().is_empty()
                    {
                        parts.push(t.trim().to_string());
                    }
                }
                "tool_use" => {
                    let name = block.get("name").and_then(Value::as_str).unwrap_or("tool");
                    if let Some(input) = block.get("input") {
                        let artifact_body = input
                            .get("content")
                            .or_else(|| input.get("file_text"))
                            .or_else(|| input.get("markdown"))
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty());
                        let artifact_title = input
                            .get("title")
                            .or_else(|| input.get("path"))
                            .or_else(|| input.get("id"))
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .unwrap_or(name);
                        if let Some(body_text) = artifact_body {
                            parts.push(format!(
                                "[Artifact: {artifact_title}]\n{}",
                                truncate_attachment(body_text, 16_000)
                            ));
                            continue;
                        }
                        if name == "recipe_display_v0"
                            && let Ok(recipe_json) = serde_json::to_string_pretty(input)
                        {
                            parts.push(format!(
                                "[Recipe: {artifact_title}]\n{}",
                                truncate_attachment(&recipe_json, 8_000)
                            ));
                            continue;
                        }
                    }
                    parts.push(format!("[tool_use: {name}]"));
                }
                "tool_result" => {
                    if let Some(res_str) = block.get("content").and_then(Value::as_str) {
                        let clean = res_str.trim();
                        if !clean.is_empty() {
                            parts.push(format!(
                                "[tool_result]\n{}",
                                truncate_attachment(clean, 4_000)
                            ));
                        }
                    } else if let Some(res_arr) = block.get("content").and_then(Value::as_array) {
                        for item in res_arr {
                            if let Some(t) = item.get("text").and_then(Value::as_str)
                                && !t.trim().is_empty()
                            {
                                parts.push(format!(
                                    "[tool_result]\n{}",
                                    truncate_attachment(t.trim(), 4_000)
                                ));
                            }
                        }
                    }
                }
                _ => {}
            }
        }
    }

    if parts.is_empty()
        && let Some(raw_text) = msg.get("text").and_then(Value::as_str)
        && !raw_text.trim().is_empty()
    {
        parts.push(raw_text.trim().to_string());
    }

    for key in ["attachments", "files"] {
        if let Some(arr) = msg.get(key).and_then(Value::as_array) {
            for att in arr {
                if let Some(fname) = att
                    .get("file_name")
                    .or_else(|| att.get("name"))
                    .and_then(Value::as_str)
                    && !fname.trim().is_empty()
                {
                    let clean = fname.trim().to_string();
                    if !files.contains(&clean) {
                        files.push(clean.clone());
                    }
                    if let Some(extracted) = att.get("extracted_content").and_then(Value::as_str)
                        && !extracted.trim().is_empty()
                    {
                        parts.push(format!(
                            "[Attachment: {clean}]\n{}",
                            truncate_attachment(extracted.trim(), 6_000)
                        ));
                    }
                }
            }
        }
    }

    (parts.join("\n\n"), files)
}

fn truncate_attachment(s: &str, max_chars: usize) -> String {
    match s.char_indices().nth(max_chars) {
        Some((idx, _)) => format!("{}…", &s[..idx]),
        None => s.to_string(),
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LocalSessionsImportReport {
    pub files_scanned: usize,
    pub sessions_imported: usize,
    pub sessions_unchanged: usize,
    pub sessions_skipped_empty: usize,
    pub turns_imported: usize,
}

/// Normalizes and imports local `.jsonl` session transcripts (e.g., `~/.claude/projects/<project>/*.jsonl`
/// or Claude Desktop Cowork session logs) idempotently into `SessionArchive`.
pub fn import_local_jsonl_sessions(
    source_path: &Path,
    archive: &SessionArchive,
    project_id: &str,
    harness_label: &str,
    dry_run: bool,
) -> CoreResult<LocalSessionsImportReport> {
    if !source_path.exists() {
        return Err(CoreError::InvalidArgument(format!(
            "local session path '{}' does not exist",
            source_path.display()
        )));
    }

    let mut jsonl_files = Vec::new();
    collect_jsonl_files(source_path, &mut jsonl_files)?;
    jsonl_files.sort();

    let mut report = LocalSessionsImportReport {
        files_scanned: jsonl_files.len(),
        ..LocalSessionsImportReport::default()
    };

    for file_path in jsonl_files {
        let Ok(raw) = fs::read_to_string(&file_path) else {
            continue;
        };
        let parsed_turns = crate::sessions::parse_transcript_jsonl(&raw);
        if parsed_turns.is_empty() {
            report.sessions_skipped_empty += 1;
            continue;
        }

        let first_ts = extract_jsonl_timestamp(&raw, false);
        let last_ts = extract_jsonl_timestamp(&raw, true).or_else(|| first_ts.clone());
        let first_user_title = parsed_turns
            .iter()
            .find(|t| t.role == "user")
            .map(|t| summarize_first_clause(&t.content, "Claude Local Session"));

        if dry_run {
            report.sessions_imported += 1;
            report.turns_imported += parsed_turns.len();
            continue;
        }

        let stem = file_path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("session");
        let parent_tag = file_path
            .parent()
            .and_then(|p| p.file_name())
            .and_then(|s| s.to_str())
            .unwrap_or("");
        let session_id = format!(
            "{}-{}-{}",
            sanitize_slug(harness_label),
            sanitize_slug(stem),
            &short_sha256_hex(&format!("{parent_tag}/{stem}"))[..6]
        );

        let mut meta = NewSession::work(session_id, project_id, harness_label);
        meta.title = first_user_title;
        let dated_turns: Vec<(TurnInput, Option<String>)> = parsed_turns
            .into_iter()
            .map(|t| (t, first_ts.clone()))
            .collect();

        let (_, changed) = archive.upsert_historical_session(
            meta,
            first_ts.as_deref(),
            last_ts.as_deref(),
            &dated_turns,
        )?;
        if changed {
            report.sessions_imported += 1;
            report.turns_imported += dated_turns.len();
        } else {
            report.sessions_unchanged += 1;
        }
    }

    Ok(report)
}

fn collect_jsonl_files(path: &Path, out: &mut Vec<std::path::PathBuf>) -> CoreResult<()> {
    if path.is_file() {
        if path
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("jsonl"))
        {
            out.push(path.to_path_buf());
        }
        return Ok(());
    }
    for entry in fs::read_dir(path)? {
        let entry = entry?;
        let child = entry.path();
        if child.is_dir() {
            collect_jsonl_files(&child, out)?;
        } else if child
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("jsonl"))
        {
            out.push(child);
        }
    }
    Ok(())
}

fn extract_jsonl_timestamp(raw: &str, from_end: bool) -> Option<String> {
    let iter: Box<dyn Iterator<Item = &str>> = if from_end {
        Box::new(raw.lines().rev())
    } else {
        Box::new(raw.lines())
    };
    for line in iter {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(val) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };
        if let Some(ts) = val
            .get("timestamp")
            .or_else(|| val.get("created_at"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return Some(ts.to_string());
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sessions::SessionQueryContext;
    use tempfile::TempDir;

    #[test]
    fn imports_claude_zip_conversations_memories_and_projects_idempotently() -> CoreResult<()> {
        let tmp = TempDir::new()?;
        let zip_path = tmp.path().join("claude-export.zip");
        let vault_dir = tmp.path().join("vault");
        fs::create_dir_all(vault_dir.join("_inbox"))?;

        {
            use std::io::Write;
            let file = File::create(&zip_path)?;
            let mut zip = zip::ZipWriter::new(file);
            let opts = zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Deflated);

            zip.start_file("memories.json", opts)
                .map_err(|e| CoreError::Archive(e.to_string()))?;
            zip.write_all(
                br##"{
                    "memories": [
                        {
                            "path": "/profile.md",
                            "content": "# Personal Profile\nPrincipal engineer and author.\n\n## Family & Home\nRuns Cosmo home server and cooks fermented foods.",
                            "updated_at": "2026-12-01T10:00:00Z"
                        },
                        {
                            "path": "/preferences.md",
                            "content": "Always start weeks on Monday and keep explanations concise.",
                            "updated_at": "2026-12-05T10:00:00Z"
                        }
                    ]
                }"##,
            )?;

            zip.start_file("projects.json", opts)
                .map_err(|e| CoreError::Archive(e.to_string()))?;
            zip.write_all(
                br#"[
                    {
                        "uuid": "proj-111",
                        "name": "Book Manuscript",
                        "description": "Non-fiction technical architecture book.",
                        "prompt_template": "Preserve authorial voice and cite primary papers.",
                        "docs": [
                            {
                                "file_name": "chapter-outline.md",
                                "content": "Chapter 1: Deep Modules."
                            }
                        ]
                    }
                ]"#,
            )?;

            zip.start_file("conversations.json", opts)
                .map_err(|e| CoreError::Archive(e.to_string()))?;
            zip.write_all(
                br#"[
                    {
                        "uuid": "conv-abc-123",
                        "name": "Sweet Potato Cookie Hydration",
                        "project_uuid": "proj-111",
                        "created_at": "2026-11-15T14:00:00Z",
                        "updated_at": "2026-11-15T14:10:00Z",
                        "chat_messages": [
                            {
                                "sender": "human",
                                "created_at": "2026-11-15T14:00:00Z",
                                "content": [{"type": "text", "text": "How does roasted sweet potato affect oat cookie chewiness?"}]
                            },
                            {
                                "sender": "assistant",
                                "created_at": "2026-11-15T14:01:00Z",
                                "content": [{"type": "text", "text": "Maltose from slow-roasted sweet potatoes increases moisture retention."}]
                            }
                        ]
                    }
                ]"#,
            )?;
            zip.finish()
                .map_err(|e| CoreError::Archive(e.to_string()))?;
        }

        let mut store = KnowledgeStore::open_in_memory()?;
        let archive = SessionArchive::open_in_memory()?;
        let vault_cfg = VaultConfig::default();
        let mut import_opts = ClaudeImportOptions::new("notes-vault");
        import_opts.export_project_docs_to_vault = Some((&vault_dir, &vault_cfg));

        let r1 = import_claude_export(&zip_path, &mut store, &archive, &import_opts)?;
        assert_eq!(r1.conversations_imported, 1);
        assert_eq!(r1.turns_imported, 2);
        assert_eq!(r1.memory_entries_created, 4); // 2 sections from profile.md + 1 preferences.md + 1 project rule
        assert_eq!(r1.projects_imported, 1);
        assert_eq!(r1.project_docs_exported, 1);
        assert!(
            vault_dir
                .join("_inbox/claude-projects/book-manuscript/chapter-outline.md")
                .is_file()
        );

        // Search imported Claude conversation in L2
        let ctx = SessionQueryContext::same_project("notes-vault");
        let hits = archive.search_sessions(&ctx, "maltose sweet potatoes", 5)?;
        assert_eq!(hits.len(), 2);
        assert!(hits.iter().all(|h| h.session_id == "claude-conv-abc-123"));

        // Re-running import is idempotent for L2 and L1
        import_opts.export_project_docs_to_vault = None;
        let r2 = import_claude_export(&zip_path, &mut store, &archive, &import_opts)?;
        assert_eq!(r2.conversations_imported, 0);
        assert_eq!(r2.conversations_unchanged, 1);
        assert_eq!(r2.memory_entries_created, 0);
        assert_eq!(r2.memory_entries_unchanged, 4);

        Ok(())
    }
}
