use std::collections::{BTreeSet, HashMap};
use std::path::PathBuf;

use clap::ValueEnum;
use fc_core::{
    Anchor, ArchivedTurn, Entry, EntryKind, EntryStatus, FrontierSummary, Layer, LinkRelation,
    SessionMetadata, SessionSearchHit, TargetKind, TaskRecord, TaskStatus, redact_secrets,
};
use serde::Serialize;

use crate::runtime::{AppRuntime, CliError};

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum InspectorTab {
    #[value(name = "entries", alias = "l1", alias = "kb")]
    Entries,
    #[value(name = "tasks", alias = "task", alias = "frontier", alias = "dag")]
    Tasks,
    #[value(name = "sessions", alias = "session", alias = "l2")]
    Sessions,
}

impl InspectorTab {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Entries => "entries",
            Self::Tasks => "tasks",
            Self::Sessions => "sessions",
        }
    }

    pub const fn index(self) -> usize {
        match self {
            Self::Entries => 0,
            Self::Tasks => 1,
            Self::Sessions => 2,
        }
    }

    pub const fn next(self) -> Self {
        match self {
            Self::Entries => Self::Tasks,
            Self::Tasks => Self::Sessions,
            Self::Sessions => Self::Entries,
        }
    }

    pub const fn prev(self) -> Self {
        match self {
            Self::Entries => Self::Sessions,
            Self::Tasks => Self::Entries,
            Self::Sessions => Self::Tasks,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FrontierBucket {
    NeedsYou,
    Stale,
    InProgress,
    Ready,
    Blocked,
    Done,
    Canceled,
}

impl FrontierBucket {
    pub const fn badge(self) -> &'static str {
        match self {
            Self::NeedsYou => "[NEEDS YOU / BLOCKED]",
            Self::Stale => "[STALE]",
            Self::InProgress => "[IN PROGRESS]",
            Self::Ready => "[READY]",
            Self::Blocked => "[BLOCKED]",
            Self::Done => "[DONE]",
            Self::Canceled => "[CANCELED]",
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::NeedsYou => "needs_you",
            Self::Stale => "stale",
            Self::InProgress => "in_progress",
            Self::Ready => "ready",
            Self::Blocked => "blocked",
            Self::Done => "done",
            Self::Canceled => "canceled",
        }
    }

    pub const fn is_actionable(self) -> bool {
        !matches!(self, Self::Done | Self::Canceled)
    }

    pub const fn is_blocked_any(self) -> bool {
        matches!(self, Self::NeedsYou | Self::Blocked)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum JumpTarget {
    Entry {
        id: String,
    },
    Task {
        id: String,
    },
    Session {
        session_id: String,
        turn_index: Option<usize>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TaskEdge {
    pub relation: LinkRelation,
    pub target_kind: TargetKind,
    pub target_ref: String,
    pub target_title: Option<String>,
    pub badge: String,
    pub detail_note: Option<String>,
    pub is_problem: bool,
    pub jump_target: Option<JumpTarget>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DependentEdge {
    pub relation: LinkRelation,
    pub task_id: String,
    pub title: String,
    pub bucket: FrontierBucket,
    pub badge: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TaskNode {
    pub record: TaskRecord,
    pub stored_status: TaskStatus,
    pub effective_status: TaskStatus,
    pub bucket: FrontierBucket,
    pub upstream_requires: Vec<TaskEdge>,
    pub upstream_uses: Vec<TaskEdge>,
    pub downstream_dependents: Vec<DependentEdge>,
}

impl TaskNode {
    pub fn navigable_targets(&self) -> Vec<(String, bool, JumpTarget)> {
        let mut targets = Vec::new();
        for edge in &self.upstream_requires {
            if let Some(ref jt) = edge.jump_target {
                targets.push((
                    format!("requires {}:{}", edge.target_kind.as_str(), edge.target_ref),
                    edge.is_problem,
                    jt.clone(),
                ));
            }
        }
        for edge in &self.upstream_uses {
            if let Some(ref jt) = edge.jump_target {
                targets.push((
                    format!("uses {}:{}", edge.target_kind.as_str(), edge.target_ref),
                    edge.is_problem,
                    jt.clone(),
                ));
            }
        }
        for dep in &self.downstream_dependents {
            targets.push((
                format!("dependent task:{}", dep.task_id),
                matches!(dep.bucket, FrontierBucket::Stale | FrontierBucket::NeedsYou),
                JumpTarget::Task {
                    id: dep.task_id.clone(),
                },
            ));
        }
        targets
    }

    pub fn default_edge_index(&self) -> usize {
        let req_nav_count = self
            .upstream_requires
            .iter()
            .filter(|e| e.jump_target.is_some())
            .count();

        if self.bucket == FrontierBucket::Stale {
            let mut uses_idx = 0usize;
            for edge in &self.upstream_uses {
                if edge.jump_target.is_some() {
                    if edge.is_problem {
                        return req_nav_count + uses_idx;
                    }
                    uses_idx += 1;
                }
            }
        }

        let all = self.navigable_targets();
        all.iter()
            .position(|(_, is_problem, _)| *is_problem)
            .unwrap_or(0)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct EntryTaskRef {
    pub relation: LinkRelation,
    pub task_id: String,
    pub title: String,
    pub badge: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct EntryNode {
    pub entry: Entry,
    pub has_drifted_anchor: bool,
    pub referenced_by_tasks: Vec<EntryTaskRef>,
}

#[derive(Debug, Clone, Default)]
pub struct InspectorData {
    pub project_id: String,
    pub enabled_layers: Vec<Layer>,
    pub entries: Vec<EntryNode>,
    pub tasks: Vec<TaskNode>,
    pub sessions: Vec<SessionMetadata>,
    pub harnesses: Vec<String>,
    pub frontier: FrontierSummary,
    pub active_entry_count: usize,
    pub drifted_entry_count: usize,
}

impl InspectorData {
    pub fn load(rt: &AppRuntime) -> Result<Self, CliError> {
        if rt.config.workspace.is_git_repo {
            let _ = rt
                .store
                .mark_drifted_anchors(&rt.config.workspace.workspace_root);
            let _ = rt.store.materialize_stale_tasks();
        }

        let raw_entries = rt.store.list_all_entries()?;
        let raw_tasks = rt.store.list_all_tasks()?;
        let frontier = rt.store.frontier_summary()?;

        let sess_ctx = rt.session_query_context(None, None);
        let sessions: Vec<SessionMetadata> = rt
            .sessions
            .list_sessions(&sess_ctx)?
            .into_iter()
            .map(redact_session_meta)
            .collect();

        let mut effective_by_task: HashMap<String, TaskStatus> = HashMap::new();
        for t in &raw_tasks {
            let eff = rt.store.effective_task_status(t).unwrap_or(t.status);
            effective_by_task.insert(t.id.clone(), eff);
        }

        Ok(Self::from_components(
            rt.config.workspace.project_id.clone(),
            rt.config.layers.clone(),
            &rt.config.workspace.workspace_root,
            rt.config.workspace.is_git_repo,
            raw_entries,
            raw_tasks,
            &effective_by_task,
            frontier,
            sessions,
        ))
    }

    #[allow(clippy::too_many_arguments)]
    pub fn from_components(
        project_id: String,
        enabled_layers: Vec<Layer>,
        workspace_root: &std::path::Path,
        is_git_repo: bool,
        raw_entries: Vec<Entry>,
        raw_tasks: Vec<TaskRecord>,
        effective_by_task: &HashMap<String, TaskStatus>,
        frontier: FrontierSummary,
        sessions: Vec<SessionMetadata>,
    ) -> Self {
        let mut harness_set = BTreeSet::new();
        for s in &sessions {
            if !s.harness.trim().is_empty() {
                harness_set.insert(s.harness.clone());
            }
        }
        let harnesses: Vec<String> = harness_set.into_iter().collect();

        let entries_by_id: HashMap<String, Entry> = raw_entries
            .iter()
            .map(|e| (e.id.clone(), redact_entry(e)))
            .collect();

        let tasks_by_id: HashMap<String, TaskRecord> = raw_tasks
            .iter()
            .map(|t| (t.id.clone(), redact_task(t)))
            .collect();

        // First compute buckets for every task so downstream edges carry accurate badges.
        let mut bucket_by_task: HashMap<String, FrontierBucket> = HashMap::new();
        for t in &raw_tasks {
            let eff = effective_by_task.get(&t.id).copied().unwrap_or(t.status);
            let bucket = classify_task_bucket(t, eff, effective_by_task, &entries_by_id);
            bucket_by_task.insert(t.id.clone(), bucket);
        }

        // Build downstream maps: task_id -> Vec<DependentEdge> and entry_id -> Vec<EntryTaskRef>.
        let mut downstream_by_task: HashMap<String, Vec<DependentEdge>> = HashMap::new();
        let mut refs_by_entry: HashMap<String, Vec<EntryTaskRef>> = HashMap::new();

        for t in &raw_tasks {
            let dep_bucket = bucket_by_task
                .get(&t.id)
                .copied()
                .unwrap_or(FrontierBucket::Ready);
            let clean_title = redact_secrets(&t.title);
            for link in &t.links {
                match link.target_kind {
                    TargetKind::Task => {
                        downstream_by_task
                            .entry(link.target_ref.clone())
                            .or_default()
                            .push(DependentEdge {
                                relation: link.relation,
                                task_id: t.id.clone(),
                                title: clean_title.clone(),
                                bucket: dep_bucket,
                                badge: dep_bucket.badge().to_string(),
                            });
                    }
                    TargetKind::Entry => {
                        refs_by_entry
                            .entry(link.target_ref.clone())
                            .or_default()
                            .push(EntryTaskRef {
                                relation: link.relation,
                                task_id: t.id.clone(),
                                title: clean_title.clone(),
                                badge: dep_bucket.badge().to_string(),
                            });
                    }
                    TargetKind::File
                    | TargetKind::SessionTurn
                    | TargetKind::Command
                    | TargetKind::Action
                    | TargetKind::Tool => {}
                }
            }
        }

        let mut task_nodes: Vec<TaskNode> = Vec::with_capacity(raw_tasks.len());
        for raw_task in raw_tasks {
            let stored_status = raw_task.status;
            let effective_status = effective_by_task
                .get(&raw_task.id)
                .copied()
                .unwrap_or(stored_status);
            let bucket = bucket_by_task
                .get(&raw_task.id)
                .copied()
                .unwrap_or(FrontierBucket::Ready);
            let clean_task = redact_task(&raw_task);

            let mut upstream_requires = Vec::new();
            let mut upstream_uses = Vec::new();

            for link in &clean_task.links {
                if link.relation == LinkRelation::Requires {
                    upstream_requires.push(resolve_requires_edge(
                        link,
                        &entries_by_id,
                        &tasks_by_id,
                        effective_by_task,
                    ));
                } else {
                    upstream_uses.push(resolve_uses_edge(
                        link,
                        &entries_by_id,
                        &tasks_by_id,
                        effective_by_task,
                        workspace_root,
                        is_git_repo,
                    ));
                }
            }

            let mut downstream_dependents = downstream_by_task
                .remove(&clean_task.id)
                .unwrap_or_default();
            downstream_dependents.sort_by(|a, b| {
                a.bucket
                    .cmp(&b.bucket)
                    .then_with(|| a.task_id.cmp(&b.task_id))
            });

            task_nodes.push(TaskNode {
                record: clean_task,
                stored_status,
                effective_status,
                bucket,
                upstream_requires,
                upstream_uses,
                downstream_dependents,
            });
        }

        task_nodes.sort_by(|a, b| {
            a.bucket
                .cmp(&b.bucket)
                .then_with(|| a.record.id.cmp(&b.record.id))
        });

        let mut active_entry_count = 0usize;
        let mut drifted_entry_count = 0usize;
        let mut entry_nodes: Vec<EntryNode> = Vec::with_capacity(raw_entries.len());

        for raw_entry in raw_entries {
            let clean_entry = redact_entry(&raw_entry);
            let has_drifted_anchor = clean_entry.anchors.iter().any(|a| a.drifted);
            if clean_entry.status == EntryStatus::Active {
                active_entry_count += 1;
                if has_drifted_anchor {
                    drifted_entry_count += 1;
                }
            }
            let mut referenced_by_tasks = refs_by_entry.remove(&clean_entry.id).unwrap_or_default();
            referenced_by_tasks.sort_by(|a, b| a.task_id.cmp(&b.task_id));

            entry_nodes.push(EntryNode {
                entry: clean_entry,
                has_drifted_anchor,
                referenced_by_tasks,
            });
        }

        entry_nodes.sort_by(|a, b| {
            entry_sort_key(a)
                .cmp(&entry_sort_key(b))
                .then_with(|| a.entry.id.cmp(&b.entry.id))
        });

        Self {
            project_id,
            enabled_layers,
            entries: entry_nodes,
            tasks: task_nodes,
            sessions,
            harnesses,
            frontier,
            active_entry_count,
            drifted_entry_count,
        }
    }
}

const fn entry_sort_key(node: &EntryNode) -> (u8, u8, u8) {
    let status_rank = match node.entry.status {
        EntryStatus::Active => 0,
        EntryStatus::Superseded => 1,
        EntryStatus::Withdrawn => 2,
    };
    let attn_rank = if node.entry.open_decision {
        0
    } else if node.has_drifted_anchor {
        1
    } else {
        2
    };
    let kind_rank = match node.entry.kind {
        EntryKind::Rule => 0,
        EntryKind::Decision => 1,
        EntryKind::Fact => 2,
    };
    (status_rank, attn_rank, kind_rank)
}

fn classify_task_bucket(
    task: &TaskRecord,
    effective_status: TaskStatus,
    effective_by_task: &HashMap<String, TaskStatus>,
    entries_by_id: &HashMap<String, Entry>,
) -> FrontierBucket {
    match effective_status {
        TaskStatus::Canceled => FrontierBucket::Canceled,
        TaskStatus::Done => FrontierBucket::Done,
        TaskStatus::Stale => FrontierBucket::Stale,
        TaskStatus::InProgress => FrontierBucket::InProgress,
        TaskStatus::Blocked | TaskStatus::Open => {
            let mut has_open_decision_blocker = false;
            let mut has_other_blocker = effective_status == TaskStatus::Blocked;

            for link in &task.links {
                if link.relation != LinkRelation::Requires {
                    continue;
                }
                match link.target_kind {
                    TargetKind::Entry => match entries_by_id.get(&link.target_ref) {
                        Some(entry) if entry.open_decision => {
                            has_open_decision_blocker = true;
                        }
                        Some(entry) if entry.status == EntryStatus::Active => {}
                        _ => {
                            has_other_blocker = true;
                        }
                    },
                    TargetKind::Task => {
                        if effective_by_task.get(&link.target_ref).copied()
                            != Some(TaskStatus::Done)
                        {
                            has_other_blocker = true;
                        }
                    }
                    TargetKind::File
                    | TargetKind::SessionTurn
                    | TargetKind::Command
                    | TargetKind::Action
                    | TargetKind::Tool => {}
                }
            }

            if has_open_decision_blocker {
                FrontierBucket::NeedsYou
            } else if has_other_blocker {
                FrontierBucket::Blocked
            } else {
                FrontierBucket::Ready
            }
        }
    }
}

fn resolve_requires_edge(
    link: &fc_core::Link,
    entries_by_id: &HashMap<String, Entry>,
    tasks_by_id: &HashMap<String, TaskRecord>,
    effective_by_task: &HashMap<String, TaskStatus>,
) -> TaskEdge {
    match link.target_kind {
        TargetKind::Entry => match entries_by_id.get(&link.target_ref) {
            Some(entry) if entry.open_decision => TaskEdge {
                relation: link.relation,
                target_kind: link.target_kind,
                target_ref: link.target_ref.clone(),
                target_title: Some(entry.title.clone()),
                badge: "[BLOCKING: open decision] [BLOCKED]".to_string(),
                detail_note: Some("awaiting human decision".to_string()),
                is_problem: true,
                jump_target: Some(JumpTarget::Entry {
                    id: entry.id.clone(),
                }),
            },
            Some(entry) if entry.status == EntryStatus::Withdrawn => TaskEdge {
                relation: link.relation,
                target_kind: link.target_kind,
                target_ref: link.target_ref.clone(),
                target_title: Some(entry.title.clone()),
                badge: "[BLOCKING: withdrawn] [BLOCKED]".to_string(),
                detail_note: None,
                is_problem: true,
                jump_target: Some(JumpTarget::Entry {
                    id: entry.id.clone(),
                }),
            },
            Some(entry) if entry.status == EntryStatus::Superseded => TaskEdge {
                relation: link.relation,
                target_kind: link.target_kind,
                target_ref: link.target_ref.clone(),
                target_title: Some(entry.title.clone()),
                badge: "[BLOCKING: superseded] [BLOCKED]".to_string(),
                detail_note: None,
                is_problem: true,
                jump_target: Some(JumpTarget::Entry {
                    id: entry.id.clone(),
                }),
            },
            Some(entry) => TaskEdge {
                relation: link.relation,
                target_kind: link.target_kind,
                target_ref: link.target_ref.clone(),
                target_title: Some(entry.title.clone()),
                badge: "[RESOLVED: answered]".to_string(),
                detail_note: None,
                is_problem: false,
                jump_target: Some(JumpTarget::Entry {
                    id: entry.id.clone(),
                }),
            },
            None => TaskEdge {
                relation: link.relation,
                target_kind: link.target_kind,
                target_ref: link.target_ref.clone(),
                target_title: None,
                badge: "[BLOCKING: missing decision] [BLOCKED]".to_string(),
                detail_note: None,
                is_problem: true,
                jump_target: None,
            },
        },
        TargetKind::Task => match tasks_by_id.get(&link.target_ref) {
            Some(dep) => {
                let eff = effective_by_task
                    .get(&dep.id)
                    .copied()
                    .unwrap_or(dep.status);
                let (badge, is_problem) = if eff == TaskStatus::Done {
                    ("[RESOLVED: done]".to_string(), false)
                } else {
                    (format!("[BLOCKING: task {}] [BLOCKED]", eff.as_str()), true)
                };
                TaskEdge {
                    relation: link.relation,
                    target_kind: link.target_kind,
                    target_ref: link.target_ref.clone(),
                    target_title: Some(dep.title.clone()),
                    badge,
                    detail_note: None,
                    is_problem,
                    jump_target: Some(JumpTarget::Task { id: dep.id.clone() }),
                }
            }
            None => TaskEdge {
                relation: link.relation,
                target_kind: link.target_kind,
                target_ref: link.target_ref.clone(),
                target_title: None,
                badge: "[BLOCKING: missing task] [BLOCKED]".to_string(),
                detail_note: None,
                is_problem: true,
                jump_target: None,
            },
        },
        TargetKind::File => TaskEdge {
            relation: link.relation,
            target_kind: link.target_kind,
            target_ref: link.target_ref.clone(),
            target_title: None,
            badge: "[FILE]".to_string(),
            detail_note: None,
            is_problem: false,
            jump_target: None,
        },
        TargetKind::SessionTurn => TaskEdge {
            relation: link.relation,
            target_kind: link.target_kind,
            target_ref: link.target_ref.clone(),
            target_title: None,
            badge: "[SESSION TURN]".to_string(),
            detail_note: None,
            is_problem: false,
            jump_target: parse_session_turn_jump(&link.target_ref),
        },
        TargetKind::Command | TargetKind::Action | TargetKind::Tool => TaskEdge {
            relation: link.relation,
            target_kind: link.target_kind,
            target_ref: link.target_ref.clone(),
            target_title: None,
            badge: format!("[{}]", link.target_kind.as_str().to_ascii_uppercase()),
            detail_note: None,
            is_problem: false,
            jump_target: None,
        },
    }
}

fn resolve_uses_edge(
    link: &fc_core::Link,
    entries_by_id: &HashMap<String, Entry>,
    tasks_by_id: &HashMap<String, TaskRecord>,
    effective_by_task: &HashMap<String, TaskStatus>,
    workspace_root: &std::path::Path,
    has_workspace: bool,
) -> TaskEdge {
    match link.target_kind {
        TargetKind::Entry => match entries_by_id.get(&link.target_ref) {
            Some(entry) if entry.status == EntryStatus::Superseded => TaskEdge {
                relation: link.relation,
                target_kind: link.target_kind,
                target_ref: link.target_ref.clone(),
                target_title: Some(entry.title.clone()),
                badge: "[STALE: superseded]".to_string(),
                detail_note: None,
                is_problem: true,
                jump_target: Some(JumpTarget::Entry {
                    id: entry.id.clone(),
                }),
            },
            Some(entry) if entry.status == EntryStatus::Withdrawn => TaskEdge {
                relation: link.relation,
                target_kind: link.target_kind,
                target_ref: link.target_ref.clone(),
                target_title: Some(entry.title.clone()),
                badge: "[STALE: withdrawn]".to_string(),
                detail_note: None,
                is_problem: true,
                jump_target: Some(JumpTarget::Entry {
                    id: entry.id.clone(),
                }),
            },
            Some(entry) => {
                let drifted_specs: Vec<String> = entry
                    .anchors
                    .iter()
                    .filter(|a| a.drifted)
                    .map(Anchor::display_spec)
                    .collect();
                if drifted_specs.is_empty() {
                    TaskEdge {
                        relation: link.relation,
                        target_kind: link.target_kind,
                        target_ref: link.target_ref.clone(),
                        target_title: Some(entry.title.clone()),
                        badge: "[OK: active]".to_string(),
                        detail_note: None,
                        is_problem: false,
                        jump_target: Some(JumpTarget::Entry {
                            id: entry.id.clone(),
                        }),
                    }
                } else {
                    TaskEdge {
                        relation: link.relation,
                        target_kind: link.target_kind,
                        target_ref: link.target_ref.clone(),
                        target_title: Some(entry.title.clone()),
                        badge: "[STALE: anchor drifted] [DRIFTED]".to_string(),
                        detail_note: Some(format!("drifted: {}", drifted_specs.join(", "))),
                        is_problem: true,
                        jump_target: Some(JumpTarget::Entry {
                            id: entry.id.clone(),
                        }),
                    }
                }
            }
            None => TaskEdge {
                relation: link.relation,
                target_kind: link.target_kind,
                target_ref: link.target_ref.clone(),
                target_title: None,
                badge: "[MISSING: entry]".to_string(),
                detail_note: None,
                is_problem: true,
                jump_target: None,
            },
        },
        TargetKind::Task => match tasks_by_id.get(&link.target_ref) {
            Some(dep) => {
                let eff = effective_by_task
                    .get(&dep.id)
                    .copied()
                    .unwrap_or(dep.status);
                let is_problem = matches!(eff, TaskStatus::Stale | TaskStatus::Canceled);
                TaskEdge {
                    relation: link.relation,
                    target_kind: link.target_kind,
                    target_ref: link.target_ref.clone(),
                    target_title: Some(dep.title.clone()),
                    badge: format!("[task: {}]", eff.as_str()),
                    detail_note: None,
                    is_problem,
                    jump_target: Some(JumpTarget::Task { id: dep.id.clone() }),
                }
            }
            None => TaskEdge {
                relation: link.relation,
                target_kind: link.target_kind,
                target_ref: link.target_ref.clone(),
                target_title: None,
                badge: "[MISSING: task]".to_string(),
                detail_note: None,
                is_problem: true,
                jump_target: None,
            },
        },
        TargetKind::File => {
            let exists = !has_workspace || workspace_root.join(&link.target_ref).is_file();
            TaskEdge {
                relation: link.relation,
                target_kind: link.target_kind,
                target_ref: link.target_ref.clone(),
                target_title: None,
                badge: if exists {
                    "[OK: file]".to_string()
                } else {
                    "[DRIFTED: file missing]".to_string()
                },
                detail_note: None,
                is_problem: !exists,
                jump_target: None,
            }
        }
        TargetKind::SessionTurn => TaskEdge {
            relation: link.relation,
            target_kind: link.target_kind,
            target_ref: link.target_ref.clone(),
            target_title: None,
            badge: "[EVIDENCE: session_turn]".to_string(),
            detail_note: None,
            is_problem: false,
            jump_target: parse_session_turn_jump(&link.target_ref),
        },
        TargetKind::Command | TargetKind::Action | TargetKind::Tool => TaskEdge {
            relation: link.relation,
            target_kind: link.target_kind,
            target_ref: link.target_ref.clone(),
            target_title: None,
            badge: format!("[SCOPE: {}]", link.target_kind.as_str()),
            detail_note: None,
            is_problem: false,
            jump_target: None,
        },
    }
}

fn parse_session_turn_jump(raw: &str) -> Option<JumpTarget> {
    let stripped = raw
        .strip_prefix("evidence:session_turn:")
        .or_else(|| raw.strip_prefix("session_turn:"))
        .unwrap_or(raw);
    if let Some((sid, range)) = stripped.rsplit_once(':') {
        let first_turn = range
            .split('-')
            .next()
            .and_then(|s| s.trim().parse::<usize>().ok());
        if !sid.trim().is_empty() {
            return Some(JumpTarget::Session {
                session_id: sid.trim().to_string(),
                turn_index: first_turn,
            });
        }
    }
    if stripped.trim().is_empty() {
        None
    } else {
        Some(JumpTarget::Session {
            session_id: stripped.trim().to_string(),
            turn_index: None,
        })
    }
}

pub fn redact_entry(entry: &Entry) -> Entry {
    let mut clean = entry.clone();
    clean.title = redact_secrets(&clean.title);
    clean.body = redact_secrets(&clean.body);
    clean.source_quote = clean.source_quote.as_deref().map(redact_secrets);
    clean.tags = clean.tags.iter().map(|t| redact_secrets(t)).collect();
    clean
}

pub fn redact_task(task: &TaskRecord) -> TaskRecord {
    let mut clean = task.clone();
    clean.title = redact_secrets(&clean.title);
    clean.spec = redact_secrets(&clean.spec);
    clean.done_when = redact_secrets(&clean.done_when);
    clean.waiting_on = clean.waiting_on.as_deref().map(redact_secrets);
    clean.recheck_note = clean.recheck_note.as_deref().map(redact_secrets);
    clean.verified_by = clean.verified_by.as_deref().map(redact_secrets);
    clean
}

pub fn redact_session_meta(mut meta: SessionMetadata) -> SessionMetadata {
    meta.title = meta.title.as_deref().map(redact_secrets);
    meta.harness = redact_secrets(&meta.harness);
    meta
}

pub fn redact_archived_turn(mut turn: ArchivedTurn) -> ArchivedTurn {
    turn.role = redact_secrets(&turn.role);
    turn.content = redact_secrets(&turn.content);
    turn.tool_name = turn.tool_name.as_deref().map(redact_secrets);
    turn.file_paths = turn.file_paths.iter().map(|p| redact_secrets(p)).collect();
    turn
}

pub fn redact_search_hit(mut hit: SessionSearchHit) -> SessionSearchHit {
    hit.role = redact_secrets(&hit.role);
    hit.snippet = redact_secrets(&hit.snippet);
    hit.tool_name = hit.tool_name.as_deref().map(redact_secrets);
    hit.file_paths = hit.file_paths.iter().map(|p| redact_secrets(p)).collect();
    hit
}

pub trait InspectorSource {
    fn reload(&mut self) -> Result<InspectorData, CliError>;
    fn search_sessions(&self, query: &str, limit: usize)
    -> Result<Vec<SessionSearchHit>, CliError>;
    fn read_session_turns(
        &self,
        session_id: &str,
        max_turns: usize,
    ) -> Result<Vec<ArchivedTurn>, CliError>;
}

pub struct RuntimeInspectorSource {
    cwd: PathBuf,
    rt: AppRuntime,
}

impl RuntimeInspectorSource {
    pub fn new(cwd: PathBuf, rt: AppRuntime) -> Self {
        Self { cwd, rt }
    }

    pub fn open(cwd: PathBuf) -> Result<Self, CliError> {
        let rt = AppRuntime::open(&cwd)?;
        Ok(Self { cwd, rt })
    }
}

impl InspectorSource for RuntimeInspectorSource {
    fn reload(&mut self) -> Result<InspectorData, CliError> {
        self.rt = AppRuntime::open(&self.cwd)?;
        InspectorData::load(&self.rt)
    }

    fn search_sessions(
        &self,
        query: &str,
        limit: usize,
    ) -> Result<Vec<SessionSearchHit>, CliError> {
        let ctx = self.rt.session_query_context(None, None);
        let hits = self.rt.sessions.search_sessions(&ctx, query, limit)?;
        Ok(hits.into_iter().map(redact_search_hit).collect())
    }

    fn read_session_turns(
        &self,
        session_id: &str,
        max_turns: usize,
    ) -> Result<Vec<ArchivedTurn>, CliError> {
        let ctx = self
            .rt
            .session_query_context(None, Some(session_id.to_string()));
        let upper = max_turns.max(200);
        let turns = self
            .rt
            .sessions
            .read_session_turns(&ctx, session_id, 0, upper)?;
        Ok(turns.into_iter().map(redact_archived_turn).collect())
    }
}

pub struct RemoteInspectorSource {
    backend: std::cell::RefCell<crate::backend::RemoteSpaceAdapter>,
}

impl RemoteInspectorSource {
    pub fn new(backend: crate::backend::RemoteSpaceAdapter) -> Self {
        Self {
            backend: std::cell::RefCell::new(backend),
        }
    }
}

impl InspectorSource for RemoteInspectorSource {
    fn reload(&mut self) -> Result<InspectorData, CliError> {
        use crate::backend::{ExecutionContext, SpaceAdapter};
        use crate::ops::SkillOp;

        let mut rb = self.backend.borrow_mut();
        let layers = rb.descriptor().layers.clone();
        let target_label = rb.descriptor().target.clone();
        let ctx = ExecutionContext::human();

        let entries: Vec<Entry> = if layers.contains(&Layer::Knowledge) {
            let out = rb.execute(
                &ctx,
                SkillOp::KbQuery {
                    query: String::new(),
                    mode: None,
                    anchor: None,
                    kind: None,
                    scope: Some("project".into()),
                    project: None,
                    tags: Vec::new(),
                    files: Vec::new(),
                    limit: 200,
                    include_drifted: true,
                    rerank: Some(false),
                },
            )?;
            serde_json::from_value(out.as_json()["entries"].clone()).unwrap_or_default()
        } else {
            Vec::new()
        };

        let tasks: Vec<TaskRecord> = if layers.contains(&Layer::Tasks) {
            rb.execute(&ctx, SkillOp::TaskList { status: None })
                .ok()
                .and_then(|out| serde_json::from_value(out.as_json()["tasks"].clone()).ok())
                .unwrap_or_default()
        } else {
            Vec::new()
        };

        let mut effective_by_task = HashMap::new();
        for t in &tasks {
            effective_by_task.insert(t.id.clone(), t.status);
        }

        let sessions: Vec<SessionMetadata> = if layers.contains(&Layer::Knowledge) {
            rb.execute(
                &ctx,
                SkillOp::SessionsList {
                    harness: None,
                    since: None,
                    until: None,
                    limit: 100,
                    access_scope: None,
                    caller_session_id: None,
                },
            )
            .ok()
            .and_then(|out| {
                serde_json::from_value::<Vec<SessionMetadata>>(out.as_json()["sessions"].clone())
                    .ok()
            })
            .unwrap_or_default()
            .into_iter()
            .map(redact_session_meta)
            .collect()
        } else {
            Vec::new()
        };

        let (project_id, frontier) = if layers.contains(&Layer::Tasks)
            && let Ok(st_out) = rb.execute(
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
            ) {
            let j = st_out.as_json();
            let pid = format!(
                "{} [remote]",
                j["project_id"].as_str().unwrap_or(&target_label)
            );
            let fs = FrontierSummary {
                needs_you: serde_json::from_value(j["needs_you"].clone()).unwrap_or_default(),
                ready: serde_json::from_value(j["ready"].clone()).unwrap_or_default(),
                in_progress: serde_json::from_value(j["in_progress"].clone()).unwrap_or_default(),
                blocked: serde_json::from_value(j["blocked"].clone()).unwrap_or_default(),
                stale: serde_json::from_value(j["stale"].clone()).unwrap_or_default(),
                done_count: usize::try_from(j["done_count"].as_u64().unwrap_or(0)).unwrap_or(0),
                ..FrontierSummary::default()
            };
            (pid, fs)
        } else {
            (
                format!("{target_label} [remote]"),
                FrontierSummary::default(),
            )
        };

        Ok(InspectorData::from_components(
            project_id,
            layers,
            std::path::Path::new("."),
            false,
            entries,
            tasks,
            &effective_by_task,
            frontier,
            sessions,
        ))
    }

    fn search_sessions(
        &self,
        query: &str,
        limit: usize,
    ) -> Result<Vec<SessionSearchHit>, CliError> {
        use crate::backend::{ExecutionContext, SpaceAdapter};
        use crate::ops::SkillOp;

        let mut rb = self.backend.borrow_mut();
        let out = rb.execute(
            &ExecutionContext::human(),
            SkillOp::SessionsSearch {
                query: query.to_string(),
                episodes_only: false,
                unresolved_only: false,
                kind: None,
                harness: None,
                sort_by: None,
                limit,
                access_scope: None,
                caller_session_id: None,
            },
        )?;
        let hits: Vec<SessionSearchHit> =
            serde_json::from_value(out.as_json()["hits"].clone()).unwrap_or_default();
        Ok(hits.into_iter().map(redact_search_hit).collect())
    }

    fn read_session_turns(
        &self,
        session_id: &str,
        max_turns: usize,
    ) -> Result<Vec<ArchivedTurn>, CliError> {
        use crate::backend::{ExecutionContext, SpaceAdapter};
        use crate::ops::SkillOp;

        let mut rb = self.backend.borrow_mut();
        let out = rb.execute(
            &ExecutionContext::human(),
            SkillOp::SessionsRead {
                session_id: session_id.to_string(),
                from_seq: 0,
                to_seq: Some(max_turns.max(200)),
                access_scope: None,
                caller_session_id: None,
            },
        )?;
        let turns: Vec<ArchivedTurn> =
            serde_json::from_value(out.as_json()["turns"].clone()).unwrap_or_default();
        Ok(turns.into_iter().map(redact_archived_turn).collect())
    }
}
