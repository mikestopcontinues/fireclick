use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use fc_core::{LinkRelation, TargetKind, TaskStatus};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::references::{extract_markdown_headings, markdown_heading_slug};
use crate::runtime::{AppRuntime, CliError};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ValidationIssue {
    pub file: String,
    pub line: usize,
    pub link: String,
    pub reason: String,
    pub detail: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ValidationReport {
    pub ok: bool,
    pub files_scanned: usize,
    pub issue_count: usize,
    pub issues: Vec<ValidationIssue>,
}

/// Validates workspace Markdown documentation and symlinks:
/// - Relative `[label](path#anchor)` file existence and GitHub `#heading-anchor` resolution (with `-1`, `-2` duplicate counters)
/// - Fenced code block (` ``` ` / `~~~`) and inline `` `code` `` immunity
/// - Broken workspace symlinks
/// - Stale prose `Status: open` / `Status: in-progress` lines referencing already-`done` tasks
pub fn validate_workspace_docs(runtime: &AppRuntime) -> Result<ValidationReport, CliError> {
    let root = &runtime.config.workspace.workspace_root;
    let done_task_ids: BTreeSet<String> = runtime
        .store
        .list_all_tasks()
        .unwrap_or_default()
        .into_iter()
        .filter(|t| t.status == TaskStatus::Done)
        .map(|t| t.id)
        .collect();

    validate_directory_with_completed_ids(root, &done_task_ids)
}

fn lexical_normalize_path(path: &Path) -> PathBuf {
    use std::path::Component;
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            Component::Prefix(p) => out.push(p.as_os_str()),
            Component::RootDir => out.push(Component::RootDir.as_os_str()),
            Component::Normal(part) => out.push(part),
        }
    }
    out
}

pub fn validate_directory_with_completed_ids(
    root: &Path,
    completed_ids: &BTreeSet<String>,
) -> Result<ValidationReport, CliError> {
    let mut md_files = Vec::new();
    let mut issues = Vec::new();
    collect_markdown_and_symlinks(root, root, &mut md_files, &mut issues);
    md_files.sort();
    let canon_root = fs::canonicalize(root).unwrap_or_else(|_| lexical_normalize_path(root));
    let norm_root = lexical_normalize_path(root);

    let mut slug_cache: BTreeMap<PathBuf, BTreeSet<String>> = BTreeMap::new();

    for abs_md in &md_files {
        let rel_md = abs_md
            .strip_prefix(root)
            .unwrap_or(abs_md.as_path())
            .to_string_lossy()
            .replace('\\', "/");
        if rel_md.eq_ignore_ascii_case("MEMORY.md") {
            continue;
        }
        let Ok(raw) = fs::read_to_string(abs_md) else {
            continue;
        };

        let mut active_fence: Option<(char, usize)> = None;
        let mut current_heading_raw = String::new();

        for (idx, line) in raw.lines().enumerate() {
            let line_no = idx + 1;
            let trimmed = line.trim_start();
            if let Some((fch, flen)) = parse_fence_line(trimmed) {
                match active_fence {
                    None => active_fence = Some((fch, flen)),
                    Some((open_ch, open_len))
                        if open_ch == fch
                            && flen >= open_len
                            && trimmed[flen..].trim().is_empty() =>
                    {
                        active_fence = None;
                    }
                    _ => {}
                }
                continue;
            }
            if active_fence.is_some() {
                continue;
            }

            if trimmed.starts_with('#') {
                current_heading_raw = trimmed.trim_start_matches('#').trim().to_string();
            }

            let stripped_code = strip_inline_backtick_spans(line);

            // 1. Check relative Markdown links `[text](href)`.
            for href in extract_markdown_link_targets(&stripped_code) {
                if is_external_or_ignored_href(&href) {
                    continue;
                }
                let (path_part, anchor_part) = match href.split_once('#') {
                    Some((p, a)) => (p.trim(), Some(a.trim())),
                    None => (href.trim(), None),
                };
                let clean_path = path_part.split('?').next().unwrap_or(path_part).trim();
                let target_file = if clean_path.is_empty() {
                    abs_md.clone()
                } else if let Some(parent) = abs_md.parent() {
                    parent.join(clean_path)
                } else {
                    root.join(clean_path)
                };

                // Reject relative links that lexically or canonically escape workspace root before probing disk.
                let norm_target = lexical_normalize_path(&target_file);
                if !norm_target.starts_with(&norm_root) {
                    issues.push(ValidationIssue {
                        file: rel_md.clone(),
                        line: line_no,
                        link: href,
                        reason: "escapes_root".to_string(),
                        detail: "Relative link escapes workspace root".to_string(),
                    });
                    continue;
                }

                if !target_file.exists() {
                    issues.push(ValidationIssue {
                        file: rel_md.clone(),
                        line: line_no,
                        link: href,
                        reason: "missing_file".to_string(),
                        detail: format!(
                            "Relative target '{}' does not exist",
                            target_file.display()
                        ),
                    });
                    continue;
                }

                let canon_target = fs::canonicalize(&target_file).unwrap_or(norm_target);
                if !canon_target.starts_with(&canon_root) {
                    issues.push(ValidationIssue {
                        file: rel_md.clone(),
                        line: line_no,
                        link: href,
                        reason: "escapes_root".to_string(),
                        detail: "Relative link resolves outside workspace root".to_string(),
                    });
                    continue;
                }

                if let Some(anchor) = anchor_part.filter(|a| !a.is_empty())
                    && target_file.is_file()
                    && target_file
                        .extension()
                        .and_then(|e| e.to_str())
                        .is_some_and(|e| e.eq_ignore_ascii_case("md"))
                {
                    let slugs = slug_cache.entry(canon_target.clone()).or_insert_with(|| {
                        fs::read_to_string(&canon_target).map_or_default(|content| {
                            extract_github_slugs_with_duplicates(&content)
                        })
                    });
                    let wanted = normalize_anchor_lookup(anchor);
                    if !wanted.is_empty() && !slugs.contains(&wanted) {
                        let detail = format!("Heading anchor '#{anchor}' not found in target file");
                        issues.push(ValidationIssue {
                            file: rel_md.clone(),
                            line: line_no,
                            link: href,
                            reason: "missing_anchor".to_string(),
                            detail,
                        });
                    }
                }
            }

            // 2. Check stale prose `Status: open` / `Status: in-progress` against completed tasks.
            if !completed_ids.is_empty() {
                let low = stripped_code.to_ascii_lowercase();
                if low.contains("status:")
                    && (low.contains("open")
                        || low.contains("in-progress")
                        || low.contains("in_progress"))
                {
                    for done_id in completed_ids {
                        let d_low = done_id.to_ascii_lowercase();
                        if low.contains(&d_low)
                            || current_heading_raw.to_ascii_lowercase().contains(&d_low)
                        {
                            issues.push(ValidationIssue {
                                file: rel_md.clone(),
                                line: line_no,
                                link: done_id.clone(),
                                reason: "stale_prose_status".to_string(),
                                detail: format!(
                                    "Task '{done_id}' is `done` in store, but prose still marks status open/in-progress"
                                ),
                            });
                        }
                    }
                }
            }
        }
    }

    Ok(ValidationReport {
        ok: issues.is_empty(),
        files_scanned: md_files.len(),
        issue_count: issues.len(),
        issues,
    })
}

