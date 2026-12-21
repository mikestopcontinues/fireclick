use thiserror::Error;

use crate::types::TaskStatus;

#[derive(Debug, Error)]
pub enum CoreError {
    #[error("sqlite error: {0}")]
    Sqlite(#[from] sqlx::Error),

    #[error("io error: {0}")]
    Io(#[from] std::io::Error),

    #[error("json serialization error: {0}")]
    Json(#[from] serde_json::Error),

    #[error("toml parse error: {0}")]
    TomlDe(#[from] toml::de::Error),

    #[error("toml serialize error: {0}")]
    TomlSer(#[from] toml::ser::Error),

    #[error("provenance violation: {0}")]
    ProvenanceViolation(String),

    #[error("entry not found: {0}")]
    EntryNotFound(String),

    #[error("invalid argument: {0}")]
    InvalidArgument(String),

    #[error("configuration error: {0}")]
    Config(String),

    #[error("permission denied: {0}")]
    PermissionDenied(String),

    #[error("archive error: {0}")]
    Archive(String),

    #[error("task gate failure: {0}")]
    TaskGate(#[from] TaskGateError),
}

pub type CoreResult<T> = Result<T, CoreError>;

#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum TaskGateError {
    #[error("task not found: {0}")]
    TaskNotFound(String),

    #[error("dependency cycle detected on requires edge: {}", cycle.join(" -> "))]
    CycleDetected { cycle: Vec<String> },

    #[error(
        "cannot transition task '{task_id}' to {target:?}: required task '{dependency_id}' is {dependency_status:?} (must be done)"
    )]
    UnmetTaskDependency {
        task_id: String,
        target: TaskStatus,
        dependency_id: String,
        dependency_status: Option<TaskStatus>,
    },

    #[error(
        "cannot transition task '{task_id}' to {target:?}: required decision '{decision_id}' is still open or missing"
    )]
    OpenDecisionDependency {
        task_id: String,
        target: TaskStatus,
        decision_id: String,
    },

    #[error(
        "cannot transition task '{task_id}' to {target:?}: task is stale due to upstream evidence ({reasons}); record a recheck_note or refresh drifted anchors first"
    )]
    StaleTask {
        task_id: String,
        target: TaskStatus,
        reasons: String,
    },

    #[error("transitioning task '{task_id}' to blocked requires a non-empty waiting_on value")]
    MissingWaitingOn { task_id: String },

    #[error("transitioning task '{task_id}' to done requires a non-empty verified_by value")]
    MissingVerifiedBy { task_id: String },

    #[error("{0}")]
    LeaseFence(#[from] LeaseFenceError),

    #[error("storage failure during task operation: {0}")]
    Storage(String),
}

#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum LeaseFenceError {
    #[error("[fc_lease_fence] lease '{lease_id}' is missing or expired")]
    LeaseMissingOrExpired { lease_id: String },

    #[error(
        "[fc_lease_fence] stale lease_epoch for '{lease_id}': caller epoch {caller_epoch} != current epoch {current_epoch} (held by '{current_owner}')"
    )]
    StaleEpoch {
        lease_id: String,
        caller_epoch: u64,
        current_epoch: u64,
        current_owner: String,
    },

    #[error(
        "[fc_lease_fence] writer mismatch for '{lease_id}': caller '{caller_writer}' is outside owner tree '{current_owner}'"
    )]
    WriterMismatch {
        lease_id: String,
        caller_writer: String,
        current_owner: String,
    },

    #[error(
        "[fc_lease_fence] non-monotonic op_seq for '{lease_id}' (epoch {lease_epoch}): caller op_seq {caller_op_seq} <= last_op_seq {last_op_seq}"
    )]
    NonMonotonicOpSeq {
        lease_id: String,
        lease_epoch: u64,
        caller_op_seq: u64,
        last_op_seq: u64,
    },

    #[error("lease fence storage failure: {0}")]
    Storage(String),
}
