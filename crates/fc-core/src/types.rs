use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Layer {
    Knowledge,
    Tasks,
    Workflow,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScopeKind {
    User,
    Org,
    Project,
    Session,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScopeRef {
    pub kind: ScopeKind,
    pub id: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EntryKind {
    Fact,
    Decision,
    Rule,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Authority {
    HumanDecided,
    HumanStated,
    AgentObserved,
    AgentInferred,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EntryStatus {
    Active,
    Superseded,
    Withdrawn,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RuleEffect {
    #[default]
    Guide,
    Warn,
    Gate,
    Block,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ActionPreset {
    ProdDeploy,
    RemoteDbWrite,
    ForcePush,
    ExternalSend,
    SpendMoney,
}

impl ActionPreset {
    pub const ALL: &'static [Self] = &[
        Self::ProdDeploy,
        Self::RemoteDbWrite,
        Self::ForcePush,
        Self::ExternalSend,
        Self::SpendMoney,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ProdDeploy => "prod_deploy",
            Self::RemoteDbWrite => "remote_db_write",
            Self::ForcePush => "force_push",
            Self::ExternalSend => "external_send",
            Self::SpendMoney => "spend_money",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "prod_deploy" | "prod-deploy" | "deploy" => Some(Self::ProdDeploy),
            "remote_db_write" | "remote-db-write" | "remote_db" => Some(Self::RemoteDbWrite),
            "force_push" | "force-push" => Some(Self::ForcePush),
            "external_send" | "external-send" => Some(Self::ExternalSend),
            "spend_money" | "spend-money" | "billing" => Some(Self::SpendMoney),
            _ => None,
        }
    }

    pub const fn description(self) -> &'static str {
        match self {
            Self::ProdDeploy => {
                "Production deploys (cf/wrangler/fly/vercel/netlify/terraform/kubectl/helm/publish/gh workflow enable)"
            }
            Self::RemoteDbWrite => {
                "Remote database migrations, seeds, and mutating SQL writes (excluding --local and --dry-run)"
            }
            Self::ForcePush => "Git force pushes and default-branch remote deletions",
            Self::ExternalSend => {
                "Outbound emails, PR/issue posts, and webhook/messaging API writes"
            }
            Self::SpendMoney => {
                "Paid provisioning, billing, zone creation, and cloud scaling actions"
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AnchorKind {
    File,
    Symbol,
    Commit,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AnchorDriftKind {
    FileMissing,
    SymbolMissing,
    ModifiedSinceCommit,
    CommitMissing,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Anchor {
    pub kind: AnchorKind,
    pub path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub symbol: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub commit_sha: Option<String>,
    #[serde(default)]
    pub drifted: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub drift_kind: Option<AnchorDriftKind>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LinkRelation {
    Requires,
    Uses,
    Evidence,
    AppliesTo,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TargetKind {
    Entry,
    Task,
    File,
    SessionTurn,
    Command,
    Action,
    Tool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Link {
    pub relation: LinkRelation,
    pub target_kind: TargetKind,
    pub target_ref: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    pub id: String,
    pub scope: ScopeRef,
    pub kind: EntryKind,
    pub status: EntryStatus,
    pub authority: Authority,
    pub title: String,
    pub body: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source_quote: Option<String>,
    #[serde(default = "default_rule_effect")]
    pub rule_effect: RuleEffect,
    #[serde(default)]
    pub freeze_paths: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub release_when: Option<String>,
    #[serde(default)]
    pub always_include: bool,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub anchors: Vec<Anchor>,
    #[serde(default)]
    pub links: Vec<Link>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub supersedes_id: Option<String>,
    #[serde(default)]
    pub open_decision: bool,
    pub created_at: String,
    pub updated_at: String,
}

const fn default_rule_effect() -> RuleEffect {
    RuleEffect::Guide
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskStatus {
    Open,
    InProgress,
    Blocked,
    Stale,
    Done,
    Canceled,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskKind {
    Research,
    Decision,
    Design,
    Build,
    Review,
    Verify,
    Delivery,
}

impl TaskKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Research => "research",
            Self::Decision => "decision",
            Self::Design => "design",
            Self::Build => "build",
            Self::Review => "review",
            Self::Verify => "verify",
            Self::Delivery => "delivery",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "research" | "investigate" | "benchmark" => Some(Self::Research),
            "decision" | "decide" => Some(Self::Decision),
            "design" | "plan" | "architecture" => Some(Self::Design),
            "build" | "implement" | "code" | "fix" => Some(Self::Build),
            "review" | "audit" => Some(Self::Review),
            "verify" | "test" | "validation" => Some(Self::Verify),
            "delivery" | "deploy" | "publish" | "rollout" => Some(Self::Delivery),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskRecord {
    pub id: String,
    pub scope: ScopeRef,
    pub title: String,
    pub spec: String,
    pub done_when: String,
    pub status: TaskStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<TaskKind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stream: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub not_before_utc: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub owner: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub waiting_on: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub recheck_note: Option<String>,
    /// Per-premise reviewed snapshots (`entry:<id>` -> `updated_at|status|drifted`, `task:<id>` ->
    /// `updated_at|status`) so JSONL round trips preserve independent premise review state (R7-H4).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub rechecked_premises: BTreeMap<String, String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub verified_by: Option<String>,
    #[serde(default)]
    pub soft_claim_paths: Vec<String>,
    #[serde(default)]
    pub links: Vec<Link>,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum DecisionQuestion {
    Noul {
        instructions: String,
    },
    Choice {
        instructions: String,
        criteria: BTreeMap<String, String>,
    },
    Score {
        instructions: String,
        criteria: Vec<String>,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum DecisionAnswer {
    Noul { prob: f64 },
    Choice { selected: String, confidence: f64 },
    Score { index: usize, normalized: f64 },
}

impl Layer {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Knowledge => "knowledge",
            Self::Tasks => "tasks",
            Self::Workflow => "workflow",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "knowledge" => Some(Self::Knowledge),
            "tasks" | "task" => Some(Self::Tasks),
            "workflow" | "workflows" => Some(Self::Workflow),
            _ => None,
        }
    }
}

impl ScopeKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::User => "user",
            Self::Org => "org",
            Self::Project => "project",
            Self::Session => "session",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "user" | "global" => Some(Self::User),
            "org" => Some(Self::Org),
            "project" | "local" => Some(Self::Project),
            "session" => Some(Self::Session),
            _ => None,
        }
    }

    /// Precedence rank (`User < Org < Project < Session`).
    pub const fn precedence_rank(self) -> u8 {
        match self {
            Self::User => 1,
            Self::Org => 2,
            Self::Project => 3,
            Self::Session => 4,
        }
    }
}

impl ScopeRef {
    pub fn project(id: impl Into<String>) -> Self {
        Self {
            kind: ScopeKind::Project,
            id: id.into(),
        }
    }

    pub fn user() -> Self {
        Self {
            kind: ScopeKind::User,
            id: "user".to_string(),
        }
    }
}

impl EntryKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Fact => "fact",
            Self::Decision => "decision",
            Self::Rule => "rule",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "fact" => Some(Self::Fact),
            "decision" => Some(Self::Decision),
            "rule" => Some(Self::Rule),
            _ => None,
        }
    }
}

impl Authority {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::HumanDecided => "human_decided",
            Self::HumanStated => "human_stated",
            Self::AgentObserved => "agent_observed",
            Self::AgentInferred => "agent_inferred",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "human_decided" => Some(Self::HumanDecided),
            "human_stated" => Some(Self::HumanStated),
            "agent_observed" => Some(Self::AgentObserved),
            "agent_inferred" => Some(Self::AgentInferred),
            _ => None,
        }
    }

    pub const fn requires_source_quote(self) -> bool {
        matches!(self, Self::HumanDecided | Self::HumanStated)
    }

    /// Authority rank (`HumanDecided > HumanStated > AgentObserved > AgentInferred`).
    pub const fn rank_weight(self) -> u8 {
        match self {
            Self::HumanDecided => 4,
            Self::HumanStated => 3,
            Self::AgentObserved => 2,
            Self::AgentInferred => 1,
        }
    }
}

impl EntryStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Superseded => "superseded",
            Self::Withdrawn => "withdrawn",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "active" => Some(Self::Active),
            "superseded" => Some(Self::Superseded),
            "withdrawn" => Some(Self::Withdrawn),
            _ => None,
        }
    }
}

impl RuleEffect {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Guide => "guide",
            Self::Warn => "warn",
            Self::Gate => "gate",
            Self::Block => "block",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "guide" => Some(Self::Guide),
            "warn" => Some(Self::Warn),
            "gate" => Some(Self::Gate),
            "block" => Some(Self::Block),
            _ => None,
        }
    }

    /// Parses persisted SQLite/JSONL values, upgrading legacy `"verify"` rows cleanly without
    /// weakening human-authored invariants (`HumanDecided`/`HumanStated` -> `Block`;
    /// `AgentObserved`/`AgentInferred` -> `Gate`).
    pub fn parse_persisted(s: &str, authority: Authority) -> Option<Self> {
        if let Some(effect) = Self::parse(s) {
            return Some(effect);
        }
        if s.trim().eq_ignore_ascii_case("verify") {
            return Some(if authority.requires_source_quote() {
                Self::Block
            } else {
                Self::Gate
            });
        }
        None
    }

    pub const fn rank(self) -> u8 {
        match self {
            Self::Guide => 0,
            Self::Warn => 1,
            Self::Gate => 2,
            Self::Block => 3,
        }
    }

    /// Returns `true` for effects that can deny tool execution (`Gate` or `Block`).
    pub const fn is_enforcing(self) -> bool {
        matches!(self, Self::Gate | Self::Block)
    }

    /// Returns `true` for effects evaluated during `PreToolUse` (`Warn`, `Gate`, or `Block`).
    pub const fn is_active_guardrail(self) -> bool {
        !matches!(self, Self::Guide)
    }
}

impl Entry {
    /// Returns `true` when this entry is protected against unauthenticated agent mutation,
    /// relaxation, narrowing, or withdrawal (`HumanDecided`/`HumanStated` authority OR permanent
    /// `Block` rule). Unverified `AgentObserved`/`AgentInferred` `Warn` and `Gate` entries are
    /// NOT permanently agent-locked (preventing self-locking ratchets).
    pub const fn is_human_protected(&self) -> bool {
        self.authority.requires_source_quote() || matches!(self.rule_effect, RuleEffect::Block)
    }

    /// Returns `true` when this entry is a locked enforcing guardrail (`Block` OR a human-authored
    /// `Gate`) whose enforcement scope, `freeze_paths`, and invariant text cannot be weakened
    /// without authenticated human authorization.
    pub const fn is_locked_guardrail(&self) -> bool {
        matches!(self.rule_effect, RuleEffect::Block)
            || (matches!(self.rule_effect, RuleEffect::Gate)
                && self.authority.requires_source_quote())
    }

    /// Returns `true` if a legacy pre-v0.15 `block` rule had file/symbol anchors or file-path
    /// `applies_to` links (and therefore enforced an unconditional path freeze prior to the
    /// Guardrails v2 `freeze_paths` split).
    pub fn legacy_block_should_freeze(&self) -> bool {
        self.anchors
            .iter()
            .any(|a| matches!(a.kind, AnchorKind::File | AnchorKind::Symbol))
            || self
                .links
                .iter()
                .any(|l| l.relation == LinkRelation::AppliesTo && l.target_kind == TargetKind::File)
    }
}

impl Anchor {
    /// Parses `file:<path>`, `symbol:<path>#<symbol>`, or `commit:<sha>`.
    pub fn parse_spec(spec: &str, commit_sha: Option<String>) -> Option<Self> {
        let trimmed = spec.trim();
        if let Some(rest) = trimmed.strip_prefix("symbol:") {
            let (path, sym) = rest.split_once('#')?;
            if path.trim().is_empty() || sym.trim().is_empty() {
                return None;
            }
            Some(Self {
                kind: AnchorKind::Symbol,
                path: path.trim().to_string(),
                symbol: Some(sym.trim().to_string()),
                commit_sha,
                drifted: false,
                drift_kind: None,
            })
        } else if let Some(path) = trimmed.strip_prefix("file:") {
            if path.trim().is_empty() {
                return None;
            }
            Some(Self {
                kind: AnchorKind::File,
                path: path.trim().to_string(),
                symbol: None,
                commit_sha,
                drifted: false,
                drift_kind: None,
            })
        } else if let Some(sha) = trimmed.strip_prefix("commit:") {
            if sha.trim().is_empty() {
                return None;
            }
            Some(Self {
                kind: AnchorKind::Commit,
                path: String::new(),
                symbol: None,
                commit_sha: Some(sha.trim().to_string()),
                drifted: false,
                drift_kind: None,
            })
        } else {
            None
        }
    }

    pub fn display_spec(&self) -> String {
        match self.kind {
            AnchorKind::File => format!("file:{}", self.path),
            AnchorKind::Symbol => match self.symbol.as_deref() {
                Some(sym) => format!("symbol:{}#{sym}", self.path),
                None => format!("symbol:{}", self.path),
            },
            AnchorKind::Commit => format!(
                "commit:{}",
                self.commit_sha.as_deref().unwrap_or(self.path.as_str())
            ),
        }
    }
}

impl TaskStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::InProgress => "in_progress",
            Self::Blocked => "blocked",
            Self::Stale => "stale",
            Self::Done => "done",
            Self::Canceled => "canceled",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "open" => Some(Self::Open),
            "in_progress" | "in-progress" => Some(Self::InProgress),
            "blocked" => Some(Self::Blocked),
            "stale" => Some(Self::Stale),
            "done" => Some(Self::Done),
            "canceled" | "cancelled" => Some(Self::Canceled),
            _ => None,
        }
    }
}