/// Extract GitHub-style heading anchor slugs with `-1`, `-2` duplicate counters per file.
pub fn extract_github_slugs_with_duplicates(markdown: &str) -> BTreeSet<String> {
    let headings = extract_markdown_headings(markdown);
    let mut counts: BTreeMap<String, usize> = BTreeMap::new();
    let mut slugs = BTreeSet::new();
    for h in headings {
        if h.slug.is_empty() {
            continue;
        }
        let count = counts.entry(h.slug.clone()).or_insert(0);
        if *count == 0 {
            slugs.insert(h.slug);
        } else {
            slugs.insert(format!("{}-{}", h.slug, *count));
        }
        *count += 1;
    }
    slugs
}

fn normalize_anchor_lookup(raw_anchor: &str) -> String {
    let trimmed = raw_anchor.trim().trim_start_matches('#');
    // Preserve trailing `-1` / `-2` numeric duplicate suffixes when normalizing.
    if let Some((base, num)) = trimmed.rsplit_once('-')
        && !base.is_empty()
        && !num.is_empty()
        && num.chars().all(|c| c.is_ascii_digit())
    {
        let slug_base = markdown_heading_slug(base);
        if !slug_base.is_empty() {
            return format!("{slug_base}-{num}");
        }
    }
    markdown_heading_slug(trimmed)
}

fn collect_markdown_and_symlinks(
    root: &Path,
    dir: &Path,
    md_files: &mut Vec<PathBuf>,
    issues: &mut Vec<ValidationIssue>,
) {
    let Ok(rd) = fs::read_dir(dir) else {
        return;
    };
    for ent in rd.flatten() {
        let name = ent.file_name();
        let name_str = name.to_string_lossy();
        if name_str.starts_with('.')
            || matches!(
                name_str.as_ref(),
                "node_modules" | "target" | "dist" | "vendor"
            )
        {
            continue;
        }
        let path = ent.path();
        let Ok(ft) = ent.file_type() else {
            continue;
        };
        if ft.is_symlink() {
            if fs::metadata(&path).is_err() {
                let rel = path
                    .strip_prefix(root)
                    .unwrap_or(path.as_path())
                    .to_string_lossy()
                    .replace('\\', "/");
                issues.push(ValidationIssue {
                    file: rel.clone(),
                    line: 1,
                    link: rel,
                    reason: "broken_symlink".to_string(),
                    detail: "Symlink target does not exist".to_string(),
                });
            }
            continue;
        }
        if ft.is_dir() {
            if name_str == "repo"
                && dir != root
                && dir.join("item.json").is_file()
                && dir.join("sessions").is_dir()
            {
                continue;
            }
            collect_markdown_and_symlinks(root, &path, md_files, issues);
        } else if ft.is_file()
            && path
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("md"))
        {
            md_files.push(path);
        }
    }
}

fn parse_fence_line(trimmed_start: &str) -> Option<(char, usize)> {
    let first = trimmed_start.chars().next()?;
    if first != '`' && first != '~' {
        return None;
    }
    let count = trimmed_start.chars().take_while(|&c| c == first).count();
    (count >= 3).then_some((first, count))
}

fn strip_inline_backtick_spans(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut in_ticks = false;
    for ch in line.chars() {
        if ch == '`' {
            in_ticks = !in_ticks;
        } else if !in_ticks {
            out.push(ch);
        }
    }
    out
}

