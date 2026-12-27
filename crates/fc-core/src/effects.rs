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

    /// Promotes any stale `Pending` intents from other (crashed) PIDs to `Unknown`
    /// so mid-flight crashes leave deterministic `outcome = "unknown"` records.
    pub fn recover_crashed_intents(&self) -> CoreResult<Vec<ExternalEffectRecord>> {
        self.recover_crashed_intents_for_pid(std::process::id())
    }

    pub fn recover_crashed_intents_for_pid(
        &self,
        current_pid: u32,
    ) -> CoreResult<Vec<ExternalEffectRecord>> {
        let mut records = self.load_records()?;
        let mut recovered = Vec::new();
        let now = next_timestamp_rfc3339();
        for rec in records.values_mut() {
            if rec.outcome == ExternalEffectOutcome::Pending && rec.pid != Some(current_pid) {
                rec.outcome = ExternalEffectOutcome::Unknown;
                rec.detail = Some(format!(
                    "interrupted_in_flight_intent (origin pid {:?} != active pid {current_pid})",
                    rec.pid
                ));
                rec.updated_at.clone_from(&now);
                recovered.push(rec.clone());
            }
        }
        if !recovered.is_empty() {
            self.save_records_atomic(&records)?;
        }
        Ok(recovered)
    }

    /// Checks whether `operation_id` is blocked by an existing `Committed`, `Unknown`, or `Pending`
    /// record (after promoting any stale crashed `Pending` intents to `Unknown`), and if allowed,
    /// atomically persists a pre-dispatch `Pending` write-ahead intent.
    pub fn begin_intent(
        &self,
        intent: NewExternalEffectIntent,
        allow_replay: bool,
    ) -> CoreResult<ExternalEffectRecord> {
        let _ = self.recover_crashed_intents()?;
        let mut records = self.load_records()?;

        if !allow_replay
            && let Some(prev) = records.get(&intent.operation_id)
            && prev.outcome.blocks_blind_replay()
        {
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
        self.save_records_atomic(&records)?;
        Ok(rec)
    }

    /// Atomically transitions a pre-dispatch `Pending` intent to `Committed`.
    pub fn mark_committed(&self, operation_id: &str) -> CoreResult<Option<ExternalEffectRecord>> {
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
    }

    /// Classifies an execution error and transitions the intent to `Unknown` (transport break,
    /// EOF, timeout, signal/kill) or `Failed` (explicit server-side JSON-RPC rejection).
    pub fn mark_error(
        &self,
        operation_id: &str,
        error_msg: &str,
    ) -> CoreResult<Option<ExternalEffectRecord>> {
        let outcome = classify_dispatch_error_outcome(error_msg);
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