impl LinkRelation {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Requires => "requires",
            Self::Uses => "uses",
            Self::Evidence => "evidence",
            Self::AppliesTo => "applies_to",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "requires" => Some(Self::Requires),
            "uses" => Some(Self::Uses),
            "evidence" => Some(Self::Evidence),
            "applies_to" | "applies-to" => Some(Self::AppliesTo),
            _ => None,
        }
    }
}

impl TargetKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Entry => "entry",
            Self::Task => "task",
            Self::File => "file",
            Self::SessionTurn => "session_turn",
            Self::Command => "command",
            Self::Action => "action",
            Self::Tool => "tool",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "entry" => Some(Self::Entry),
            "task" => Some(Self::Task),
            "file" | "path" => Some(Self::File),
            "session_turn" | "session-turn" => Some(Self::SessionTurn),
            "command" | "cmd" => Some(Self::Command),
            "action" => Some(Self::Action),
            "tool" => Some(Self::Tool),
            _ => None,
        }
    }
}

impl Link {
    pub fn display_spec(&self) -> String {
        format!(
            "{}:{}:{}",
            self.relation.as_str(),
            self.target_kind.as_str(),
            self.target_ref
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ValidationKind {
    Code,
    Research,
}

impl ValidationKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Code => "code",
            Self::Research => "research",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "code" | "build" | "impl" | "implementation" => Some(Self::Code),
            "research" | "design" | "audit" | "analysis" => Some(Self::Research),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ValidationVerdict {
    Pass,
    Fail,
}

impl ValidationVerdict {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pass => "pass",
            Self::Fail => "fail",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "pass" | "passed" | "approved" | "clean" => Some(Self::Pass),
            "fail" | "failed" | "reject" | "rejected" | "changes_requested" => Some(Self::Fail),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ValidationTier {
    Tier0,
    Tier1,
}

impl ValidationTier {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Tier0 => "tier0",
            Self::Tier1 => "tier1",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TriagedFinding {
    pub severity: String,
    pub summary: String,
    pub disposition: String,
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ValidationRun {
    pub id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub task_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    pub kind: ValidationKind,
    pub round: u32,
    pub verdict: ValidationVerdict,
    pub critical_count: u32,
    pub high_count: u32,
    pub medium_count: u32,
    pub low_count: u32,
    pub diff_sha: String,
    pub validator_model: String,
    pub systemic_root_cause: String,
    pub data_check_evidence: String,
    #[serde(default)]
    pub triaged_medium_low: Vec<TriagedFinding>,
    #[serde(default)]
    pub findings: Vec<String>,
    pub created_at: String,
}

#[derive(Debug, Clone)]
pub struct NewValidationRun {
    pub id: Option<String>,
    pub task_id: Option<String>,
    pub session_id: Option<String>,
    pub kind: ValidationKind,
    pub round: u32,
    pub verdict: ValidationVerdict,
    pub critical_count: u32,
    pub high_count: u32,
    pub medium_count: u32,
    pub low_count: u32,
    pub diff_sha: String,
    pub validator_model: String,
    pub systemic_root_cause: String,
    pub data_check_evidence: String,
    pub triaged_medium_low: Vec<TriagedFinding>,
    pub findings: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceDiffFingerprint {
    pub diff_sha: String,
    pub changed_lines: usize,
    pub changed_files: Vec<String>,
    pub changed_source_files: Vec<String>,
    pub touches_high_risk: bool,
    pub tier: ValidationTier,
}
