use std::collections::{HashMap, HashSet};

use crate::db::{DbConn, DbResult, DbRow, OptionalRowExt as _};
use crate::fc_params as params;
use serde::{Deserialize, Serialize};

use crate::error::{CoreError, CoreResult, LeaseFenceError, TaskGateError};
use crate::glob::{glob_matches, normalize_rel_path};
use crate::redact::redact_secrets;
use crate::store::{
    KnowledgeStore, next_timestamp_after, next_timestamp_rfc3339, timestamp_is_after,
};
use crate::types::{
    Anchor, Entry, EntryStatus, Link, LinkRelation, ScopeKind, ScopeRef, TargetKind, TaskKind,
    TaskRecord, TaskStatus,
};

#[derive(Debug, Clone)]
pub struct NewTask {
    pub id: Option<String>,
    pub scope: ScopeRef,
    pub title: String,
    pub spec: String,
    pub done_when: String,
    pub owner: Option<String>,
    pub soft_claim_paths: Vec<String>,
    pub links: Vec<Link>,
}

impl NewTask {
    pub fn new(
        scope: ScopeRef,
        title: impl Into<String>,
        spec: impl Into<String>,
        done_when: impl Into<String>,
    ) -> Self {
        Self {
            id: None,
            scope,
            title: title.into(),
            spec: spec.into(),
            done_when: done_when.into(),
            owner: None,
            soft_claim_paths: Vec::new(),
            links: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LeaseFenceToken {
    pub lease_id: String,
    pub writer: String,
    pub lease_epoch: u64,
    pub op_seq: u64,
}

#[derive(Debug, Clone, Default)]
pub struct TransitionOptions {
    pub owner: Option<String>,
    pub waiting_on: Option<String>,
    pub recheck_note: Option<String>,
    pub verified_by: Option<String>,
    pub require_verified_by: Option<bool>,
    pub soft_claim_paths: Option<Vec<String>>,
    pub force: Option<String>,
    pub lease_fence: Option<LeaseFenceToken>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClaimConflict {
    pub task_id: String,
    pub task_title: String,
    pub owner: String,
    pub matched_pattern: String,
    pub file_path: String,
}

const fn default_lease_generation() -> u64 {
    1
}

/// Directional ancestor-descendant owner check: returns `true` when `a` and `b` are the exact same
/// owner or one is a slash-delimited ancestor of the other (e.g. `"director"` <-> `"director/worker-1"`),
/// while keeping horizontal siblings (`"director/worker-1"` vs `"director/worker-2"`) strictly isolated.
pub fn same_owner_tree(a: &str, b: &str) -> bool {
    let ca = a.trim().trim_matches('/');
    let cb = b.trim().trim_matches('/');
    if ca.is_empty() || cb.is_empty() || ca == "unassigned" || cb == "unassigned" {
        return false;
    }
    ca == cb
        || ca
            .strip_prefix(cb)
            .is_some_and(|rest| rest.starts_with('/'))
        || cb
            .strip_prefix(ca)
            .is_some_and(|rest| rest.starts_with('/'))
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkstreamLease {
    pub lease_id: String,
    pub task_id: Option<String>,
    pub owner: String,
    pub session_id: Option<String>,
    pub path_globs: Vec<String>,
    pub acquired_at: String,
    pub expires_at: String,
    #[serde(default = "default_lease_generation", alias = "lease_epoch")]
    pub generation: u64,
    #[serde(default)]
    pub last_op_seq: u64,
}

impl WorkstreamLease {
    pub const fn lease_epoch(&self) -> u64 {
        self.generation
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LeaseConflict {
    pub lease_id: String,
    pub task_id: Option<String>,
    pub owner: String,
    pub session_id: Option<String>,
    pub matched_pattern: String,
    pub file_path: String,
    pub acquired_at: String,
    pub expires_at: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FrontierSummary {
    pub needs_you: Vec<Entry>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub contingent_decisions: Vec<Entry>,
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub decision_blast_radius: HashMap<String, usize>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub horizon_active: Vec<Entry>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reclaimable_in_progress: Vec<String>,
    pub stale: Vec<TaskRecord>,
    pub in_progress: Vec<TaskRecord>,
    pub ready: Vec<TaskRecord>,
    pub blocked: Vec<TaskRecord>,
    pub done_count: usize,
}

#[derive(Debug, Clone, Default)]
pub(crate) struct TaskRecheckState {
    pub rechecked_at: Option<String>,
    pub premises: Option<std::collections::BTreeMap<String, String>>,
}

fn entry_premise_snapshot(entry: &Entry) -> String {
    let mut drifted: Vec<String> = entry
        .anchors
        .iter()
        .filter(|a| a.drifted)
        .map(super::types::Anchor::display_spec)
        .collect();
    drifted.sort();
    format!(
        "{}|{}|{}",
        entry.updated_at,
        entry.status.as_str(),
        drifted.join(",")
    )
}

fn task_premise_snapshot(task: &TaskRecord) -> String {
    format!("{}|{}", task.updated_at, task.status.as_str())
}

impl KnowledgeStore {
    pub fn create_task(&self, input: NewTask) -> Result<TaskRecord, TaskGateError> {
        self.create_task_ext(input, None, None, None)
    }

    pub fn create_task_ext(
        &self,
        input: NewTask,
        kind: Option<TaskKind>,
        stream: Option<String>,
        not_before_utc: Option<String>,
    ) -> Result<TaskRecord, TaskGateError> {
        let title = redact_secrets(input.title.trim());
        let spec = redact_secrets(input.spec.trim());
        let done_when = redact_secrets(input.done_when.trim());

        let (id, created_at, updated_at) = if let Some(explicit) = input
            .id
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
        {
            let existing = self
                .get_task_with_recheck_ts(&explicit)
                .map_err(|e| TaskGateError::Storage(e.to_string()))?;
            let ts = match existing {
                Some((ref prev, ref prev_rc)) => next_timestamp_after(
                    [prev.updated_at.as_str(), prev.created_at.as_str()]
                        .into_iter()
                        .chain(prev_rc.rechecked_at.as_deref()),
                ),
                None => next_timestamp_rfc3339(),
            };
            let created = existing.map_or_else(|| ts.clone(), |(prev, _)| prev.created_at);
            (explicit, created, ts)
        } else {
            let ts = next_timestamp_rfc3339();
            let generated = generate_task_id(&title, &ts);
            (generated, ts.clone(), ts)
        };

        self.validate_no_requires_cycle(&id, &input.links)?;

        let task = TaskRecord {
            id,
            scope: input.scope,
            title,
            spec,
            done_when,
            status: TaskStatus::Open,
            kind,
            stream: stream
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty()),
            not_before_utc: not_before_utc
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty()),
            owner: input
                .owner
                .map(|o| o.trim().to_string())
                .filter(|o| !o.is_empty()),
            waiting_on: None,
            recheck_note: None,
            rechecked_premises: std::collections::BTreeMap::new(),
            verified_by: None,
            soft_claim_paths: input.soft_claim_paths,
            links: input.links,
            created_at,
            updated_at,
        };

        self.put_task(&task)?;
        Ok(task)
    }

    pub fn put_task(&self, task: &TaskRecord) -> Result<(), TaskGateError> {
        self.validate_no_requires_cycle(&task.id, &task.links)?;
        let tx = self
            .savepoint()
            .map_err(|e| TaskGateError::Storage(e.to_string()))?;
        upsert_task_in_tx(&tx, task, None).map_err(|e| TaskGateError::Storage(e.to_string()))?;
        tx.commit()
            .map_err(|e| TaskGateError::Storage(e.to_string()))?;
        Ok(())
    }

    pub fn update_task_links(
        &self,
        task_id: &str,
        links: Vec<Link>,
    ) -> Result<TaskRecord, TaskGateError> {
        let (mut task, recheck_state) = self
            .get_task_with_recheck_ts(task_id)
            .map_err(|e| TaskGateError::Storage(e.to_string()))?
            .ok_or_else(|| TaskGateError::TaskNotFound(task_id.to_string()))?;

        self.validate_no_requires_cycle(task_id, &links)?;
        task.links = links;
        task.updated_at = next_timestamp_after([task.updated_at.as_str()]);

        let tx = self
            .savepoint()
            .map_err(|e| TaskGateError::Storage(e.to_string()))?;
        upsert_task_in_tx(&tx, &task, Some(&recheck_state))
            .map_err(|e| TaskGateError::Storage(e.to_string()))?;
        tx.commit()
            .map_err(|e| TaskGateError::Storage(e.to_string()))?;
        Ok(task)
    }

    pub fn record_task_recheck(
        &self,
        task_id: &str,
        recheck_note: &str,
    ) -> Result<TaskRecord, TaskGateError> {
        let cleaned = redact_secrets(recheck_note.trim());
        if cleaned.is_empty() {
            return Err(TaskGateError::Storage(
                "recheck_note cannot be empty".to_string(),
            ));
        }

        let (mut task, existing_recheck) = self
            .get_task_with_recheck_ts(task_id)
            .map_err(|e| TaskGateError::Storage(e.to_string()))?
            .ok_or_else(|| TaskGateError::TaskNotFound(task_id.to_string()))?;

        // R6-H6 + R6-M3: Snapshot every upstream `Uses` premise individually by version/status/drift
        // instead of inflating a single scalar `rechecked_at` to a future-skewed premise's clock!
        let reviewed_premises = self
            .collect_upstream_premise_snapshots(&task)
            .map_err(|e| TaskGateError::Storage(e.to_string()))?;
        let ts = next_timestamp_after(
            [task.updated_at.as_str()]
                .into_iter()
                .chain(existing_recheck.rechecked_at.as_deref()),
        );
        task.recheck_note = Some(cleaned);
        task.rechecked_premises.clone_from(&reviewed_premises);
        if task.status == TaskStatus::Stale {
            task.status = TaskStatus::Open;
        }
        task.updated_at.clone_from(&ts);

        let new_recheck = TaskRecheckState {
            rechecked_at: Some(ts),
            premises: Some(reviewed_premises),
        };
        let tx = self
            .savepoint()
            .map_err(|e| TaskGateError::Storage(e.to_string()))?;
        upsert_task_in_tx(&tx, &task, Some(&new_recheck))
            .map_err(|e| TaskGateError::Storage(e.to_string()))?;
        tx.commit()
            .map_err(|e| TaskGateError::Storage(e.to_string()))?;
        Ok(task)
    }

    fn collect_upstream_premise_snapshots(
        &self,
        task: &TaskRecord,
    ) -> CoreResult<std::collections::BTreeMap<String, String>> {
        let mut snaps = std::collections::BTreeMap::new();
        let mut visited: HashSet<(TargetKind, String)> = HashSet::new();
        visited.insert((TargetKind::Task, task.id.clone()));
        let mut queue: Vec<Link> = task
            .links
            .iter()
            .filter(|l| l.relation == LinkRelation::Uses)
            .cloned()
            .collect();

        while let Some(link) = queue.pop() {
            if !visited.insert((link.target_kind, link.target_ref.clone())) {
                continue;
            }
            match link.target_kind {
                TargetKind::Entry => {
                    let Some(entry) = self.get_entry(&link.target_ref)? else {
                        continue;
                    };
                    snaps.insert(
                        format!("entry:{}", entry.id),
                        entry_premise_snapshot(&entry),
                    );
                    for child in entry.links {
                        if child.relation == LinkRelation::Uses {
                            queue.push(child);
                        }
                    }
                }
                TargetKind::Task => {
                    let Some(upstream_task) = self.get_task(&link.target_ref)? else {
                        continue;
                    };
                    snaps.insert(
                        format!("task:{}", upstream_task.id),
                        task_premise_snapshot(&upstream_task),
                    );
                    for child in upstream_task.links {
                        if child.relation == LinkRelation::Uses {
                            queue.push(child);
                        }
                    }
                }
                TargetKind::File
                | TargetKind::SessionTurn
                | TargetKind::Command
                | TargetKind::Action
                | TargetKind::Tool => {}
            }
        }
        Ok(snaps)
    }

    pub fn get_task(&self, id: &str) -> CoreResult<Option<TaskRecord>> {
        Ok(self.get_task_with_recheck_ts(id)?.map(|(t, _)| t))
    }

    pub(crate) fn get_task_with_recheck_ts(
        &self,
        id: &str,
    ) -> CoreResult<Option<(TaskRecord, TaskRecheckState)>> {
        let row = self
            .conn
            .query_row(
                "SELECT id, scope_kind, scope_id, title, spec, done_when, status,
                        owner, waiting_on, recheck_note, rechecked_at, verified_by,
                        soft_claim_paths_json, links_json, created_at, updated_at,
                        kind, stream, not_before_utc, rechecked_premises_json
                 FROM tasks
                 WHERE id = ?1",
                params![id],
                row_to_task_with_recheck,
            )
            .optional()?;
        Ok(row)
    }

    pub fn list_all_tasks(&self) -> CoreResult<Vec<TaskRecord>> {
        Ok(self
            .list_all_tasks_with_recheck_ts()?
            .into_iter()
            .map(|(t, _)| t)
            .collect())
    }

    fn list_all_tasks_with_recheck_ts(&self) -> CoreResult<Vec<(TaskRecord, TaskRecheckState)>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, scope_kind, scope_id, title, spec, done_when, status,
                    owner, waiting_on, recheck_note, rechecked_at, verified_by,
                    soft_claim_paths_json, links_json, created_at, updated_at,
                    kind, stream, not_before_utc, rechecked_premises_json
             FROM tasks
             ORDER BY id ASC",
        )?;
        let rows = stmt.query_map([], row_to_task_with_recheck)?;
        rows.collect::<Result<Vec<_>, _>>().map_err(CoreError::from)
    }

    /// Rejects self-cycles and transitive cycles across `LinkRelation::Requires` task-to-task edges.
    pub fn validate_no_requires_cycle(
        &self,
        source_task_id: &str,
        candidate_links: &[Link],
    ) -> Result<(), TaskGateError> {
        let all_tasks = self
            .list_all_tasks()
            .map_err(|e| TaskGateError::Storage(e.to_string()))?;

        let mut adj: HashMap<String, Vec<String>> = HashMap::new();
        for t in all_tasks {
            if t.id == source_task_id {
                continue;
            }
            let deps: Vec<String> = t
                .links
                .into_iter()
                .filter(|l| {
                    l.relation == LinkRelation::Requires && l.target_kind == TargetKind::Task
                })
                .map(|l| l.target_ref)
                .collect();
            adj.insert(t.id, deps);
        }

        let direct_deps: Vec<String> = candidate_links
            .iter()
            .filter(|l| l.relation == LinkRelation::Requires && l.target_kind == TargetKind::Task)
            .map(|l| l.target_ref.clone())
            .collect();

        for dep in &direct_deps {
            if dep == source_task_id {
                return Err(TaskGateError::CycleDetected {
                    cycle: vec![source_task_id.to_string(), dep.clone()],
                });
            }
        }
        adj.insert(source_task_id.to_string(), direct_deps.clone());

        for dep in direct_deps {
            let mut visited = HashSet::new();
            let mut path = vec![source_task_id.to_string()];
            if find_path_to(&adj, &dep, source_task_id, &mut visited, &mut path) {
                return Err(TaskGateError::CycleDetected { cycle: path });
            }
        }

        Ok(())
    }

    /// Computes effective status: `Stale` if stored status is `Stale` OR any `Uses` target `Entry`
    /// is `Superseded`, `Withdrawn`, or has a drifted anchor (excluding mechanical anchor drift
    /// on still-`Active` `Rule`/`Decision` entries for already-`Done` tasks so evergreen process
    /// rules do not spuriously reopen historical completed work, unless rechecked for its current
    /// snapshot).
    pub fn effective_task_status(&self, task: &TaskRecord) -> CoreResult<TaskStatus> {
        let mut recheck = self
            .get_task_with_recheck_ts(&task.id)?
            .map_or_default(|(_, rc)| rc);
        if recheck.premises.is_none() && !task.rechecked_premises.is_empty() {
            recheck.premises = Some(task.rechecked_premises.clone());
        }
        if recheck.rechecked_at.is_none()
            && task
                .recheck_note
                .as_deref()
                .is_some_and(|s| !s.trim().is_empty())
        {
            recheck.rechecked_at = Some(task.updated_at.clone());
        }

        let reasons = self.upstream_staleness_reasons(
            task,
            task.status,
            task.recheck_note.as_deref(),
            &recheck,
        )?;

        if task.status == TaskStatus::Canceled {
            return Ok(TaskStatus::Canceled);
        }
        if task.status == TaskStatus::Stale || !reasons.is_empty() {
            return Ok(TaskStatus::Stale);
        }
        Ok(task.status)
    }

    pub fn task_staleness_reasons(&self, task: &TaskRecord) -> CoreResult<Vec<String>> {
        let mut recheck = self
            .get_task_with_recheck_ts(&task.id)?
            .map_or_default(|(_, rc)| rc);
        if recheck.premises.is_none() && !task.rechecked_premises.is_empty() {
            recheck.premises = Some(task.rechecked_premises.clone());
        }
        if recheck.rechecked_at.is_none()
            && task
                .recheck_note
                .as_deref()
                .is_some_and(|s| !s.trim().is_empty())
        {
            recheck.rechecked_at = Some(task.updated_at.clone());
        }
        self.upstream_staleness_reasons(task, task.status, task.recheck_note.as_deref(), &recheck)
    }

    /// Evaluates a conditional Horizon pre-answered decision (`open_decision == true` with tag `horizon:preanswered`).
    /// Returns `Ok(None)` when the pre-answer is active and all linked `Uses` premises hold cleanly,
    /// `Ok(Some(reason))` when the pre-answer was invalidated by drifted/superseded/withdrawn premises,
    /// or `Ok(Some("not pre-answered"))` when no horizon pre-answer tag is present.
    pub fn horizon_preanswer_invalidation_reason(
        &self,
        decision: &Entry,
    ) -> CoreResult<Option<String>> {
        if !decision.tags.iter().any(|t| t == "horizon:preanswered") {
            return Ok(Some("not pre-answered".to_string()));
        }
        if decision.status != EntryStatus::Active {
            return Ok(Some(format!(
                "decision '{}' is {}",
                decision.id,
                decision.status.as_str()
            )));
        }
        let self_drifted: Vec<String> = decision
            .anchors
            .iter()
            .filter(|a| a.drifted)
            .map(Anchor::display_spec)
            .collect();
        if !self_drifted.is_empty() {
            return Ok(Some(format!(
                "decision anchor drifted ({})",
                self_drifted.join(", ")
            )));
        }

        let mut visited: HashSet<String> = HashSet::new();
        visited.insert(decision.id.clone());
        let mut queue: Vec<Link> = decision
            .links
            .iter()
            .filter(|l| l.relation == LinkRelation::Uses)
            .cloned()
            .collect();

        while let Some(link) = queue.pop() {
            if link.target_kind != TargetKind::Entry || !visited.insert(link.target_ref.clone()) {
                continue;
            }
            let Some(premise) = self.get_entry(&link.target_ref)? else {
                return Ok(Some(format!(
                    "linked premise '{}' is missing",
                    link.target_ref
                )));
            };
            match premise.status {
                EntryStatus::Superseded => {
                    return Ok(Some(format!("premise '{}' was superseded", premise.id)));
                }
                EntryStatus::Withdrawn => {
                    return Ok(Some(format!("premise '{}' was withdrawn", premise.id)));
                }
                EntryStatus::Active => {
                    let drifted: Vec<String> = premise
                        .anchors
                        .iter()
                        .filter(|a| a.drifted)
                        .map(Anchor::display_spec)
                        .collect();
                    if !drifted.is_empty() {
                        return Ok(Some(format!(
                            "premise '{}' anchor drifted ({})",
                            premise.id,
                            drifted.join(", ")
                        )));
                    }
                }
            }
            for child in premise.links {
                if child.relation == LinkRelation::Uses {
                    queue.push(child);
                }
            }
        }

        Ok(None)
    }

    pub fn is_valid_horizon_preanswer(&self, decision: &Entry) -> CoreResult<bool> {
        Ok(decision.open_decision
            && self
                .horizon_preanswer_invalidation_reason(decision)?
                .is_none())
    }

    fn upstream_staleness_reasons(
        &self,
        task: &TaskRecord,
        evaluated_status: TaskStatus,
        recheck_note: Option<&str>,
        recheck: &TaskRecheckState,
    ) -> CoreResult<Vec<String>> {
        let has_recheck_note = recheck_note.is_some_and(|n| !n.trim().is_empty());
        let mut reasons = Vec::new();
        let mut visited: HashSet<(TargetKind, String)> = HashSet::new();
        visited.insert((TargetKind::Task, task.id.clone()));

        let mut queue: Vec<Link> = task
            .links
            .iter()
            .filter(|l| l.relation == LinkRelation::Uses)
            .cloned()
            .collect();

        while let Some(link) = queue.pop() {
            if link.relation != LinkRelation::Uses {
                continue;
            }
            if !visited.insert((link.target_kind, link.target_ref.clone())) {
                continue;
            }

            match link.target_kind {
                TargetKind::Entry => {
                    let Some(entry) = self.get_entry(&link.target_ref)? else {
                        continue;
                    };

                    let issue = match entry.status {
                        EntryStatus::Superseded => {
                            Some(format!("entry '{}' was superseded", entry.id))
                        }
                        EntryStatus::Withdrawn => {
                            Some(format!("entry '{}' was withdrawn", entry.id))
                        }
                        EntryStatus::Active => {
                            // Mechanical edit drift (`ModifiedSinceCommit`) on documentation-only
                            // `File` anchors of an evergreen `Rule`/`Decision` that remains `Active`
                            // surfaces for anchor refresh without reopening an ALREADY-`Done` task.
                            // First-time completion (`Open`/`InProgress` -> `Done`), reopening
                            // (`Done` -> `InProgress`), code/config files, `Symbol`/`Commit` anchors,
                            // missing/deleted/unverifiable targets (`FileMissing`/`SymbolMissing`/
                            // `CommitMissing`/legacy `None`), and empirical `Fact` anchor drift
                            // always fail closed so downstream `Requires` dependents never proceed
                            // over broken or unreviewed premises.
                            let preserve_historical_done = task.status == TaskStatus::Done
                                && evaluated_status == TaskStatus::Done;
                            let drifted: Vec<String> = entry
                                .anchors
                                .iter()
                                .filter(|a| {
                                    a.drifted
                                        && !(preserve_historical_done
                                            && anchor_drift_is_non_reopening_for_done_task(
                                                entry.kind, a,
                                            ))
                                })
                                .map(super::types::Anchor::display_spec)
                                .collect();
                            if drifted.is_empty() {
                                None
                            } else {
                                Some(format!(
                                    "entry '{}' has drifted anchor(s): {}",
                                    entry.id,
                                    drifted.join(", ")
                                ))
                            }
                        }
                    };

                    if let Some(reason) = issue {
                        let rechecked_since = if !has_recheck_note {
                            false
                        } else if let Some(ref premises) = recheck.premises {
                            let key = format!("entry:{}", entry.id);
                            let cur_snap = entry_premise_snapshot(&entry);
                            premises.get(&key).is_some_and(|rev| rev == &cur_snap)
                        } else {
                            recheck
                                .rechecked_at
                                .as_deref()
                                .is_some_and(|rc_ts| timestamp_is_after(rc_ts, &entry.updated_at))
                        };
                        if !rechecked_since {
                            reasons.push(reason);
                        }
                    }

                    for child in entry.links {
                        if child.relation == LinkRelation::Uses {
                            queue.push(child);
                        }
                    }
                }
                TargetKind::Task => {
                    let Some(upstream_task) = self.get_task(&link.target_ref)? else {
                        continue;
                    };
                    if upstream_task.status == TaskStatus::Stale {
                        let rechecked_since = if !has_recheck_note {
                            false
                        } else if let Some(ref premises) = recheck.premises {
                            let key = format!("task:{}", upstream_task.id);
                            let cur_snap = task_premise_snapshot(&upstream_task);
                            premises.get(&key).is_some_and(|rev| rev == &cur_snap)
                        } else {
                            recheck.rechecked_at.as_deref().is_some_and(|rc_ts| {
                                timestamp_is_after(rc_ts, &upstream_task.updated_at)
                            })
                        };
                        if !rechecked_since {
                            reasons.push(format!("upstream task '{}' is stale", upstream_task.id));
                        }
                    }
                    for child in upstream_task.links {
                        if child.relation == LinkRelation::Uses {
                            queue.push(child);
                        }
                    }
                }
                TargetKind::File
                | TargetKind::SessionTurn
                | TargetKind::Command
                | TargetKind::Action
                | TargetKind::Tool => {}
            }
        }

        Ok(reasons)
    }

    pub fn materialize_stale_tasks(&self) -> CoreResult<Vec<String>> {
        let all = self.list_all_tasks_with_recheck_ts()?;
        let mut newly_stale = Vec::new();
        let tx = self.savepoint()?;

        for (mut task, recheck) in all {
            if matches!(task.status, TaskStatus::Canceled | TaskStatus::Stale) {
                continue;
            }
            let reasons = self.upstream_staleness_reasons(
                &task,
                task.status,
                task.recheck_note.as_deref(),
                &recheck,
            )?;
            if !reasons.is_empty() {
                task.status = TaskStatus::Stale;
                task.updated_at = next_timestamp_after([task.updated_at.as_str()]);
                upsert_task_in_tx(&tx, &task, Some(&recheck))?;
                newly_stale.push(task.id);
            }
        }

        tx.commit()?;
        Ok(newly_stale)
    }

    /// Transitions a task to `to_status`, enforcing hard refusal gates unless `opts.force` carries a non-empty reason.
    pub fn transition_task(
        &self,
        task_id: &str,
        to_status: TaskStatus,
        opts: TransitionOptions,
    ) -> Result<TaskRecord, TaskGateError> {
        let (mut task, existing_recheck) = self
            .get_task_with_recheck_ts(task_id)
            .map_err(|e| TaskGateError::Storage(e.to_string()))?
            .ok_or_else(|| TaskGateError::TaskNotFound(task_id.to_string()))?;

        if let Some(ref fence) = opts.lease_fence {
            self.verify_and_advance_lease_fence(fence)?;
        }

        let fresh_recheck_note = opts
            .recheck_note
            .as_deref()
            .map(|n| redact_secrets(n.trim()))
            .filter(|n| !n.is_empty());

        let ts = next_timestamp_after(
            [task.updated_at.as_str()]
                .into_iter()
                .chain(existing_recheck.rechecked_at.as_deref()),
        );
        let is_forced = opts
            .force
            .as_deref()
            .is_some_and(|reason| !reason.trim().is_empty());

        let candidate_recheck_note = fresh_recheck_note
            .clone()
            .or_else(|| task.recheck_note.clone());
        let candidate_recheck = if fresh_recheck_note.is_some() {
            let reviewed_premises = self
                .collect_upstream_premise_snapshots(&task)
                .map_err(|e| TaskGateError::Storage(e.to_string()))?;
            TaskRecheckState {
                rechecked_at: Some(ts.clone()),
                premises: Some(reviewed_premises),
            }
        } else {
            let mut prev = existing_recheck;
            if prev.rechecked_at.is_none()
                && task
                    .recheck_note
                    .as_deref()
                    .is_some_and(|s| !s.trim().is_empty())
            {
                prev.rechecked_at = Some(task.updated_at.clone());
            }
            prev
        };

        if !is_forced {
            if matches!(to_status, TaskStatus::InProgress | TaskStatus::Done) {
                // 1. Every `Requires` target `Task` must have effective status `Done`.
                for link in &task.links {
                    if link.relation == LinkRelation::Requires
                        && link.target_kind == TargetKind::Task
                    {
                        let dep = self
                            .get_task(&link.target_ref)
                            .map_err(|e| TaskGateError::Storage(e.to_string()))?;
                        let Some(dep_task) = dep else {
                            return Err(TaskGateError::UnmetTaskDependency {
                                task_id: task.id.clone(),
                                target: to_status,
                                dependency_id: link.target_ref.clone(),
                                dependency_status: None,
                            });
                        };
                        let dep_eff = self
                            .effective_task_status(&dep_task)
                            .map_err(|e| TaskGateError::Storage(e.to_string()))?;
                        if dep_eff != TaskStatus::Done {
                            return Err(TaskGateError::UnmetTaskDependency {
                                task_id: task.id.clone(),
                                target: to_status,
                                dependency_id: link.target_ref.clone(),
                                dependency_status: Some(dep_eff),
                            });
                        }
                    }
                }

                // 2. Every `Requires` target `Entry` (decision) must exist, not be an unresolved open_decision
                //    (unless satisfied by a valid premise-linked Horizon pre-answer), and not be withdrawn.
                for link in &task.links {
                    if link.relation == LinkRelation::Requires
                        && link.target_kind == TargetKind::Entry
                    {
                        let dec = self
                            .get_entry(&link.target_ref)
                            .map_err(|e| TaskGateError::Storage(e.to_string()))?;
                        let is_unresolved = match dec {
                            None => true,
                            Some(ref e) => {
                                e.status == EntryStatus::Withdrawn
                                    || (e.open_decision
                                        && !self.is_valid_horizon_preanswer(e).map_err(|err| {
                                            TaskGateError::Storage(err.to_string())
                                        })?)
                            }
                        };
                        if is_unresolved {
                            return Err(TaskGateError::OpenDecisionDependency {
                                task_id: task.id.clone(),
                                target: to_status,
                                decision_id: link.target_ref.clone(),
                            });
                        }
                    }
                }

                // 3. Task must not be effectively `Stale` under its destination status.
                let upstream_reasons = self
                    .upstream_staleness_reasons(
                        &task,
                        to_status,
                        candidate_recheck_note.as_deref(),
                        &candidate_recheck,
                    )
                    .map_err(|e| TaskGateError::Storage(e.to_string()))?;

                let stored_stale_unrechecked =
                    task.status == TaskStatus::Stale && fresh_recheck_note.is_none();

                if stored_stale_unrechecked || !upstream_reasons.is_empty() {
                    let reasons = if upstream_reasons.is_empty() {
                        "task status is marked stale without a new recheck_note".to_string()
                    } else {
                        upstream_reasons.join("; ")
                    };
                    return Err(TaskGateError::StaleTask {
                        task_id: task.id.clone(),
                        target: to_status,
                        reasons,
                    });
                }
            }

            if to_status == TaskStatus::Blocked {
                let candidate_waiting = opts
                    .waiting_on
                    .as_deref()
                    .or(task.waiting_on.as_deref())
                    .map(str::trim)
                    .filter(|s| !s.is_empty());
                if candidate_waiting.is_none() {
                    return Err(TaskGateError::MissingWaitingOn {
                        task_id: task.id.clone(),
                    });
                }
            }

            if to_status == TaskStatus::Done {
                if let Some(ref nbu) = task.not_before_utc {
                    let observed_cutoff = opts
                        .verified_by
                        .as_deref()
                        .and_then(extract_latest_iso_utc_from_text)
                        .or_else(|| {
                            std::env::var("FIRECLICK_NOW_UTC")
                                .ok()
                                .map(|s| s.trim().to_string())
                                .filter(|s| !s.is_empty())
                        });
                    let effective_now = match observed_cutoff.as_deref() {
                        Some(obs) if timestamp_is_after(obs, &ts) => obs,
                        _ => ts.as_str(),
                    };
                    if timestamp_is_after(nbu, effective_now) {
                        return Err(TaskGateError::Storage(format!(
                            "[fc_observation_window] Task '{}' is gated on observation window not_before_utc={} (effective_now={}); keep it open/deferred until post-window telemetry arrives (cite observed ISO-8601 UTC timestamp >= {} in `verified_by`), or pass force with a reason.",
                            task.id, nbu, effective_now, nbu
                        )));
                    }
                }
                let require_verified = opts
                    .require_verified_by
                    .unwrap_or(!task.done_when.trim().is_empty());
                if require_verified {
                    let candidate_verified = opts
                        .verified_by
                        .as_deref()
                        .or(task.verified_by.as_deref())
                        .map(str::trim)
                        .filter(|s| !s.is_empty());
                    if candidate_verified.is_none() {
                        return Err(TaskGateError::MissingVerifiedBy {
                            task_id: task.id.clone(),
                        });
                    }
                }
            }
        }

        task.status = to_status;
        if let Some(owner) = opts.owner {
            let trimmed = owner.trim();
            task.owner = if trimmed.is_empty() {
                None
            } else {
                Some(trimmed.to_string())
            };
        }

        if to_status == TaskStatus::Blocked {
            if let Some(w) = opts.waiting_on {
                let cleaned = redact_secrets(w.trim());
                if !cleaned.is_empty() {
                    task.waiting_on = Some(cleaned);
                }
            }
        } else {
            task.waiting_on = None;
        }

        task.recheck_note = candidate_recheck_note;
        if let Some(ref premises) = candidate_recheck.premises {
            task.rechecked_premises.clone_from(premises);
        }

        if let Some(vb) = opts.verified_by {
            let cleaned = redact_secrets(vb.trim());
            if !cleaned.is_empty() {
                task.verified_by = Some(cleaned);
            }
        }

        if let Some(claims) = opts.soft_claim_paths {
            task.soft_claim_paths = claims;
        }

        task.updated_at = ts;

        let tx = self
            .savepoint()
            .map_err(|e| TaskGateError::Storage(e.to_string()))?;
        upsert_task_in_tx(&tx, &task, Some(&candidate_recheck))
            .map_err(|e| TaskGateError::Storage(e.to_string()))?;
        if to_status != TaskStatus::InProgress {
            tx.execute(
                "DELETE FROM workstream_leases WHERE task_id = ?1",
                params![task.id],
            )
            .map_err(|e| TaskGateError::Storage(e.to_string()))?;
        }
        tx.commit()
            .map_err(|e| TaskGateError::Storage(e.to_string()))?;

        Ok(task)
    }

    pub fn acquire_workstream_lease(
        &self,
        lease_id: Option<&str>,
        task_id: Option<&str>,
        owner: &str,
        session_id: Option<&str>,
        path_globs: &[String],
        ttl_secs: u64,
    ) -> CoreResult<WorkstreamLease> {
        let now = jiff::Timestamp::now();
        let now_str = now.to_string();

        let secs_i64 = if ttl_secs == 0 {
            -1
        } else {
            i64::try_from(ttl_secs.clamp(1, 86_400)).unwrap_or(1_800)
        };
        let expires = (now + jiff::SignedDuration::from_secs(secs_i64)).to_string();
        let clean_owner = {
            let t = redact_secrets(owner.trim());
            if t.is_empty() {
                "unassigned".to_string()
            } else {
                t
            }
        };
        let clean_task = task_id
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);
        let clean_session = session_id
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);
        let norm_globs: Vec<String> = path_globs
            .iter()
            .map(|p| normalize_rel_path(p))
            .filter(|p| !p.is_empty())
            .collect();
        let globs_json = serde_json::to_string(&norm_globs)?;

        let id = match lease_id.map(str::trim).filter(|s| !s.is_empty()) {
            Some(explicit) => explicit.to_string(),
            None => match clean_task.as_deref() {
                Some(tid) => format!("lease:{tid}"),
                None => format!(
                    "lease:{}-{}",
                    crate::config::sanitize_slug(&clean_owner),
                    &crate::config::short_sha256_hex(&format!(
                        "{clean_owner}:{globs_json}:{now_str}"
                    ))[..8]
                ),
            },
        };

        // Wrap lease read + reclamation/generation increment + upsert in a SAVEPOINT
        // so concurrent callers cannot race on `generation = prev_gen + 1`.
        let tx = self.savepoint()?;
        let existing_row: Option<(String, String, String, i64, i64)> = tx
            .query_row(
                "SELECT acquired_at, expires_at, owner, generation, last_op_seq FROM workstream_leases WHERE lease_id = ?1",
                params![id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
            )
            .optional()?;
        let (acquired_at, generation, last_op_seq) = match existing_row {
            Some((prev_acq, prev_exp, prev_owner, prev_gen, prev_seq)) => {
                let g = u64::try_from(prev_gen.max(1)).unwrap_or(1);
                let seq = u64::try_from(prev_seq.max(0)).unwrap_or(0);
                if prev_exp > now_str && same_owner_tree(&prev_owner, &clean_owner) {
                    (prev_acq, g, seq)
                } else {
                    (now_str.clone(), g.saturating_add(1), 0)
                }
            }
            None => (now_str.clone(), 1, 0),
        };
        if let Some(ref tid) = clean_task {
            tx.execute(
                "DELETE FROM workstream_leases WHERE task_id = ?1 AND lease_id != ?2 AND expires_at <= ?3",
                params![tid, id, now_str],
            )?;
        }

        tx.execute(
            "INSERT INTO workstream_leases (
                lease_id, task_id, owner, session_id, path_globs_json, acquired_at, expires_at, generation, last_op_seq
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
            ON CONFLICT(lease_id) DO UPDATE SET
                task_id = excluded.task_id,
                owner = excluded.owner,
                session_id = excluded.session_id,
                path_globs_json = excluded.path_globs_json,
                acquired_at = excluded.acquired_at,
                expires_at = excluded.expires_at,
                generation = excluded.generation,
                last_op_seq = excluded.last_op_seq",
            params![
                id,
                clean_task,
                clean_owner,
                clean_session,
                globs_json,
                acquired_at,
                expires,
                i64::try_from(generation).unwrap_or(1),
                i64::try_from(last_op_seq).unwrap_or(0),
            ],
        )?;
        tx.commit()?;

        Ok(WorkstreamLease {
            lease_id: id,
            task_id: clean_task,
            owner: clean_owner,
            session_id: clean_session,
            path_globs: norm_globs,
            acquired_at,
            expires_at: expires,
            generation,
            last_op_seq,
        })
    }

    /// Atomically verifies `(writer, lease_epoch, op_seq)` against the live `workstream_leases`
    /// row using SQLite compare-and-swap inside a `SAVEPOINT` and advances `last_op_seq = op_seq`.
    /// Rejects stale epochs, non-monotonic `op_seq`, writer mismatches, or expired/missing leases.
    pub fn verify_and_advance_lease_fence(
        &self,
        token: &LeaseFenceToken,
    ) -> Result<WorkstreamLease, LeaseFenceError> {
        let lease_id = token.lease_id.trim();
        let writer = token.writer.trim();
        if lease_id.is_empty() {
            return Err(LeaseFenceError::LeaseMissingOrExpired {
                lease_id: String::new(),
            });
        }
        let now_str = jiff::Timestamp::now().to_string();
        let tx = self
            .savepoint()
            .map_err(|e| LeaseFenceError::Storage(e.to_string()))?;

        let row_opt = tx
            .query_row(
                "SELECT task_id, owner, session_id, path_globs_json, acquired_at, expires_at, generation, last_op_seq
                 FROM workstream_leases
                 WHERE lease_id = ?1",
                params![lease_id],
                |r| {
                    let globs_raw: String = r.get(3)?;
                    let path_globs: Vec<String> =
                        serde_json::from_str(&globs_raw).unwrap_or_default();
                    let gen_raw: i64 = r.get(6)?;
                    let seq_raw: i64 = r.get(7)?;
                    Ok((
                        WorkstreamLease {
                            lease_id: lease_id.to_string(),
                            task_id: r.get(0)?,
                            owner: r.get(1)?,
                            session_id: r.get(2)?,
                            path_globs,
                            acquired_at: r.get(4)?,
                            expires_at: r.get(5)?,
                            generation: u64::try_from(gen_raw.max(1)).unwrap_or(1),
                            last_op_seq: u64::try_from(seq_raw.max(0)).unwrap_or(0),
                        },
                        gen_raw,
                        seq_raw,
                    ))
                },
            )
            .optional()
            .map_err(|e| LeaseFenceError::Storage(e.to_string()))?;

        let Some((mut lease, gen_raw, seq_raw)) = row_opt else {
            return Err(LeaseFenceError::LeaseMissingOrExpired {
                lease_id: lease_id.to_string(),
            });
        };

        if lease.expires_at <= now_str {
            return Err(LeaseFenceError::LeaseMissingOrExpired {
                lease_id: lease_id.to_string(),
            });
        }

        let current_epoch = lease.generation;
        let current_seq = lease.last_op_seq;

        if token.lease_epoch != current_epoch {
            return Err(LeaseFenceError::StaleEpoch {
                lease_id: lease_id.to_string(),
                caller_epoch: token.lease_epoch,
                current_epoch,
                current_owner: lease.owner,
            });
        }
        if !same_owner_tree(writer, &lease.owner) {
            return Err(LeaseFenceError::WriterMismatch {
                lease_id: lease_id.to_string(),
                caller_writer: writer.to_string(),
                current_owner: lease.owner,
            });
        }
        if token.op_seq <= current_seq {
            return Err(LeaseFenceError::NonMonotonicOpSeq {
                lease_id: lease_id.to_string(),
                lease_epoch: current_epoch,
                caller_op_seq: token.op_seq,
                last_op_seq: current_seq,
            });
        }

        let next_seq_i64 = i64::try_from(token.op_seq)
            .map_err(|_| LeaseFenceError::Storage(format!("op_seq overflow: {}", token.op_seq)))?;
        let changed = tx
            .execute(
                "UPDATE workstream_leases
                 SET last_op_seq = ?1
                 WHERE lease_id = ?2
                   AND generation = ?3
                   AND last_op_seq = ?4
                   AND expires_at > ?5",
                params![next_seq_i64, lease_id, gen_raw, seq_raw, now_str],
            )
            .map_err(|e| LeaseFenceError::Storage(e.to_string()))?;
        if changed != 1 {
            return Err(LeaseFenceError::StaleEpoch {
                lease_id: lease_id.to_string(),
                caller_epoch: token.lease_epoch,
                current_epoch,
                current_owner: lease.owner,
            });
        }
        tx.commit()
            .map_err(|e| LeaseFenceError::Storage(e.to_string()))?;

        lease.last_op_seq = token.op_seq;
        Ok(lease)
    }

    pub fn release_workstream_lease(&self, lease_or_task_id: &str) -> CoreResult<usize> {
        let trimmed = lease_or_task_id.trim();
        if trimmed.is_empty() {
            return Ok(0);
        }
        let changed = self.conn.execute(
            "DELETE FROM workstream_leases WHERE lease_id = ?1 OR task_id = ?1",
            params![trimmed],
        )?;
        Ok(changed)
    }

    pub fn list_active_workstream_leases(&self) -> CoreResult<Vec<WorkstreamLease>> {
        let now_str = jiff::Timestamp::now().to_string();

        let mut stmt = self.conn.prepare(
            "SELECT lease_id, task_id, owner, session_id, path_globs_json, acquired_at, expires_at, generation, last_op_seq
             FROM workstream_leases
             WHERE expires_at > ?1
             ORDER BY acquired_at ASC, lease_id ASC",
        )?;
        let rows = stmt.query_map(params![now_str], |row| {
            let globs_raw: String = row.get(4)?;
            let path_globs: Vec<String> = serde_json::from_str(&globs_raw).unwrap_or_default();
            let gen_raw: i64 = row.get(7)?;
            let seq_raw: i64 = row.get(8)?;
            Ok(WorkstreamLease {
                lease_id: row.get(0)?,
                task_id: row.get(1)?,
                owner: row.get(2)?,
                session_id: row.get(3)?,
                path_globs,
                acquired_at: row.get(5)?,
                expires_at: row.get(6)?,
                generation: u64::try_from(gen_raw.max(1)).unwrap_or(1),
                last_op_seq: u64::try_from(seq_raw.max(0)).unwrap_or(0),
            })
        })?;
        rows.collect::<Result<Vec<_>, _>>().map_err(CoreError::from)
    }

    /// Lists `task_id`s that have at least one expired lease (`expires_at <= now`) and zero active leases (`expires_at > now`).
    pub fn list_expired_unrenewed_lease_task_ids(&self) -> CoreResult<HashSet<String>> {
        let now_str = jiff::Timestamp::now().to_string();
        let mut stmt = self.conn.prepare(
            "SELECT DISTINCT w.task_id
             FROM workstream_leases w
             WHERE w.task_id IS NOT NULL
               AND trim(w.task_id) != ''
               AND w.expires_at <= ?1
               AND NOT EXISTS (
                   SELECT 1 FROM workstream_leases a
                   WHERE a.task_id = w.task_id AND a.expires_at > ?1
               )",
        )?;
        let rows = stmt.query_map(params![now_str], |row| row.get::<String>(0))?;
        let mut set = HashSet::new();
        for r in rows {
            set.insert(r?);
        }
        Ok(set)
    }

    /// Checks active non-expired `workstream_leases` held by other sessions/owners matching `file_path`,
    /// ordered oldest-first (`acquired_at ASC`) for earlier-claim-leads arbitration.
    pub fn check_lease_overlap(
        &self,
        current_owner: Option<&str>,
        current_session_id: Option<&str>,
        file_path: &str,
    ) -> CoreResult<Vec<LeaseConflict>> {
        let norm_file = normalize_rel_path(file_path);
        if norm_file.is_empty() {
            return Ok(Vec::new());
        }

        let leases = self.list_active_workstream_leases()?;
        let lease_is_ours = |lease: &WorkstreamLease| -> bool {
            let same_sid = current_session_id
                .zip(lease.session_id.as_deref())
                .is_some_and(|(me_sid, l_sid)| !me_sid.is_empty() && me_sid == l_sid);
            let same_tree =
                current_owner.is_some_and(|me_own| same_owner_tree(me_own, &lease.owner));
            // Workspace-scoped MCP servers (e.g. Antigravity, Claude Code) may acquire a default
            // `owner="agent", session_id=None` lease without inheriting per-conversation env IDs.
            // Never self-block a solo caller (`current_owner=None`) on its own unattributed lease,
            // while still hard-blocking any named peer (`owner != "agent"`) or distinct `session_id`.
            let unattributed_solo_mcp_lease = current_owner.is_none()
                && lease.owner.eq_ignore_ascii_case("agent")
                && lease
                    .session_id
                    .as_deref()
                    .is_none_or(|s| s.trim().is_empty());
            same_sid || same_tree || unattributed_solo_mcp_lease
        };

        // Find our own earliest acquired_at covering `norm_file`, if any, for earlier-claim-leads precedence.
        let mut our_earliest_acquired: Option<&str> = None;
        for lease in &leases {
            if lease_is_ours(lease)
                && lease
                    .path_globs
                    .iter()
                    .any(|pat| glob_matches(pat, &norm_file))
            {
                our_earliest_acquired = Some(lease.acquired_at.as_str());
                break;
            }
        }

        let mut conflicts = Vec::new();
        for lease in &leases {
            if lease_is_ours(lease) {
                continue;
            }
            if let Some(our_ts) = our_earliest_acquired
                && our_ts <= lease.acquired_at.as_str()
            {
                // Earlier-claim-leads: our lease predates this sibling lease.
                continue;
            }
            for pat in &lease.path_globs {
                if glob_matches(pat, &norm_file) {
                    conflicts.push(LeaseConflict {
                        lease_id: lease.lease_id.clone(),
                        task_id: lease.task_id.clone(),
                        owner: lease.owner.clone(),
                        session_id: lease.session_id.clone(),
                        matched_pattern: pat.clone(),
                        file_path: norm_file.clone(),
                        acquired_at: lease.acquired_at.clone(),
                        expires_at: lease.expires_at.clone(),
                    });
                    break;
                }
            }
        }

        Ok(conflicts)
    }

    /// Checks active `InProgress` tasks owned by *other* sessions whose `soft_claim_paths` glob matches `file_path`.
    pub fn check_path_overlap(
        &self,
        current_owner: Option<&str>,
        file_path: &str,
    ) -> CoreResult<Vec<ClaimConflict>> {
        let norm_file = normalize_rel_path(file_path);
        if norm_file.is_empty() {
            return Ok(Vec::new());
        }

        let mut stmt = self.conn.prepare(
            "SELECT id, scope_kind, scope_id, title, spec, done_when, status,
                    owner, waiting_on, recheck_note, rechecked_at, verified_by,
                    soft_claim_paths_json, links_json, created_at, updated_at,
                    kind, stream, not_before_utc, rechecked_premises_json
             FROM tasks
             WHERE status = 'in_progress'
             ORDER BY id ASC",
        )?;
        let rows = stmt.query_map([], row_to_task_with_recheck)?;

        let mut conflicts = Vec::new();
        for row in rows {
            let (task, _) = row?;
            let owner = task.owner.as_deref().unwrap_or("unassigned");
            if current_owner.is_some_and(|me| same_owner_tree(me, owner)) {
                continue;
            }
            for pat in &task.soft_claim_paths {
                if glob_matches(pat, &norm_file) {
                    conflicts.push(ClaimConflict {
                        task_id: task.id.clone(),
                        task_title: task.title.clone(),
                        owner: owner.to_string(),
                        matched_pattern: pat.clone(),
                        file_path: norm_file.clone(),
                    });
                    break;
                }
            }
        }

        Ok(conflicts)
    }

    /// Computes the structured cross-session frontier `{ needs_you, stale, in_progress, ready, blocked, done_count }`.
    pub fn frontier_summary(&self) -> CoreResult<FrontierSummary> {
        self.frontier_summary_with_options(false)
    }

    pub fn frontier_summary_with_options(
        &self,
        separate_contingent_decisions: bool,
    ) -> CoreResult<FrontierSummary> {
        self.frontier_summary_with_flags(separate_contingent_decisions, false)
    }

    pub fn frontier_summary_with_flags(
        &self,
        separate_contingent_decisions: bool,
        hold_unfinished_research_decisions: bool,
    ) -> CoreResult<FrontierSummary> {
        self.frontier_summary_for_stream(
            separate_contingent_decisions,
            hold_unfinished_research_decisions,
            None,
        )
    }

    pub fn frontier_summary_for_stream(
        &self,
        separate_contingent_decisions: bool,
        hold_unfinished_research_decisions: bool,
        stream_filter: Option<&str>,
    ) -> CoreResult<FrontierSummary> {
        let active_entries = self.list_active_entries()?;
        let all_tasks = self.list_all_tasks()?;
        let clean_stream = stream_filter.map(str::trim).filter(|s| !s.is_empty());
        let now_str = jiff::Timestamp::now().to_string();

        let mut decision_block_counts: HashMap<String, usize> = HashMap::new();
        let mut effective_map: HashMap<String, TaskStatus> = HashMap::new();
        let mut reverse_requires: HashMap<String, Vec<String>> = HashMap::new();

        for task in &all_tasks {
            let eff = self.effective_task_status(task)?;
            effective_map.insert(task.id.clone(), eff);
            if !matches!(eff, TaskStatus::Done | TaskStatus::Canceled) {
                let task_node = format!("task:{}", task.id);
                for link in &task.links {
                    if link.relation == LinkRelation::Requires {
                        match link.target_kind {
                            TargetKind::Entry => {
                                *decision_block_counts
                                    .entry(link.target_ref.clone())
                                    .or_insert(0) += 1;
                                reverse_requires
                                    .entry(format!("entry:{}", link.target_ref))
                                    .or_default()
                                    .push(task_node.clone());
                            }
                            TargetKind::Task => {
                                reverse_requires
                                    .entry(format!("task:{}", link.target_ref))
                                    .or_default()
                                    .push(task_node.clone());
                            }
                            TargetKind::File
                            | TargetKind::SessionTurn
                            | TargetKind::Command
                            | TargetKind::Action
                            | TargetKind::Tool => {}
                        }
                    }
                }
            }
        }

        let entry_map: HashMap<&str, &Entry> =
            active_entries.iter().map(|e| (e.id.as_str(), e)).collect();

        let mut valid_horizon_ids: HashSet<String> = HashSet::new();
        let mut unresolved_decisions: Vec<Entry> = Vec::new();
        let mut horizon_active: Vec<Entry> = Vec::new();
        for entry in active_entries.iter().filter(|e| e.open_decision) {
            if self.is_valid_horizon_preanswer(entry)? {
                valid_horizon_ids.insert(entry.id.clone());
                horizon_active.push(entry.clone());
            } else {
                unresolved_decisions.push(entry.clone());
            }
        }

        let unresolved_ids: HashSet<String> =
            unresolved_decisions.iter().map(|e| e.id.clone()).collect();
        for dec in &unresolved_decisions {
            let dec_node = format!("entry:{}", dec.id);
            for link in &dec.links {
                if link.relation == LinkRelation::Requires
                    && link.target_kind == TargetKind::Entry
                    && link.target_ref != dec.id
                    && unresolved_ids.contains(&link.target_ref)
                {
                    reverse_requires
                        .entry(format!("entry:{}", link.target_ref))
                        .or_default()
                        .push(dec_node.clone());
                }
            }
        }

        let mut decision_blast_radius: HashMap<String, usize> = HashMap::new();
        for dec in &unresolved_decisions {
            let start = format!("entry:{}", dec.id);
            let mut visited: HashSet<String> = HashSet::new();
            let mut stack: Vec<String> = reverse_requires.get(&start).cloned().unwrap_or_default();
            while let Some(node) = stack.pop() {
                if node == start || !visited.insert(node.clone()) {
                    continue;
                }
                if let Some(children) = reverse_requires.get(&node) {
                    for ch in children {
                        stack.push(ch.clone());
                    }
                }
            }
            decision_blast_radius.insert(dec.id.clone(), visited.len());
        }

        let mut needs_you: Vec<Entry> = Vec::new();
        let mut contingent_decisions: Vec<Entry> = Vec::new();
        if separate_contingent_decisions {
            for dec in unresolved_decisions {
                let has_unresolved_parent = dec.links.iter().any(|l| {
                    l.relation == LinkRelation::Requires
                        && l.target_kind == TargetKind::Entry
                        && l.target_ref != dec.id
                        && unresolved_ids.contains(&l.target_ref)
                });
                let has_unfinished_research_task = hold_unfinished_research_decisions
                    && dec.links.iter().any(|l| {
                        matches!(l.relation, LinkRelation::Requires | LinkRelation::Uses)
                            && l.target_kind == TargetKind::Task
                            && effective_map.get(&l.target_ref).is_some_and(|st| {
                                !matches!(st, TaskStatus::Done | TaskStatus::Canceled)
                            })
                    });
                if has_unresolved_parent || has_unfinished_research_task {
                    contingent_decisions.push(dec);
                } else {
                    needs_you.push(dec);
                }
            }
            // Cycle safety fallback: if all unresolved decisions were held as contingent AND no task is runnable,
            // promote the highest-impact one so Needs you is never silently empty on a blocked graph.
            let any_runnable_task = all_tasks.iter().any(|t| {
                let eff = effective_map.get(&t.id).copied().unwrap_or(t.status);
                eff == TaskStatus::InProgress
                    || (eff == TaskStatus::Open
                        && is_task_ready(
                            t,
                            &effective_map,
                            &entry_map,
                            &valid_horizon_ids,
                            &now_str,
                        ))
            });
            if needs_you.is_empty() && !contingent_decisions.is_empty() && !any_runnable_task {
                contingent_decisions.sort_by(|a, b| a.id.cmp(&b.id));
                let promoted = contingent_decisions.remove(0);
                needs_you.push(promoted);
            }
            contingent_decisions.sort_by(|a, b| a.id.cmp(&b.id));
            needs_you.sort_by(|a, b| {
                let ca = decision_blast_radius.get(&a.id).copied().unwrap_or(0);
                let cb = decision_blast_radius.get(&b.id).copied().unwrap_or(0);
                cb.cmp(&ca).then_with(|| a.id.cmp(&b.id))
            });
        } else {
            needs_you = unresolved_decisions;
            needs_you.sort_by(|a, b| {
                let ca = decision_block_counts.get(&a.id).copied().unwrap_or(0);
                let cb = decision_block_counts.get(&b.id).copied().unwrap_or(0);
                cb.cmp(&ca).then_with(|| a.id.cmp(&b.id))
            });
        }

        let mut summary = FrontierSummary {
            needs_you,
            contingent_decisions,
            decision_blast_radius: if separate_contingent_decisions {
                decision_blast_radius
            } else {
                HashMap::new()
            },
            horizon_active,
            ..FrontierSummary::default()
        };

        if let Some(st) = clean_stream {
            let stream_decision_ids: HashSet<String> = all_tasks
                .iter()
                .filter(|t| t.stream.as_deref() == Some(st))
                .flat_map(|t| t.links.iter())
                .filter(|l| l.target_kind == TargetKind::Entry)
                .map(|l| l.target_ref.clone())
                .collect();
            let stream_tag = format!("stream:{st}");
            summary.needs_you.retain(|dec| {
                stream_decision_ids.contains(&dec.id)
                    || dec.tags.iter().any(|tg| tg == &stream_tag)
                    || (dec.tags.iter().all(|tg| !tg.starts_with("stream:"))
                        && !all_tasks.iter().any(|t| {
                            t.stream.is_some()
                                && t.stream.as_deref() != Some(st)
                                && t.links.iter().any(|l| {
                                    l.target_kind == TargetKind::Entry && l.target_ref == dec.id
                                })
                        }))
            });
            summary.contingent_decisions.retain(|dec| {
                stream_decision_ids.contains(&dec.id) || dec.tags.iter().any(|tg| tg == &stream_tag)
            });
        }

        let expired_lease_tasks = self
            .list_expired_unrenewed_lease_task_ids()
            .unwrap_or_default();

        for mut task in all_tasks {
            if let Some(st) = clean_stream
                && task.stream.as_deref() != Some(st)
            {
                continue;
            }
            let eff = effective_map.get(&task.id).copied().unwrap_or(task.status);
            match eff {
                TaskStatus::Canceled => {}
                TaskStatus::Done => {
                    summary.done_count += 1;
                }
                TaskStatus::Stale => {
                    task.status = TaskStatus::Stale;
                    summary.stale.push(task);
                }
                TaskStatus::InProgress => {
                    if expired_lease_tasks.contains(&task.id)
                        && is_task_ready(
                            &task,
                            &effective_map,
                            &entry_map,
                            &valid_horizon_ids,
                            &now_str,
                        )
                    {
                        summary.reclaimable_in_progress.push(task.id.clone());
                    }
                    summary.in_progress.push(task);
                }
                TaskStatus::Blocked => {
                    summary.blocked.push(task);
                }
                TaskStatus::Open => {
                    if is_task_ready(
                        &task,
                        &effective_map,
                        &entry_map,
                        &valid_horizon_ids,
                        &now_str,
                    ) {
                        summary.ready.push(task);
                    } else {
                        if let Some(ref nbu) = task.not_before_utc
                            && timestamp_is_after(nbu, &now_str)
                            && task.waiting_on.is_none()
                        {
                            task.waiting_on = Some(format!("not_before_utc:{nbu}"));
                        }
                        summary.blocked.push(task);
                    }
                }
            }
        }

        Ok(summary)
    }
}

fn extract_latest_iso_utc_from_text(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let mut best: Option<String> = None;
    let mut i = 0usize;
    while i + 20 <= bytes.len() {
        if bytes[i].is_ascii_digit()
            && bytes[i + 1].is_ascii_digit()
            && bytes[i + 2].is_ascii_digit()
            && bytes[i + 3].is_ascii_digit()
            && bytes[i + 4] == b'-'
            && bytes[i + 7] == b'-'
            && (bytes[i + 10] == b'T' || bytes[i + 10] == b't')
            && bytes[i + 13] == b':'
            && bytes[i + 16] == b':'
        {
            let mut end = i + 19;
            if end < bytes.len() && bytes[end] == b'.' {
                end += 1;
                while end < bytes.len() && bytes[end].is_ascii_digit() {
                    end += 1;
                }
            }
            if end < bytes.len() && (bytes[end] == b'Z' || bytes[end] == b'z') {
                end += 1;
                if let Some(slice) = text.get(i..end)
                    && slice.parse::<jiff::Timestamp>().is_ok()
                {
                    let cand = slice.to_string();
                    if best
                        .as_deref()
                        .is_none_or(|prev| timestamp_is_after(&cand, prev))
                    {
                        best = Some(cand);
                    }
                }
                i = end;
                continue;
            }
        }
        i += 1;
    }
    best
}

fn is_task_ready(
    task: &TaskRecord,
    effective_map: &HashMap<String, TaskStatus>,
    entry_map: &HashMap<&str, &Entry>,
    valid_horizon_ids: &HashSet<String>,
    now_str: &str,
) -> bool {
    if let Some(ref nbu) = task.not_before_utc
        && timestamp_is_after(nbu, now_str)
    {
        return false;
    }
    for link in &task.links {
        if link.relation != LinkRelation::Requires {
            continue;
        }
        match link.target_kind {
            TargetKind::Task => {
                if effective_map.get(&link.target_ref).copied() != Some(TaskStatus::Done) {
                    return false;
                }
            }
            TargetKind::Entry => match entry_map.get(link.target_ref.as_str()) {
                Some(entry)
                    if entry.status == EntryStatus::Active
                        && (!entry.open_decision || valid_horizon_ids.contains(&entry.id)) => {}
                _ => return false,
            },
            TargetKind::File
            | TargetKind::SessionTurn
            | TargetKind::Command
            | TargetKind::Action
            | TargetKind::Tool => {}
        }
    }
    true
}

fn find_path_to(
    adj: &HashMap<String, Vec<String>>,
    current: &str,
    goal: &str,
    visited: &mut HashSet<String>,
    path: &mut Vec<String>,
) -> bool {
    path.push(current.to_string());
    if current == goal {
        return true;
    }
    if !visited.insert(current.to_string()) {
        path.pop();
        return false;
    }
    if let Some(neighbors) = adj.get(current) {
        for next in neighbors {
            if find_path_to(adj, next, goal, visited, path) {
                return true;
            }
        }
    }
    path.pop();
    false
}

pub(crate) fn upsert_task_in_tx(
    tx: &DbConn,
    task: &TaskRecord,
    explicit_recheck: Option<&TaskRecheckState>,
) -> CoreResult<()> {
    let title = redact_secrets(&task.title);
    let spec = redact_secrets(&task.spec);
    let done_when = redact_secrets(&task.done_when);
    let waiting_on = task.waiting_on.as_deref().map(redact_secrets);
    let recheck_note = task.recheck_note.as_deref().map(redact_secrets);
    let verified_by = task.verified_by.as_deref().map(redact_secrets);

    let prior: Option<(Option<String>, Option<String>, Option<String>)> = tx
        .query_row(
            "SELECT recheck_note, rechecked_at, rechecked_premises_json FROM tasks WHERE id = ?1",
            params![task.id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;

    let (effective_rechecked_at, effective_premises_json): (Option<String>, Option<String>) =
        if let Some(exp) = explicit_recheck {
            let p_json = exp
                .premises
                .as_ref()
                .map(serde_json::to_string)
                .transpose()?;
            (exp.rechecked_at.clone(), p_json)
        } else if let Some(ref note) = recheck_note {
            if note.trim().is_empty() {
                (None, None)
            } else {
                // R7-H4: Persist `task.rechecked_premises` directly when present (e.g. JSONL
                // round-trip into a fresh store!) instead of dropping it to a scalar fallback.
                let task_premises_json = (!task.rechecked_premises.is_empty())
                    .then(|| serde_json::to_string(&task.rechecked_premises))
                    .transpose()?;
                match prior {
                    Some((Some(ref old_note), Some(ref old_ts), ref old_prem))
                        if old_note == note =>
                    {
                        (
                            Some(old_ts.clone()),
                            task_premises_json.or_else(|| old_prem.clone()),
                        )
                    }
                    _ => (Some(task.updated_at.clone()), task_premises_json),
                }
            }
        } else {
            (None, None)
        };

    let claims_json = serde_json::to_string(&task.soft_claim_paths)?;
    let links_json = serde_json::to_string(&task.links)?;

    tx.execute(
        "INSERT INTO tasks (
            id, scope_kind, scope_id, title, spec, done_when, status,
            owner, waiting_on, recheck_note, rechecked_at, verified_by,
            soft_claim_paths_json, links_json, created_at, updated_at,
            kind, stream, not_before_utc, rechecked_premises_json
        ) VALUES (
            ?1, ?2, ?3, ?4, ?5, ?6, ?7,
            ?8, ?9, ?10, ?11, ?12,
            ?13, ?14, ?15, ?16,
            ?17, ?18, ?19, ?20
        )
        ON CONFLICT(id) DO UPDATE SET
            scope_kind = excluded.scope_kind,
            scope_id = excluded.scope_id,
            title = excluded.title,
            spec = excluded.spec,
            done_when = excluded.done_when,
            status = excluded.status,
            owner = excluded.owner,
            waiting_on = excluded.waiting_on,
            recheck_note = excluded.recheck_note,
            rechecked_at = excluded.rechecked_at,
            verified_by = excluded.verified_by,
            soft_claim_paths_json = excluded.soft_claim_paths_json,
            links_json = excluded.links_json,
            created_at = excluded.created_at,
            updated_at = excluded.updated_at,
            kind = excluded.kind,
            stream = excluded.stream,
            not_before_utc = excluded.not_before_utc,
            rechecked_premises_json = excluded.rechecked_premises_json",
        params![
            task.id,
            task.scope.kind.as_str(),
            task.scope.id,
            title,
            spec,
            done_when,
            task.status.as_str(),
            task.owner,
            waiting_on,
            recheck_note,
            effective_rechecked_at,
            verified_by,
            claims_json,
            links_json,
            task.created_at,
            task.updated_at,
            task.kind.map(TaskKind::as_str),
            task.stream,
            task.not_before_utc,
            effective_premises_json,
        ],
    )?;

    Ok(())
}

fn row_to_task_with_recheck(row: &DbRow) -> DbResult<(TaskRecord, TaskRecheckState)> {
    let scope_kind_raw: String = row.get(1)?;
    let scope_id: String = row.get(2)?;
    let status_raw: String = row.get(6)?;
    let rechecked_at: Option<String> = row.get(10)?;
    let claims_json: String = row.get(12)?;
    let links_json: String = row.get(13)?;

    let soft_claim_paths: Vec<String> = serde_json::from_str(&claims_json).unwrap_or_default();
    let links: Vec<Link> = serde_json::from_str(&links_json).unwrap_or_default();

    let kind_raw: Option<String> = row.get(16)?;
    let stream: Option<String> = row.get(17)?;
    let not_before_utc: Option<String> = row.get(18)?;
    let premises_raw: Option<String> = row.get(19)?;
    let premises = premises_raw
        .as_deref()
        .and_then(|s| serde_json::from_str::<std::collections::BTreeMap<String, String>>(s).ok());

    let record = TaskRecord {
        id: row.get(0)?,
        scope: ScopeRef {
            kind: ScopeKind::parse(&scope_kind_raw).unwrap_or(ScopeKind::Project),
            id: scope_id,
        },
        title: row.get(3)?,
        spec: row.get(4)?,
        done_when: row.get(5)?,
        status: TaskStatus::parse(&status_raw).unwrap_or(TaskStatus::Open),
        kind: kind_raw.as_deref().and_then(TaskKind::parse),
        stream,
        not_before_utc,
        owner: row.get(7)?,
        waiting_on: row.get(8)?,
        recheck_note: row.get(9)?,
        rechecked_premises: premises.clone().unwrap_or_default(),
        verified_by: row.get(11)?,
        soft_claim_paths,
        links,
        created_at: row.get(14)?,
        updated_at: row.get(15)?,
    };

    Ok((
        record,
        TaskRecheckState {
            rechecked_at,
            premises,
        },
    ))
}

fn is_doc_anchor_path(path: &str) -> bool {
    let trimmed = path.trim();
    if trimmed.is_empty() || trimmed.split(['/', '\\']).any(|seg| seg == "..") {
        return false;
    }
    let norm = normalize_rel_path(trimmed);
    let lower = norm.to_ascii_lowercase();
    let file_name = lower.rsplit('/').next().unwrap_or(&lower);
    if matches!(file_name, "readme" | "changelog" | "license" | "notice") {
        return true;
    }
    std::path::Path::new(file_name)
        .extension()
        .is_some_and(|ext| {
            ext.eq_ignore_ascii_case("md")
                || ext.eq_ignore_ascii_case("mdx")
                || ext.eq_ignore_ascii_case("rst")
                || ext.eq_ignore_ascii_case("adoc")
        })
}

/// Returns true only when an anchor drift on an `Active` `Rule` or `Decision` represents a
/// mechanical edit to a documentation file (`ModifiedSinceCommit` on a doc `File` anchor).
/// Code/config files, `Symbol`/`Commit` anchors, deletions (`FileMissing`/`SymbolMissing`/
/// `CommitMissing`), legacy untyped drift (`drift_kind: None`), and empirical `Fact` entries
/// always fail closed and reopen `Done` tasks.
fn anchor_drift_is_non_reopening_for_done_task(
    entry_kind: super::types::EntryKind,
    anchor: &super::types::Anchor,
) -> bool {
    matches!(
        entry_kind,
        super::types::EntryKind::Rule | super::types::EntryKind::Decision
    ) && anchor.kind == super::types::AnchorKind::File
        && anchor.drift_kind == Some(super::types::AnchorDriftKind::ModifiedSinceCommit)
        && is_doc_anchor_path(&anchor.path)
}

fn generate_task_id(title: &str, ts: &str) -> String {
    let slug = crate::config::sanitize_slug(title);
    let short = crate::config::short_sha256_hex(&format!("task:{title}:{ts}"));
    let suffix = &short[..8.min(short.len())];
    format!("task/{slug}-{suffix}")
}
