use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::error::{CoreError, CoreResult};
use crate::redact::redact_secrets;
use crate::store::next_timestamp_rfc3339;
use crate::tasks::LeaseFenceToken;

/// Tri-state (plus in-flight `Pending`) outcome for external side effects executed outside
/// SQLite `SAVEPOINT` rollback boundaries.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExternalEffectOutcome {
    /// Write-ahead intent recorded before dispatch; process is still in-flight or crashed.
    Pending,
    /// External server confirmed execution; side effect committed.
    Committed,
    /// Mid-flight crash, EOF, timeout, or transport break — side effect may or may not have landed.
    /// Blocks blind replay until explicitly reconciled via readback or operator override.
    Unknown,
    /// External server cleanly rejected the request before committing (safe to retry).
    Failed,
}

impl ExternalEffectOutcome {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Committed => "committed",
            Self::Unknown => "unknown",
            Self::Failed => "failed",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "pending" | "in_flight" => Some(Self::Pending),
            "committed" | "committed_external" | "ok" | "succeeded" => Some(Self::Committed),
            "unknown" | "ambiguous" | "crashed" => Some(Self::Unknown),
            "failed" | "rejected" | "aborted" => Some(Self::Failed),
            _ => None,
        }
    }

    /// Returns `true` when this outcome must block blind replay unless `allow_replay` is set.
    pub const fn blocks_blind_replay(self) -> bool {
        match self {
            Self::Pending | Self::Committed | Self::Unknown => true,
            Self::Failed => false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExternalEffectRecord {
    pub operation_id: String,
    pub server: String,
    pub tool: String,
    pub outcome: ExternalEffectOutcome,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub writer: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lease_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lease_epoch: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub op_seq: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pid: Option<u32>,
    #[serde(default)]
    pub verified_readback: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub readback_tool: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    pub started_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone)]
pub struct NewExternalEffectIntent {
    pub operation_id: String,
    pub server: String,
    pub tool: String,
    pub fence: Option<LeaseFenceToken>,
}

/// Crash-safe, atomically persisted write-ahead ledger for external side effects.
///
/// Lives outside SQLite `SAVEPOINT` transactions so a late script rollback can never erase
/// evidence of an already-dispatched or mid-flight crashed external mutation.
#[derive(Debug, Clone)]
pub struct ExternalEffectLedger {
    path: PathBuf,
}

impl ExternalEffectLedger {
    pub fn new(store_dir: &Path) -> Self {
        Self {
            path: store_dir.join("external-effects-ledger.json"),
        }
    }

    pub fn from_path(path: PathBuf) -> Self {
        Self { path }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Loads all records, normalizing any legacy JSON shape into typed `ExternalEffectRecord`s.
    pub fn load_records(&self) -> CoreResult<BTreeMap<String, ExternalEffectRecord>> {
        if !self.path.is_file() {
            return Ok(BTreeMap::new());
        }
        let raw = fs_err::read_to_string(&self.path)?;
        if raw.trim().is_empty() {
            return Ok(BTreeMap::new());
        }
        let map: BTreeMap<String, serde_json::Value> = serde_json::from_str(&raw)?;
        let mut out = BTreeMap::new();
        for (op_id, val) in map {
            if let Ok(rec) = serde_json::from_value::<ExternalEffectRecord>(val.clone()) {
                out.insert(op_id, rec);
                continue;
            }
            // Upgrade pre-tri-state ledger records (`status: "committed_external"`).
            let server = val
                .get("server")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("")
                .to_string();
            let tool = val
                .get("tool")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("")
                .to_string();
            let status_str = val
                .get("outcome")
                .or_else(|| val.get("status"))
                .and_then(serde_json::Value::as_str)
                .unwrap_or("committed");
            let outcome =
                ExternalEffectOutcome::parse(status_str).unwrap_or(ExternalEffectOutcome::Unknown);
            let verified_readback = val
                .get("verified_readback")
                .and_then(serde_json::Value::as_bool)
                .unwrap_or(false);
            let readback_tool = val
                .get("readback_tool")
                .and_then(serde_json::Value::as_str)
                .map(ToString::to_string);
            let now = next_timestamp_rfc3339();
            out.insert(
                op_id.clone(),
                ExternalEffectRecord {
                    operation_id: op_id,
                    server,
                    tool,
                    outcome,
                    writer: None,
                    lease_id: None,
                    lease_epoch: None,
                    op_seq: None,
                    pid: None,
                    verified_readback,
                    readback_tool,
                    detail: None,
                    started_at: now.clone(),
                    updated_at: now,
                },
            );
        }
        Ok(out)
    }

    fn save_records_atomic(
        &self,
        records: &BTreeMap<String, ExternalEffectRecord>,
    ) -> CoreResult<()> {
        if let Some(parent) = self.path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs_err::create_dir_all(parent)?;
        }
        let payload = serde_json::to_vec_pretty(records)?;
        let file_name = self
            .path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("external-effects-ledger.json");
        let tmp_path = self.path.with_file_name(format!(
            ".{file_name}.tmp.{}.{}",
            std::process::id(),
            jiff::Timestamp::now().as_nanosecond()
        ));
        {
            let mut file = fs_err::File::create(&tmp_path)?;
            file.write_all(&payload)?;
            file.sync_all()?;
        }
        fs_err::rename(&tmp_path, &self.path)?;
        Ok(())
    }

    fn with_locked<T>(&self, f: impl FnOnce() -> CoreResult<T>) -> CoreResult<T> {
        if let Some(parent) = self.path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs_err::create_dir_all(parent)?;
        }
        let lock_path = self.path.with_file_name("effects.lock");
        let lock_file = std::fs::OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .open(&lock_path)?;
        lock_file.lock()?;
        let res = f();
        let _ = lock_file.unlock();
        res
    }

    fn recover_crashed_intents_in_map(
        records: &mut BTreeMap<String, ExternalEffectRecord>,
        current_pid: u32,
    ) -> Vec<ExternalEffectRecord> {
        let mut recovered = Vec::new();
        let now = next_timestamp_rfc3339();
        for rec in records.values_mut() {
            if rec.outcome != ExternalEffectOutcome::Pending {
                continue;
            }
            let origin_alive = match rec.pid {
                Some(pid) if pid == current_pid => true,
                Some(pid) => is_pid_alive(pid),
                None => false,
            };
            if !origin_alive {
                rec.outcome = ExternalEffectOutcome::Unknown;
                rec.detail = Some(format!(
                    "interrupted_in_flight_intent (origin pid {:?} not live; active pid {current_pid})",
                    rec.pid
                ));
                rec.updated_at.clone_from(&now);
                recovered.push(rec.clone());
            }
        }
        recovered
    }

    /// Promotes any stale `Pending` intents from dead (crashed) PIDs to `Unknown`
    /// so mid-flight crashes leave deterministic `outcome = "unknown"` records.
    pub fn recover_crashed_intents(&self) -> CoreResult<Vec<ExternalEffectRecord>> {
        self.recover_crashed_intents_for_pid(std::process::id())
    }

    pub fn recover_crashed_intents_for_pid(
        &self,
        current_pid: u32,
    ) -> CoreResult<Vec<ExternalEffectRecord>> {
        self.with_locked(|| {
            let mut records = self.load_records()?;
            let recovered = Self::recover_crashed_intents_in_map(&mut records, current_pid);
            if !recovered.is_empty() {
                self.save_records_atomic(&records)?;
            }
            Ok(recovered)
        })
    }

    /// Checks whether `operation_id` is blocked by an existing `Committed`, `Unknown`, or `Pending`
    /// record (after promoting any stale crashed `Pending` intents to `Unknown`), and if allowed,
    /// atomically persists a pre-dispatch `Pending` write-ahead intent.
    pub fn begin_intent(
        &self,
        intent: NewExternalEffectIntent,
        allow_replay: bool,
    ) -> CoreResult<ExternalEffectRecord> {
        self.with_locked(|| {
            let mut records = self.load_records()?;
            let recovered =
                Self::recover_crashed_intents_in_map(&mut records, std::process::id());
            let mut dirty = !recovered.is_empty();

            if !allow_replay
                && let Some(prev) = records.get(&intent.operation_id)
                && prev.outcome.blocks_blind_replay()
            {
                if dirty {
                    self.save_records_atomic(&records)?;
                }
                let hint = match prev.outcome {
                    ExternalEffectOutcome::Unknown => {
                        "Mid-flight crash or ambiguous transport failure left outcome='unknown'. Inspect remote state via readback and call `fc.mcp.reconcile(operation_id, 'committed'|'failed')` or pass `{ allow_replay: true }` after idempotency verification."
                    }
                    ExternalEffectOutcome::Pending => {
                        "Another call with the same operation_id is currently in-flight (`outcome='pending'`)."
                    }
                    ExternalEffectOutcome::Committed => {
                        "Already committed outside SQLite rollback boundary (`outcome='committed'`). Reconcile via readback or pass `{ allow_replay: true }` if intentional."
                    }
                    ExternalEffectOutcome::Failed => "",
                };
                return Err(CoreError::InvalidArgument(format!(
                    "[fc_effect_barrier] Refused replaying non-idempotent external MCP mutation '{}.{}' (operation_id='{}'): prior_outcome={}. {hint}",
                    intent.server,
                    intent.tool,
                    intent.operation_id,
                    prev.outcome.as_str()
                )));
            }

            let now = next_timestamp_rfc3339();
            let rec = ExternalEffectRecord {
                operation_id: intent.operation_id.clone(),
                server: intent.server,
                tool: intent.tool,
                outcome: ExternalEffectOutcome::Pending,
                writer: intent.fence.as_ref().map(|f| redact_secrets(&f.writer)),
                lease_id: intent.fence.as_ref().map(|f| f.lease_id.clone()),
                lease_epoch: intent.fence.as_ref().map(|f| f.lease_epoch),
                op_seq: intent.fence.as_ref().map(|f| f.op_seq),
                pid: Some(std::process::id()),
                verified_readback: false,
                readback_tool: None,
                detail: None,
                started_at: now.clone(),
                updated_at: now,
            };
            records.insert(intent.operation_id, rec.clone());
            dirty = true;
            if dirty {
                self.save_records_atomic(&records)?;
            }
            Ok(rec)
        })
    }

    /// Atomically transitions a pre-dispatch `Pending` intent to `Committed`.
    pub fn mark_committed(&self, operation_id: &str) -> CoreResult<Option<ExternalEffectRecord>> {
        self.with_locked(|| {
            let mut records = self.load_records()?;
            let Some(rec) = records.get_mut(operation_id) else {
                return Ok(None);
            };
            rec.outcome = ExternalEffectOutcome::Committed;
            rec.detail = None;
            rec.updated_at = next_timestamp_rfc3339();
            let cloned = rec.clone();
            self.save_records_atomic(&records)?;
            Ok(Some(cloned))
        })
    }

    /// Classifies an execution error and transitions the intent to `Unknown` (transport break,
    /// EOF, timeout, signal/kill) or `Failed` (explicit server-side JSON-RPC rejection).
    pub fn mark_error(
        &self,
        operation_id: &str,
        error_msg: &str,
    ) -> CoreResult<Option<ExternalEffectRecord>> {
        let outcome = classify_dispatch_error_outcome(error_msg);
        self.with_locked(|| {
            let mut records = self.load_records()?;
            let Some(rec) = records.get_mut(operation_id) else {
                return Ok(None);
            };
            rec.outcome = outcome;
            rec.detail = Some(redact_secrets(error_msg));
            rec.updated_at = next_timestamp_rfc3339();
            let cloned = rec.clone();
            self.save_records_atomic(&records)?;
            Ok(Some(cloned))
        })
    }

    /// Explicitly reconciles an `Unknown` (or `Pending`) record after readback verification.
    pub fn reconcile(
        &self,
        operation_id: &str,
        resolved_outcome: ExternalEffectOutcome,
        note: Option<&str>,
    ) -> CoreResult<ExternalEffectRecord> {
        if matches!(
            resolved_outcome,
            ExternalEffectOutcome::Pending | ExternalEffectOutcome::Unknown
        ) {
            return Err(CoreError::InvalidArgument(
                "reconcile target outcome must be 'committed' or 'failed'".to_string(),
            ));
        }
        self.with_locked(|| {
            let mut records = self.load_records()?;
            let rec = records.get_mut(operation_id).ok_or_else(|| {
                CoreError::EntryNotFound(format!("external effect '{operation_id}' not found"))
            })?;
            rec.outcome = resolved_outcome;
            rec.verified_readback = resolved_outcome == ExternalEffectOutcome::Committed;
            rec.detail = note
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(redact_secrets);
            rec.updated_at = next_timestamp_rfc3339();
            let cloned = rec.clone();
            self.save_records_atomic(&records)?;
            Ok(cloned)
        })
    }

    /// Marks `Committed` entries for `server` as readback-verified when a subsequent readonly tool
    /// inspects that server. Never auto-resolves `Unknown` entries without explicit reconciliation.
    pub fn mark_server_readback_verified(
        &self,
        server: &str,
        readback_tool: &str,
    ) -> CoreResult<usize> {
        if !self.path.is_file() {
            return Ok(0);
        }
        self.with_locked(|| {
            let mut records = self.load_records()?;
            let mut count = 0usize;
            let now = next_timestamp_rfc3339();
            for rec in records.values_mut() {
                if rec.server == server
                    && rec.outcome == ExternalEffectOutcome::Committed
                    && !rec.verified_readback
                {
                    rec.verified_readback = true;
                    rec.readback_tool = Some(readback_tool.to_string());
                    rec.updated_at.clone_from(&now);
                    count += 1;
                }
            }
            if count > 0 {
                self.save_records_atomic(&records)?;
            }
            Ok(count)
        })
    }
}