fn extract_markdown_link_targets(line: &str) -> Vec<String> {
    let mut targets = Vec::new();
    let bytes = line.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'[' {
            let mut close_bracket = i + 1;
            let mut depth = 1usize;
            while close_bracket < bytes.len() && depth > 0 {
                if bytes[close_bracket] == b'[' {
                    depth += 1;
                } else if bytes[close_bracket] == b']' {
                    depth -= 1;
                    if depth == 0 {
                        break;
                    }
                }
                close_bracket += 1;
            }
            if depth == 0 && close_bracket + 1 < bytes.len() && bytes[close_bracket + 1] == b'(' {
                let mut close_paren = close_bracket + 2;
                let mut pdepth = 1usize;
                while close_paren < bytes.len() && pdepth > 0 {
                    if bytes[close_paren] == b'(' {
                        pdepth += 1;
                    } else if bytes[close_paren] == b')' {
                        pdepth -= 1;
                        if pdepth == 0 {
                            break;
                        }
                    }
                    close_paren += 1;
                }
                if pdepth == 0
                    && let Some(raw_inside) = line.get((close_bracket + 2)..close_paren)
                {
                    let trimmed = raw_inside.trim();
                    // Strip optional Markdown link title `[label](url "title")`.
                    let href = trimmed
                        .split_whitespace()
                        .next()
                        .unwrap_or("")
                        .trim_matches(|c| c == '<' || c == '>');
                    if !href.is_empty() {
                        targets.push(href.to_string());
                    }
                    i = close_paren + 1;
                    continue;
                }
            }
        }
        i += 1;
    }
    targets
}

fn is_external_or_ignored_href(href: &str) -> bool {
    let low = href.trim().to_ascii_lowercase();
    low.is_empty()
        || low.starts_with("http://")
        || low.starts_with("https://")
        || low.starts_with("mailto:")
        || low.starts_with("file://")
        || low.starts_with("conversation://")
        || low.starts_with("data:")
        || low.starts_with("tel:")
        || low.contains('<')
        || low.contains('>')
        || low.contains('{')
        || low.contains('}')
}

