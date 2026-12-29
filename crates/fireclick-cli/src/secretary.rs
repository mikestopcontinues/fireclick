use std::path::PathBuf;
use std::process::Command;

use fc_core::{
    ActivePeerSession, Authority, Entry, EntryKind, FireclickHome, KnowledgeStore, ProjectRegistry,
    TaskStatus,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::runtime::{AppRuntime, CliError};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SecretaryDecisionCard {
    pub id: String,
    pub title: String,
    pub body: String,
    pub recommended: Option<String>,
    pub options: Vec<String>,
    pub updated_at: String,
    pub answer_cmd: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SecretaryProjectCard {
    pub slug: String,
    pub project_id: String,
    pub path: String,
    pub branch: String,
    pub dirty_files: usize,
    pub needs_you: Vec<SecretaryDecisionCard>,
    pub active_peers: Vec<ActivePeerSession>,
    pub in_progress_tasks: Vec<String>,
    pub ready_count: usize,
    pub stale_count: usize,
    pub done_count: usize,
    pub attention_score: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SecretaryReport {
    pub generated_at: String,
    pub total_projects: usize,
    pub projects_needing_you: usize,
    pub total_open_decisions: usize,
    pub total_active_peers: usize,
    pub cards: Vec<SecretaryProjectCard>,
}

fn git_branch_and_dirty_count(path: &std::path::Path) -> (String, usize) {
    if !path.is_dir() {
        return (String::new(), 0);
    }
    let branch = Command::new("git")
        .args(["rev-parse", "--abbrev-ref", "HEAD"])
        .current_dir(path)
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map_or_default(|o| String::from_utf8_lossy(&o.stdout).trim().to_string());
    let dirty = Command::new("git")
        .args(["status", "--porcelain"])
        .current_dir(path)
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map_or(0, |o| {
            String::from_utf8_lossy(&o.stdout)
                .lines()
                .filter(|l| !l.trim().is_empty())
                .count()
        });
    (branch, dirty)
}

fn extract_decision_card(slug: &str, entry: &Entry) -> SecretaryDecisionCard {
    let mut recommended: Option<String> = None;
    let mut options: Vec<String> = Vec::new();
    for line in entry.body.lines() {
        let t = line.trim();
        if let Some(rest) = t.strip_prefix("Recommended:") {
            recommended = Some(rest.trim().to_string());
        } else if t.starts_with("- ")
            || t.starts_with("A.")
            || t.starts_with("B.")
            || t.starts_with("C.")
            || t.starts_with("**A.")
            || t.starts_with("**B.")
            || t.starts_with("**C.")
        {
            options.push(t.to_string());
        }
    }
    SecretaryDecisionCard {
        id: entry.id.clone(),
        title: entry.title.clone(),
        body: entry.body.clone(),
        recommended,
        options,
        updated_at: entry.updated_at.clone(),
        answer_cmd: format!(
            "fireclick secretary answer {} {} --answer \"...\"",
            slug, entry.id
        ),
    }
}

/// Builds an always-up-to-date read-only cross-project Secretary view over all non-isolated
/// registered workspaces in `~/.agents/fireclick/registry.json`.
pub fn build_secretary_report(
    home: &FireclickHome,
    include_quiet: bool,
) -> Result<SecretaryReport, CliError> {
    let registry = ProjectRegistry::load(&home.registry_path())?;
    let mut cards: Vec<SecretaryProjectCard> = Vec::new();

    for proj in registry.projects.values() {
        if proj.isolated {
            continue;
        }
        let ws_path = PathBuf::from(&proj.workspace_root);
        if !ws_path.is_dir() {
            continue;
        }
        // Respect `[mounts]` / remote backend selection so remote-mounted workspaces do not
        // surface stale local databases in Secretary reports.
        if let Ok(cfg) =
            fc_core::ResolvedConfig::load_for_home(&ws_path, home, &|k| std::env::var(k).ok())
            && cfg.backend.mode == fc_core::BackendMode::Remote
        {
            continue;
        }
        let db_path = home.stores_dir().join(&proj.project_id).join("store.db");
        if !db_path.is_file() {
            continue;
        }
        let Ok(store) = KnowledgeStore::open_read_only(&db_path) else {
            continue;
        };
        let entries = store.list_active_entries().unwrap_or_default();
        let tasks = store.list_all_tasks().unwrap_or_default();
        let active_peers = store
            .list_active_peer_sessions("", 1_800)
            .unwrap_or_default();

        let needs_you: Vec<SecretaryDecisionCard> = entries
            .iter()
            .filter(|e| e.kind == EntryKind::Decision && e.open_decision)
            .map(|e| extract_decision_card(&proj.slug, e))
            .collect();

        let in_progress_tasks: Vec<String> = tasks
            .iter()
            .filter(|t| t.status == TaskStatus::InProgress)
            .map(|t| t.title.clone())
            .collect();
        let ready_count = tasks
            .iter()
            .filter(|t| t.status == TaskStatus::Open)
            .count();
        let stale_count = tasks
            .iter()
            .filter(|t| t.status == TaskStatus::Stale)
            .count();
        let done_count = tasks
            .iter()
            .filter(|t| t.status == TaskStatus::Done)
            .count();

        let (branch, dirty_files) = git_branch_and_dirty_count(&ws_path);

        let attention_score = needs_you.len() * 100
            + stale_count * 25
            + active_peers.len() * 15
            + in_progress_tasks.len() * 10
            + usize::from(dirty_files > 0) * 5;

        if !include_quiet && attention_score == 0 {
            continue;
        }

        cards.push(SecretaryProjectCard {
            slug: proj.slug.clone(),
            project_id: proj.project_id.clone(),
            path: proj.workspace_root.display().to_string(),
            branch,
            dirty_files,
            needs_you,
            active_peers,
            in_progress_tasks,
            ready_count,
            stale_count,
            done_count,
            attention_score,
        });
    }

    cards.sort_by(|a, b| {
        b.attention_score
            .cmp(&a.attention_score)
            .then_with(|| a.slug.cmp(&b.slug))
    });

    let projects_needing_you = cards.iter().filter(|c| !c.needs_you.is_empty()).count();
    let total_open_decisions = cards.iter().map(|c| c.needs_you.len()).sum();
    let total_active_peers = cards.iter().map(|c| c.active_peers.len()).sum();

    Ok(SecretaryReport {
        generated_at: jiff::Timestamp::now().to_string(),
        total_projects: cards.len(),
        projects_needing_you,
        total_open_decisions,
        total_active_peers,
        cards,
    })
}

/// Answers an open decision inside a registered project directly from the cross-project Secretary,
/// preserving verbatim human provenance and syncing `.fireclick/entries.jsonl` when enabled.
pub fn secretary_answer_decision(
    home: &FireclickHome,
    project_slug: &str,
    decision_id: &str,
    answer: &str,
) -> Result<Value, CliError> {
    let registry = ProjectRegistry::load(&home.registry_path())?;
    let entry = registry
        .resolve_project(project_slug)
        .map_err(|e| CliError::Usage(format!("cannot resolve project '{project_slug}': {e}")))?;
    let ws_path = PathBuf::from(&entry.workspace_root);
    if !ws_path.is_dir() {
        return Err(CliError::Usage(format!(
            "project '{}' workspace path does not exist: {}",
            entry.slug,
            entry.workspace_root.display()
        )));
    }
    if let Ok(cfg) =
        fc_core::ResolvedConfig::load_for_home(&ws_path, home, &|k| std::env::var(k).ok())
        && cfg.backend.mode == fc_core::BackendMode::Remote
    {
        return Err(CliError::Usage(format!(
            "project '{}' is mounted to remote backend ({}); run `fireclick --cwd {} decide answer {decision_id} ...` to route through the authoritative remote Space adapter.",
            entry.slug,
            cfg.backend.url.as_deref().unwrap_or("<remote>"),
            ws_path.display()
        )));
    }
    let runtime = AppRuntime::open(&ws_path)?;
    let resolved = runtime.store.answer_decision(
        decision_id,
        answer,
        answer,
        Some(Authority::HumanDecided),
    )?;
    let proj_warn = runtime.sync_projection_committed_warning();
    let mut out = json!({
        "ok": true,
        "project": entry.slug,
        "project_id": entry.project_id,
        "decision_id": resolved.id,
        "title": resolved.title,
        "answer": answer,
        "open_decision": resolved.open_decision,
    });
    if let Some(w) = proj_warn
        && let Some(obj) = out.as_object_mut()
    {
        obj.insert("projection_warning".to_string(), Value::String(w));
    }
    Ok(out)
}

pub fn format_secretary_human(rep: &SecretaryReport) -> String {
    let mut out = String::new();
    out.push_str(&format!(
        "# Fireclick Secretary ({} active project(s), {} open decision(s), {} live peer(s))\n",
        rep.total_projects, rep.total_open_decisions, rep.total_active_peers
    ));
    if rep.cards.is_empty() {
        out.push_str("\nAll registered projects are quiet (no open decisions, stale items, or live peers).\n");
        return out;
    }
    for card in &rep.cards {
        out.push_str(&format!(
            "\n## {} (`{}`{})\n",
            card.slug,
            if card.branch.is_empty() {
                "no-git"
            } else {
                &card.branch
            },
            if card.dirty_files > 0 {
                format!(", {} dirty file(s)", card.dirty_files)
            } else {
                String::new()
            }
        ));
        if !card.active_peers.is_empty() {
            for peer in &card.active_peers {
                out.push_str(&format!(
                    "- Live peer ({}): branch `{}` — recent files: {}\n",
                    peer.harness,
                    peer.branch,
                    if peer.recent_paths.is_empty() {
                        "none".to_string()
                    } else {
                        peer.recent_paths.join(", ")
                    }
                ));
            }
        }
        if !card.in_progress_tasks.is_empty() {
            out.push_str(&format!(
                "- In progress ({}): {}\n",
                card.in_progress_tasks.len(),
                card.in_progress_tasks.join("; ")
            ));
        }
        if card.stale_count > 0 || card.ready_count > 0 {
            out.push_str(&format!(
                "- Queue: {} ready, {} stale, {} done\n",
                card.ready_count, card.stale_count, card.done_count
            ));
        }
        if !card.needs_you.is_empty() {
            out.push_str("- **Needs you:**\n");
            for (idx, dec) in card.needs_you.iter().enumerate() {
                let clean_title = dec.title.replace("**", "");
                out.push_str(&format!("  {}. **{}**\n", idx + 1, clean_title.trim()));
                let mut body_lines: Vec<&str> = dec
                    .body
                    .lines()
                    .map(str::trim)
                    .filter(|l| !l.is_empty())
                    .collect();
                if body_lines
                    .first()
                    .is_some_and(|first| first.replace("**", "").trim() == clean_title.trim())
                {
                    body_lines.remove(0);
                }
                let body_compact: String = body_lines
                    .into_iter()
                    .take(6)
                    .map(|l| format!("     {l}"))
                    .collect::<Vec<_>>()
                    .join("\n");
                if !body_compact.is_empty() {
                    out.push_str(&format!("{body_compact}\n"));
                }
                out.push_str(&format!("     Reply: `{}`\n", dec.answer_cmd));
            }
        }
    }
    out
}