fn is_pid_alive(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    if pid == std::process::id() {
        return true;
    }
    #[cfg(target_os = "linux")]
    {
        Path::new("/proc").join(pid.to_string()).exists()
    }
    #[cfg(all(unix, not(target_os = "linux")))]
    {
        // `/bin/kill -0 <pid>` avoids unsafe libc FFI while staying POSIX-portable.
        let Ok(output) = std::process::Command::new("/bin/kill")
            .args(["-0", &pid.to_string()])
            .output()
        else {
            return true;
        };
        if output.status.success() {
            return true;
        }
        let stderr = String::from_utf8_lossy(&output.stderr).to_ascii_lowercase();
        if stderr.contains("operation not permitted") || stderr.contains("eperm") {
            return true;
        }
        if stderr.contains("no such process") || stderr.contains("esrch") {
            return false;
        }
        false
    }
    #[cfg(not(unix))]
    {
        false
    }
}

/// Classifies a dispatch failure into `Failed` (explicit server-side refusal before commit) vs
/// `Unknown` (mid-flight transport/EOF/timeout ambiguity where side-effect commit is uncertain).
pub fn classify_dispatch_error_outcome(error_msg: &str) -> ExternalEffectOutcome {
    let low = error_msg.to_ascii_lowercase();
    if low.contains("json-rpc error")
        || low.contains("invalid params")
        || low.contains("method not found")
        || low.contains("permission denied")
        || low.contains("validation failed")
        || low.contains("bad request")
    {
        ExternalEffectOutcome::Failed
    } else {
        ExternalEffectOutcome::Unknown
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Barrier};
    use std::thread;

    fn make_ledger() -> (tempfile::TempDir, ExternalEffectLedger) {
        let dir = tempfile::tempdir().expect("tempdir");
        let ledger = ExternalEffectLedger::new(dir.path());
        (dir, ledger)
    }

    fn write_raw_pending(ledger: &ExternalEffectLedger, op_id: &str, pid: Option<u32>) {
        let mut map = ledger.load_records().expect("load");
        let now = next_timestamp_rfc3339();
        map.insert(
            op_id.to_string(),
            ExternalEffectRecord {
                operation_id: op_id.to_string(),
                server: "billing".to_string(),
                tool: "charge".to_string(),
                outcome: ExternalEffectOutcome::Pending,
                writer: None,
                lease_id: None,
                lease_epoch: None,
                op_seq: None,
                pid,
                verified_readback: false,
                readback_tool: None,
                detail: None,
                started_at: now.clone(),
                updated_at: now,
            },
        );
        ledger.save_records_atomic(&map).expect("save");
    }

    #[test]
    fn live_pid_pending_intent_is_not_marked_unknown() {
        let (_dir, ledger) = make_ledger();
        let my_pid = std::process::id();
        write_raw_pending(&ledger, "op-self", Some(my_pid));

        let mut live_child = std::process::Command::new("/bin/sleep")
            .arg("30")
            .spawn()
            .expect("spawn sleep");
        let child_pid = live_child.id();
        write_raw_pending(&ledger, "op-live-other", Some(child_pid));

        let recovered = ledger.recover_crashed_intents().expect("recover");
        assert!(recovered.is_empty(), "live intents must not be recovered");

        // Even when simulating a different active PID, our live process PID must remain Pending.
        let recovered_other_view = ledger
            .recover_crashed_intents_for_pid(my_pid.saturating_add(1))
            .expect("recover other view");
        assert!(
            recovered_other_view.is_empty(),
            "live process PID must stay Pending"
        );

        let recs = ledger.load_records().expect("load");
        assert_eq!(recs["op-self"].outcome, ExternalEffectOutcome::Pending);
        assert_eq!(
            recs["op-live-other"].outcome,
            ExternalEffectOutcome::Pending
        );

        let _ = live_child.kill();
        let _ = live_child.wait();
    }

    #[test]
    fn dead_pid_pending_intent_is_marked_unknown() {
        let (_dir, ledger) = make_ledger();
        let mut child = std::process::Command::new("/usr/bin/true")
            .spawn()
            .expect("spawn true");
        let dead_pid = child.id();
        let status = child.wait().expect("wait true");
        assert!(status.success());

        write_raw_pending(&ledger, "op-exited-child", Some(dead_pid));
        write_raw_pending(&ledger, "op-nonexistent", Some(999_999));

        let recovered = ledger.recover_crashed_intents().expect("recover");
        assert_eq!(recovered.len(), 2);

        let recs = ledger.load_records().expect("load");
        assert_eq!(
            recs["op-exited-child"].outcome,
            ExternalEffectOutcome::Unknown
        );
        assert_eq!(
            recs["op-nonexistent"].outcome,
            ExternalEffectOutcome::Unknown
        );
    }

    #[test]
    fn concurrent_threads_do_not_lose_intents() {
        let (_dir, ledger) = make_ledger();
        let threads = 8usize;
        let per_thread = 12usize;
        let barrier = Arc::new(Barrier::new(threads));

        let mut handles = Vec::with_capacity(threads);
        for t in 0..threads {
            let l = ledger.clone();
            let b = Arc::clone(&barrier);
            handles.push(thread::spawn(move || {
                b.wait();
                for i in 0..per_thread {
                    let op_id = format!("op-t{t}-i{i}");
                    l.begin_intent(
                        NewExternalEffectIntent {
                            operation_id: op_id.clone(),
                            server: "svc".to_string(),
                            tool: "write".to_string(),
                            fence: None,
                        },
                        false,
                    )
                    .expect("begin_intent");
                    if i % 2 == 0 {
                        l.mark_committed(&op_id).expect("mark_committed");
                    } else {
                        l.mark_error(&op_id, "json-rpc error: invalid params")
                            .expect("mark_error");
                    }
                }
            }));
        }

        for h in handles {
            h.join().expect("thread join");
        }

        let recs = ledger.load_records().expect("load");
        assert_eq!(recs.len(), threads * per_thread);
        for t in 0..threads {
            for i in 0..per_thread {
                let op_id = format!("op-t{t}-i{i}");
                let expected = if i % 2 == 0 {
                    ExternalEffectOutcome::Committed
                } else {
                    ExternalEffectOutcome::Failed
                };
                assert_eq!(recs[&op_id].outcome, expected, "op_id={op_id}");
            }
        }
    }
}