fn default_local_source() -> String {
    "local".to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PortfolioRemoteError {
    pub url: String,
    pub error: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PortfolioProjectSummary {
    pub project_id: String,
    pub path: String,
    #[serde(default = "default_local_source")]
    pub source: String,
    pub priority_rank: u8,
    pub status_bucket: String,
    pub waiting_on_you: Vec<String>,
    pub blocked_on_external: Vec<String>,
    pub external_liveness: BTreeMap<String, String>,
    pub stalled_in_progress: Vec<String>,
    pub ready_tasks: Vec<String>,
    pub in_progress_tasks: Vec<String>,
    pub done_count: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PortfolioReport {
    pub scanned_count: usize,
    pub stall_threshold_hours: u64,
    pub live_checked: bool,
    pub waiting_on_you_projects: Vec<String>,
    pub stalled_projects: Vec<String>,
    pub ready_projects: Vec<String>,
    pub blocked_on_external_projects: Vec<String>,
    pub projects: Vec<PortfolioProjectSummary>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub remote_errors: Vec<PortfolioRemoteError>,
}

pub fn build_portfolio_report(
    default_cwd: &Path,
    scan_dir: Option<&Path>,
    stall_hours: u64,
    check_live: bool,
) -> Result<PortfolioReport, CliError> {
    build_portfolio_report_with_remotes(default_cwd, scan_dir, stall_hours, check_live, &[])
}

pub fn build_portfolio_report_with_remotes(
    default_cwd: &Path,
    scan_dir: Option<&Path>,
    stall_hours: u64,
    check_live: bool,
    explicit_remotes: &[String],
) -> Result<PortfolioReport, CliError> {
    let home_opt = fc_core::FireclickHome::resolve().ok();
    Ok(build_portfolio_report_with_home_opt(
        default_cwd,
        scan_dir,
        stall_hours,
        check_live,
        explicit_remotes,
        home_opt.as_ref(),
    ))
}

pub fn build_portfolio_report_with_home(
    default_cwd: &Path,
    scan_dir: Option<&Path>,
    stall_hours: u64,
    check_live: bool,
    explicit_remotes: &[String],
    home: &fc_core::FireclickHome,
) -> Result<PortfolioReport, CliError> {
    Ok(build_portfolio_report_with_home_opt(
        default_cwd,
        scan_dir,
        stall_hours,
        check_live,
        explicit_remotes,
        Some(home),
    ))
}

fn build_portfolio_report_with_home_opt(
    default_cwd: &Path,
    scan_dir: Option<&Path>,
    stall_hours: u64,
    check_live: bool,
    explicit_remotes: &[String],
    home_opt: Option<&fc_core::FireclickHome>,
) -> PortfolioReport {
    let mut candidate_roots: Vec<PathBuf> = Vec::new();
    let mut registry_only_stores: Vec<fc_core::ProjectRegistryEntry> = Vec::new();
    let use_registry = scan_dir.is_some_and(|p| {
        let s = p.to_string_lossy();
        s.eq_ignore_ascii_case("registry") || s.eq_ignore_ascii_case("all")
    });
    if use_registry {
        candidate_roots.push(default_cwd.to_path_buf());
        if let Some(home) = home_opt {
            let projects = fc_core::ProjectRegistry::update_locked(&home.registry_path(), |reg| {
                let added = reg.backfill_from_stores_dir(&home.stores_dir());
                (reg.projects.clone(), added > 0)
            })
            .unwrap_or_else(|_| {
                fc_core::ProjectRegistry::load_or_default(&home.registry_path()).projects
            });
            for entry in projects.into_values() {
                if entry.isolated {
                    continue;
                }
                if !entry.workspace_root.as_os_str().is_empty() && entry.workspace_root.is_dir() {
                    candidate_roots.push(entry.workspace_root);
                } else if entry.open_task_count > 0 && entry.store_db_path().is_file() {
                    registry_only_stores.push(entry);
                }
            }
        }
    } else if let Some(scan) = scan_dir {
        discover_project_roots(scan, 0, 2, &mut candidate_roots);
    } else {
        candidate_roots.push(default_cwd.to_path_buf());
    }
    candidate_roots.sort();
    candidate_roots.dedup();

    let threshold_secs = i64::try_from(stall_hours.max(1).saturating_mul(3_600)).unwrap_or(86_400);
    let now_ts = std::env::var("FIRECLICK_NOW_UTC")
        .ok()
        .and_then(|s| s.trim().parse::<jiff::Timestamp>().ok())
        .unwrap_or_else(jiff::Timestamp::now);

    let mut seen_project_ids: BTreeSet<String> = BTreeSet::new();
    let mut projects = Vec::new();
    let mut remote_urls: Vec<String> = Vec::new();

    for root in candidate_roots {
        // Respect `[mounts]` / remote backend configuration before opening a local `AppRuntime`
        // so remote-mounted workspaces report their authoritative remote frontier rather than stale local DBs.
        if let Some(home) = home_opt
            && let Ok(cfg) =
                fc_core::ResolvedConfig::load_for_home(&root, home, &|k| std::env::var(k).ok())
            && cfg.backend.mode == fc_core::BackendMode::Remote
            && cfg.backend.url_trusted
            && let Some(ref raw_url) = cfg.backend.url
        {
            let trimmed = raw_url.trim().to_string();
            if !trimmed.is_empty() && !remote_urls.contains(&trimmed) {
                remote_urls.push(trimmed);
            }
            continue;
        }
        let runtime_res = match home_opt {
            Some(home) => AppRuntime::open_for_home(&root, home.clone()),
            None => AppRuntime::open(&root),
        };
        let Ok(rt) = runtime_res else {
            continue;
        };
        if !seen_project_ids.insert(rt.config.workspace.project_id.clone()) {
            continue;
        }
        if use_registry && rt.config.memory.isolated && root != default_cwd {
            continue;
        }
        let Ok((frontier, _)) = rt.frontier_status_json() else {
            continue;
        };

        let mut waiting_on_you: Vec<String> = frontier
            .needs_you
            .iter()
            .map(|d| format!("decision:{} ({})", d.id, d.title))
            .collect();
        let mut blocked_on_external: Vec<String> = Vec::new();
        let mut external_liveness: BTreeMap<String, String> = BTreeMap::new();

        for b in &frontier.blocked {
            let wait = b.waiting_on.as_deref().unwrap_or("").trim();
            let low = wait.to_ascii_lowercase();
            let depends_on_open_human_dec = b.links.iter().any(|l| {
                l.relation == LinkRelation::Requires
                    && l.target_kind == TargetKind::Entry
                    && frontier.needs_you.iter().any(|d| d.id == l.target_ref)
            });
            if depends_on_open_human_dec
                || low.starts_with("you:")
                || low.starts_with("human:")
                || low == "you"
                || low == "user"
            {
                waiting_on_you.push(format!("task:{} ({})", b.id, b.title));
            } else if !wait.is_empty() {
                blocked_on_external.push(format!("task:{} -> {}", b.id, wait));
                if check_live {
                    let liveness = probe_optional_gh_liveness(&root, wait);
                    external_liveness.insert(b.id.clone(), liveness);
                }
            }
        }

        let mut stalled_in_progress: Vec<String> = frontier.reclaimable_in_progress.clone();
        for t in &frontier.in_progress {
            if !stalled_in_progress.contains(&t.id)
                && let Ok(updated) = t.updated_at.parse::<jiff::Timestamp>()
                && (now_ts.as_second() - updated.as_second()) > threshold_secs
            {
                stalled_in_progress.push(t.id.clone());
            }
        }

        let ready_tasks: Vec<String> = frontier.ready.iter().map(|t| t.id.clone()).collect();
        let in_progress_tasks: Vec<String> =
            frontier.in_progress.iter().map(|t| t.id.clone()).collect();

        let (priority_rank, status_bucket) = if !waiting_on_you.is_empty() {
            (1u8, "waiting_on_you")
        } else if !stalled_in_progress.is_empty() {
            (2u8, "stalled_in_progress")
        } else if !ready_tasks.is_empty() {
            (3u8, "ready_now")
        } else if !blocked_on_external.is_empty() {
            (4u8, "blocked_on_external")
        } else if !in_progress_tasks.is_empty() {
            (5u8, "active_in_progress")
        } else {
            (6u8, "idle")
        };

        projects.push(PortfolioProjectSummary {
            project_id: rt.config.workspace.project_id.clone(),
            path: rt
                .config
                .workspace
                .workspace_root
                .to_string_lossy()
                .to_string(),
            source: "local".to_string(),
            priority_rank,
            status_bucket: status_bucket.to_string(),
            waiting_on_you,
            blocked_on_external,
            external_liveness,
            stalled_in_progress,
            ready_tasks,
            in_progress_tasks,
            done_count: frontier.done_count,
        });
    }

    for entry in registry_only_stores {
        if !seen_project_ids.insert(entry.project_id.clone()) {
            continue;
        }
        let Ok(store) = fc_core::KnowledgeStore::open_read_only(&entry.store_db_path()) else {
            continue;
        };
        let Ok(frontier) = store.frontier_summary() else {
            continue;
        };
        let waiting_on_you: Vec<String> = frontier
            .needs_you
            .iter()
            .map(|d| format!("decision:{} ({})", d.id, d.title))
            .collect();
        let ready_tasks: Vec<String> = frontier.ready.iter().map(|t| t.id.clone()).collect();
        let in_progress_tasks: Vec<String> =
            frontier.in_progress.iter().map(|t| t.id.clone()).collect();
        let blocked_on_external: Vec<String> = frontier
            .blocked
            .iter()
            .filter_map(|b| {
                let wait = b.waiting_on.as_deref()?.trim();
                (!wait.is_empty()).then(|| format!("task:{} -> {wait}", b.id))
            })
            .collect();
        let (priority_rank, status_bucket) = if !waiting_on_you.is_empty() {
            (1u8, "waiting_on_you")
        } else if !ready_tasks.is_empty() {
            (3u8, "ready_now")
        } else if !blocked_on_external.is_empty() {
            (4u8, "blocked_on_external")
        } else if !in_progress_tasks.is_empty() {
            (5u8, "active_in_progress")
        } else {
            (6u8, "idle")
        };
        projects.push(PortfolioProjectSummary {
            project_id: entry.project_id,
            path: entry.store_dir.to_string_lossy().to_string(),
            source: "local-registry".to_string(),
            priority_rank,
            status_bucket: status_bucket.to_string(),
            waiting_on_you,
            blocked_on_external,
            external_liveness: BTreeMap::new(),
            stalled_in_progress: Vec::new(),
            ready_tasks,
            in_progress_tasks,
            done_count: frontier.done_count,
        });
    }

    // Multi-scope remote portfolio sync: combine mounted remote workspaces, user-configured
    // `[portfolio].remotes`, and explicit CLI/MCP `--remote` URLs with strict per-remote failure isolation.
    let portfolio_cfg_res = match home_opt {
        Some(home) => {
            fc_core::ResolvedConfig::load_for_home(default_cwd, home, &|k| std::env::var(k).ok())
        }
        None => fc_core::ResolvedConfig::load(default_cwd),
    };
    if let Ok(cfg) = portfolio_cfg_res {
        for raw in cfg.portfolio.remotes {
            let trimmed = raw.trim().to_string();
            if !trimmed.is_empty() && !remote_urls.contains(&trimmed) {
                remote_urls.push(trimmed);
            }
        }
    }
    for raw in explicit_remotes {
        let trimmed = raw.trim().to_string();
        if !trimmed.is_empty() && !remote_urls.contains(&trimmed) {
            remote_urls.push(trimmed);
        }
    }

    let mut remote_errors: Vec<PortfolioRemoteError> = Vec::new();
    if !remote_urls.is_empty()
        && let Some(home) = home_opt
    {
        for url in &remote_urls {
            match fetch_remote_portfolio_projects(home, url, stall_hours, check_live) {
                Ok(mut remote_projects) => projects.append(&mut remote_projects),
                Err(err) => remote_errors.push(PortfolioRemoteError {
                    url: url.clone(),
                    error: err,
                }),
            }
        }
    }

    projects.sort_by(|a, b| {
        a.priority_rank
            .cmp(&b.priority_rank)
            .then_with(|| a.project_id.cmp(&b.project_id))
            .then_with(|| a.source.cmp(&b.source))
    });

    let waiting_on_you_projects = projects
        .iter()
        .filter(|p| !p.waiting_on_you.is_empty())
        .map(|p| p.project_id.clone())
        .collect();
    let stalled_projects = projects
        .iter()
        .filter(|p| !p.stalled_in_progress.is_empty())
        .map(|p| p.project_id.clone())
        .collect();
    let ready_projects = projects
        .iter()
        .filter(|p| !p.ready_tasks.is_empty())
        .map(|p| p.project_id.clone())
        .collect();
    let blocked_on_external_projects = projects
        .iter()
        .filter(|p| !p.blocked_on_external.is_empty())
        .map(|p| p.project_id.clone())
        .collect();

    PortfolioReport {
        scanned_count: projects.len(),
        stall_threshold_hours: stall_hours,
        live_checked: check_live,
        waiting_on_you_projects,
        stalled_projects,
        ready_projects,
        blocked_on_external_projects,
        projects,
        remote_errors,
    }
}

fn fetch_remote_portfolio_projects(
    home: &fc_core::FireclickHome,
    raw_url: &str,
    stall_hours: u64,
    check_live: bool,
) -> Result<Vec<PortfolioProjectSummary>, String> {
    use crate::backend::{ExecutionContext, RemoteSpaceAdapter, SpaceAdapter};
    use crate::ops::{CallerOrigin, SkillOp};

    let mut backend = RemoteSpaceAdapter::new(
        home.clone(),
        raw_url,
        vec![
            fc_core::Layer::Knowledge,
            fc_core::Layer::Tasks,
            fc_core::Layer::Workflow,
        ],
        false,
        std::time::Duration::from_secs(10),
    )
    .map_err(|e| e.to_string())?;
    let _ = backend.refresh_descriptor();
    let desc_project_id = backend.descriptor().project_id.clone();
    let ctx = ExecutionContext {
        caller: CallerOrigin::HumanOperator,
        enforce_layer_gates: false,
        single_workspace_only: false,
        allow_host_admin: true,
        restrict_consumer_ops: false,
    };

    // Query the remote workspace's single-space frontier via `/v1/space` (never initiating
    // server-side portfolio federation).
    let status_out = backend
        .execute(
            &ctx,
            SkillOp::Status {
                stream: None,
                orient: false,
                task_id: None,
                mode: None,
                scan_dir: None,
                stall_hours: None,
                live: false,
                all: false,
                fix: false,
                session_id: None,
                remotes: Vec::new(),
            },
        )
        .map_err(|e| e.to_string())?;
    let status_json = status_out.as_json();

    let source_tag = format!("remote:{raw_url}");
    if let Some(arr) = status_json.get("projects").and_then(Value::as_array) {
        let mut out = Vec::with_capacity(arr.len());
        for item in arr {
            if let Ok(mut summary) = serde_json::from_value::<PortfolioProjectSummary>(item.clone())
            {
                if summary.source == "local" {
                    summary.source.clone_from(&source_tag);
                }
                out.push(summary);
            }
        }
        return Ok(out);
    }

    // Synthesize a PortfolioProjectSummary from a single-workspace remote `fc_status` frontier.
    let project_id = status_json
        .get("project_id")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .map(ToString::to_string)
        .or_else(|| (!desc_project_id.trim().is_empty()).then_some(desc_project_id))
        .unwrap_or_else(|| raw_url.to_string());
    let waiting_on_you: Vec<String> = status_json
        .get("needs_you")
        .and_then(Value::as_array)
        .map_or_default(|arr| {
            arr.iter()
                .filter_map(|d| {
                    let id = d.get("id").and_then(Value::as_str)?;
                    let title = d.get("title").and_then(Value::as_str).unwrap_or("");
                    Some(format!("decision:{id} ({title})"))
                })
                .collect()
        });
    let ready_tasks: Vec<String> = status_json
        .get("ready")
        .and_then(Value::as_array)
        .map_or_default(|arr| {
            arr.iter()
                .filter_map(|t| t.get("id").and_then(Value::as_str).map(ToString::to_string))
                .collect()
        });
    let now_secs = jiff::Timestamp::now().as_second();
    let stall_secs = i64::try_from(stall_hours.saturating_mul(3600)).unwrap_or(i64::MAX);
    let mut in_progress_tasks = Vec::new();
    let mut stalled_in_progress = Vec::new();
    if let Some(arr) = status_json.get("in_progress").and_then(Value::as_array) {
        for t in arr {
            let Some(id) = t.get("id").and_then(Value::as_str) else {
                continue;
            };
            in_progress_tasks.push(id.to_string());
            if let Some(updated_raw) = t.get("updated_at").and_then(Value::as_str)
                && let Ok(updated_ts) = updated_raw.parse::<jiff::Timestamp>()
            {
                let age_secs = now_secs.saturating_sub(updated_ts.as_second());
                if age_secs >= stall_secs {
                    let age_hours = age_secs / 3600;
                    let title = t.get("title").and_then(Value::as_str).unwrap_or("");
                    stalled_in_progress.push(format!("{id} ({title}, stalled {age_hours}h)"));
                }
            }
        }
    }
    let mut blocked_on_external = Vec::new();
    let mut external_liveness = BTreeMap::new();
    if let Some(arr) = status_json.get("blocked").and_then(Value::as_array) {
        for t in arr {
            let Some(id) = t.get("id").and_then(Value::as_str) else {
                continue;
            };
            let wait = t.get("waiting_on").and_then(Value::as_str).unwrap_or("");
            blocked_on_external.push(format!("task:{id} -> {wait}"));
            if check_live && !wait.trim().is_empty() {
                external_liveness.insert(
                    wait.to_string(),
                    "remote-unchecked (external liveness checks only run on local host)"
                        .to_string(),
                );
            }
        }
    }
    let done_count = status_json
        .get("done_count")
        .and_then(Value::as_u64)
        .and_then(|n| usize::try_from(n).ok())
        .unwrap_or(0);
    let (priority_rank, status_bucket) = if !waiting_on_you.is_empty() {
        (1u8, "waiting_on_you")
    } else if !stalled_in_progress.is_empty() {
        (2u8, "stalled_in_progress")
    } else if !ready_tasks.is_empty() {
        (3u8, "ready_now")
    } else if !blocked_on_external.is_empty() {
        (4u8, "blocked_on_external")
    } else if !in_progress_tasks.is_empty() {
        (5u8, "active_in_progress")
    } else {
        (6u8, "idle")
    };

    Ok(vec![PortfolioProjectSummary {
        project_id,
        path: raw_url.to_string(),
        source: source_tag,
        priority_rank,
        status_bucket: status_bucket.to_string(),
        waiting_on_you,
        blocked_on_external,
        external_liveness,
        stalled_in_progress,
        ready_tasks,
        in_progress_tasks,
        done_count,
    }])
}

fn discover_project_roots(dir: &Path, depth: usize, max_depth: usize, out: &mut Vec<PathBuf>) {
    if dir.join(".git").exists() || dir.join(".fireclick/entries.jsonl").is_file() {
        out.push(dir.to_path_buf());
        if depth > 0 {
            return;
        }
    }
    if depth >= max_depth {
        return;
    }
    let Ok(rd) = fs::read_dir(dir) else {
        return;
    };
    for ent in rd.flatten() {
        let name = ent.file_name();
        let s = name.to_string_lossy();
        if s.starts_with('.') || matches!(s.as_ref(), "node_modules" | "target" | "dist") {
            continue;
        }
        let p = ent.path();
        if p.is_dir() {
            discover_project_roots(&p, depth + 1, max_depth, out);
        }
    }
}

fn probe_optional_gh_liveness(cwd: &Path, waiting_on: &str) -> String {
    // Only invoke `gh` when waiting_on looks like `gh:owner/repo#123` or `owner/repo#123` or `#123`.
    let cleaned = waiting_on
        .trim()
        .strip_prefix("external:")
        .unwrap_or(waiting_on.trim())
        .strip_prefix("gh:")
        .unwrap_or(waiting_on.trim());
    let Some((repo_opt, num_str)) = parse_github_ref(cleaned) else {
        return "unverified".to_string();
    };
    let mut cmd = Command::new("gh");
    cmd.current_dir(cwd)
        .args(["issue", "view", num_str, "--json", "state"]);
    if let Some(repo) = repo_opt {
        cmd.args(["--repo", repo]);
    }
    let Ok(out) = cmd.output() else {
        return "unverified".to_string();
    };
    if !out.status.success() {
        return "unverified".to_string();
    }
    let Ok(val) = serde_json::from_slice::<Value>(&out.stdout) else {
        return "unverified".to_string();
    };
    val.get("state")
        .and_then(Value::as_str)
        .map_or_else(|| "unverified".to_string(), str::to_ascii_lowercase)
}

fn parse_github_ref(raw: &str) -> Option<(Option<&str>, &str)> {
    let token = raw.split_whitespace().next()?;
    if let Some(num) = token.strip_prefix('#') {
        if !num.is_empty() && num.chars().all(|c| c.is_ascii_digit()) {
            return Some((None, num));
        }
        return None;
    }
    let (repo, num) = token.split_once('#')?;
    if repo.contains('/') && !num.is_empty() && num.chars().all(|c| c.is_ascii_digit()) {
        return Some((Some(repo), num));
    }
    None
}

pub fn format_validation_human(rep: &ValidationReport) -> String {
    if rep.ok {
        return format!(
            "Validation passed: {} Markdown file(s) scanned, 0 broken links/anchors/symlinks or stale statuses.",
            rep.files_scanned
        );
    }
    let mut out = format!(
        "Validation found {} issue(s) across {} Markdown file(s):\n",
        rep.issue_count, rep.files_scanned
    );
    for issue in &rep.issues {
        out.push_str(&format!(
            "- {}:{} [{}] `{}` — {}\n",
            issue.file, issue.line, issue.reason, issue.link, issue.detail
        ));
    }
    out.trim_end().to_string()
}

pub fn format_portfolio_human(rep: &PortfolioReport) -> String {
    let mut out = format!(
        "# Fireclick Portfolio ({} workspace(s), stall > {}h)\n",
        rep.scanned_count, rep.stall_threshold_hours
    );
    for p in &rep.projects {
        let src_badge = if p.source == "local" {
            String::new()
        } else {
            format!(" [{}]", p.source)
        };
        out.push_str(&format!(
            "- **{}** (`{}`){} [{}] — waiting_on_you={}, stalled={}, ready={}, blocked_external={}, done={}\n",
            p.project_id,
            p.path,
            src_badge,
            p.status_bucket,
            p.waiting_on_you.len(),
            p.stalled_in_progress.len(),
            p.ready_tasks.len(),
            p.blocked_on_external.len(),
            p.done_count
        ));
    }
    if !rep.remote_errors.is_empty() {
        out.push_str("\n## Remote sync warnings\n");
        for err in &rep.remote_errors {
            out.push_str(&format!("- `{}`: {}\n", err.url, err.error));
        }
    }
    out.trim_end().to_string()
}

pub fn validation_report_to_json(rep: &ValidationReport) -> Value {
    serde_json::to_value(rep).unwrap_or_else(|_| json!({ "ok": rep.ok }))
}

pub fn portfolio_report_to_json(rep: &PortfolioReport) -> Value {
    serde_json::to_value(rep).unwrap_or_else(|_| json!({ "scanned_count": rep.scanned_count }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn validator_handles_fences_duplicate_slugs_broken_links_and_stale_status()
    -> Result<(), Box<dyn std::error::Error>> {
        let tmp = TempDir::new()?;
        let root = tmp.path();
        fs::create_dir_all(root.join("docs"))?;
        fs::write(
            root.join("docs/guide.md"),
            "# Guide\n\n## Setup\nOne.\n\n## Setup\nTwo.\n",
        )?;
        fs::write(
            root.join("README.md"),
            [
                "# Root",
                "Good duplicate anchor: [Second Setup](docs/guide.md#setup-1) and [Self](#root).",
                "```markdown",
                "# Fake Heading",
                "[Ignored Fence Link](docs/missing.md#nope)",
                "```",
                "Inline code `[Ignored Inline](docs/missing2.md)` is also ignored.",
                "Bad anchor: [Bad](docs/guide.md#setup-5) and bad file: [Missing](docs/absent.md).",
                "### task-done-1",
                "Status: in-progress",
            ]
            .join("\n"),
        )?;

        let mut completed = BTreeSet::new();
        completed.insert("task-done-1".to_string());

        let rep = validate_directory_with_completed_ids(root, &completed)?;
        assert!(!rep.ok);
        let reasons: Vec<&str> = rep.issues.iter().map(|i| i.reason.as_str()).collect();
        assert_eq!(
            reasons,
            vec!["missing_anchor", "missing_file", "stale_prose_status"]
        );
        Ok(())
    }

    #[test]
    fn multi_scope_remote_portfolio_sync_merges_live_remote_and_isolates_failures()
    -> Result<(), Box<dyn std::error::Error>> {
        use axum::{Json, Router, routing::post};

        let std_listener = std::net::TcpListener::bind("127.0.0.1:0")?;
        let addr = std_listener.local_addr()?;
        std_listener.set_nonblocking(true)?;

        let app = Router::new().route(
            "/v1/space",
            post(|Json(_body): Json<Value>| async move {
                let payload = json!({
                    "scanned_count": 1,
                    "stall_threshold_hours": 24,
                    "live_checked": false,
                    "waiting_on_you_projects": ["remote-billing"],
                    "stalled_projects": [],
                    "ready_projects": [],
                    "blocked_on_external_projects": [],
                    "projects": [{
                        "project_id": "remote-billing",
                        "path": "/srv/remote-billing",
                        "source": "local",
                        "priority_rank": 1,
                        "status_bucket": "waiting_on_you",
                        "waiting_on_you": ["decision:dec-tax-provider (Choose tax API)"],
                        "blocked_on_external": [],
                        "external_liveness": {},
                        "stalled_in_progress": [],
                        "ready_tasks": [],
                        "in_progress_tasks": [],
                        "done_count": 4
                    }]
                });
                Json(json!({
                    "ok": true,
                    "out": crate::ops::SkillOut::Status(payload),
                }))
            }),
        );

        let (shutdown_tx, shutdown_rx) = tokio::sync::oneshot::channel::<()>();
        let server_thread = std::thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("tokio rt");
            rt.block_on(async move {
                let listener = tokio::net::TcpListener::from_std(std_listener).expect("tcp");
                let _ = axum::serve(listener, app)
                    .with_graceful_shutdown(async {
                        let _ = shutdown_rx.await;
                    })
                    .await;
            });
        });

        let tmp = TempDir::new()?;
        let home = fc_core::FireclickHome::from_path(tmp.path().join("fc-home"));
        let local_ws = tmp.path().join("local-service");
        fs::create_dir_all(&local_ws)?;
        let rt_local = AppRuntime::open_for_home(&local_ws, home.clone())?;
        rt_local.store.create_task(fc_core::NewTask::new(
            fc_core::ScopeRef::project(&rt_local.config.workspace.project_id),
            "Add health probe",
            "Expose /healthz",
            "curl returns 200",
        ))?;

        let live_url = format!("http://{addr}/mcp");
        let unreachable_url = "http://127.0.0.1:1/mcp".to_string();
        let rep = build_portfolio_report_with_home(
            &local_ws,
            None,
            24,
            false,
            &[live_url.clone(), unreachable_url.clone()],
            &home,
        )?;

        let _ = shutdown_tx.send(());
        let _ = server_thread.join();

        assert_eq!(rep.scanned_count, 2);
        assert_eq!(rep.projects[0].project_id, "remote-billing");
        assert_eq!(rep.projects[0].source, format!("remote:{live_url}"));
        assert_eq!(rep.waiting_on_you_projects, vec!["remote-billing"]);
        assert_eq!(rep.projects[1].source, "local");
        assert_eq!(
            rep.ready_projects,
            vec![rt_local.config.workspace.project_id]
        );
        assert_eq!(rep.remote_errors.len(), 1);
        assert_eq!(rep.remote_errors[0].url, unreachable_url);
        let human = format_portfolio_human(&rep);
        assert!(human.contains("remote-billing"));
        assert!(human.contains("Remote sync warnings"));
        Ok(())
    }

    #[test]
    fn validate_directory_rejects_links_escaping_workspace_root()
    -> Result<(), Box<dyn std::error::Error>> {
        let tmp = TempDir::new()?;
        let ws = tmp.path().join("workspace");
        fs::create_dir_all(&ws)?;
        let outside = tmp.path().join("outside.md");
        fs::write(&outside, "# Secret Outside\n")?;
        fs::write(
            ws.join("README.md"),
            "See [outside](../outside.md#secret-outside) for details.\n",
        )?;

        let rep = validate_directory_with_completed_ids(&ws, &BTreeSet::new())?;
        assert!(!rep.ok);
        assert!(
            rep.issues.iter().any(|i| i.reason == "escapes_root"),
            "expected escapes_root issue, got {:?}",
            rep.issues
        );
        Ok(())
    }
}
