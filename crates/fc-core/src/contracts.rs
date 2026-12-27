use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::glob::{glob_matches, normalize_rel_path};
use crate::types::{TaskKind, TaskRecord};

pub const WORKER_OUTPUT_CONTRACT_SCHEMA_VERSION: &str = "fc.worker_output.v1";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ContractFieldKind {
    String,
    Number,
    Boolean,
    StringArray,
    Object,
}

impl ContractFieldKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::String => "string",
            Self::Number => "number",
            Self::Boolean => "boolean",
            Self::StringArray => "string_array",
            Self::Object => "object",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContractFieldSpec {
    pub name: String,
    pub kind: ContractFieldKind,
    pub required: bool,
    #[serde(default)]
    pub non_empty: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub allowed_values: Vec<String>,
    pub description: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkerOutputContract {
    pub schema_version: String,
    pub task_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_kind: Option<TaskKind>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub owned_paths: Vec<String>,
    pub fields: Vec<ContractFieldSpec>,
}

/// Compiles a deterministic machine-checkable JSON `output_contract` tailored to `task`'s kind
/// and owned-path boundaries for `all_ready` parallel worker briefs.
pub fn compile_worker_output_contract(task: &TaskRecord) -> WorkerOutputContract {
    let mut fields = vec![
        ContractFieldSpec {
            name: "task_id".to_string(),
            kind: ContractFieldKind::String,
            required: true,
            non_empty: true,
            allowed_values: vec![task.id.clone()],
            description: "Exact task ID assigned to this worker slice.".to_string(),
        },
        ContractFieldSpec {
            name: "status".to_string(),
            kind: ContractFieldKind::String,
            required: true,
            non_empty: true,
            allowed_values: vec!["done".to_string(), "blocked".to_string()],
            description: "Terminal slice outcome ('done' or 'blocked').".to_string(),
        },
        ContractFieldSpec {
            name: "summary".to_string(),
            kind: ContractFieldKind::String,
            required: true,
            non_empty: true,
            allowed_values: Vec::new(),
            description: "Concise plain-language summary of completed work or blocker.".to_string(),
        },
    ];

    match task.kind {
        Some(TaskKind::Research | TaskKind::Review | TaskKind::Design | TaskKind::Decision) => {
            fields.push(ContractFieldSpec {
                name: "findings".to_string(),
                kind: ContractFieldKind::StringArray,
                required: true,
                non_empty: true,
                allowed_values: Vec::new(),
                description: "Concrete evidence-backed findings or review points.".to_string(),
            });
            fields.push(ContractFieldSpec {
                name: "evidence_refs".to_string(),
                kind: ContractFieldKind::StringArray,
                required: true,
                non_empty: false,
                allowed_values: Vec::new(),
                description: "File/symbol paths, commands, or entry IDs backing findings."
                    .to_string(),
            });
        }
        Some(TaskKind::Build | TaskKind::Verify | TaskKind::Delivery) | None => {
            fields.push(ContractFieldSpec {
                name: "files_changed".to_string(),
                kind: ContractFieldKind::StringArray,
                required: true,
                non_empty: false,
                allowed_values: Vec::new(),
                description: "Workspace-relative file paths edited (must stay inside owned_paths)."
                    .to_string(),
            });
            fields.push(ContractFieldSpec {
                name: "verification_command".to_string(),
                kind: ContractFieldKind::String,
                required: true,
                non_empty: true,
                allowed_values: Vec::new(),
                description: "Exact verification command run to confirm done_when.".to_string(),
            });
            fields.push(ContractFieldSpec {
                name: "verification_passed".to_string(),
                kind: ContractFieldKind::Boolean,
                required: true,
                non_empty: false,
                allowed_values: Vec::new(),
                description:
                    "Boolean result of verification_command (must be true when status='done')."
                        .to_string(),
            });
        }
    }

    let owned_paths: Vec<String> = task
        .soft_claim_paths
        .iter()
        .map(|p| normalize_rel_path(p))
        .filter(|p| !p.is_empty())
        .collect();

    WorkerOutputContract {
        schema_version: WORKER_OUTPUT_CONTRACT_SCHEMA_VERSION.to_string(),
        task_id: task.id.clone(),
        task_kind: task.kind,
        owned_paths,
        fields,
    }
}

/// Validates a worker's structured JSON receipt against its compiled `WorkerOutputContract`.
/// Returns `Ok(())` when every typed field, enum constraint, verification gate, and owned-path
/// boundary holds; otherwise returns `Err(violations)`.
pub fn validate_worker_output(
    contract: &WorkerOutputContract,
    payload: &Value,
) -> Result<(), Vec<String>> {
    let Some(obj) = payload.as_object() else {
        return Err(vec![
            "[fc_output_contract] worker output must be a JSON object".to_string(),
        ]);
    };

    let mut errors = Vec::new();
    for field in &contract.fields {
        let Some(val) = obj.get(&field.name) else {
            if field.required {
                errors.push(format!(
                    "[fc_output_contract] missing required field '{}' ({})",
                    field.name,
                    field.kind.as_str()
                ));
            }
            continue;
        };

        match field.kind {
            ContractFieldKind::String => {
                let Some(s) = val.as_str() else {
                    errors.push(format!(
                        "[fc_output_contract] field '{}' must be a string",
                        field.name
                    ));
                    continue;
                };
                let trimmed = s.trim();
                if field.non_empty && trimmed.is_empty() {
                    errors.push(format!(
                        "[fc_output_contract] field '{}' must be non-empty",
                        field.name
                    ));
                }
                if !field.allowed_values.is_empty()
                    && !field.allowed_values.iter().any(|a| a == trimmed)
                {
                    errors.push(format!(
                        "[fc_output_contract] field '{}' value '{}' is not in allowed set [{}]",
                        field.name,
                        trimmed,
                        field.allowed_values.join(", ")
                    ));
                }
            }
            ContractFieldKind::Number => {
                if !val.is_number() {
                    errors.push(format!(
                        "[fc_output_contract] field '{}' must be a number",
                        field.name
                    ));
                }
            }
            ContractFieldKind::Boolean => {
                if !val.is_boolean() {
                    errors.push(format!(
                        "[fc_output_contract] field '{}' must be a boolean",
                        field.name
                    ));
                }
            }
            ContractFieldKind::StringArray => {
                let Some(arr) = val.as_array() else {
                    errors.push(format!(
                        "[fc_output_contract] field '{}' must be an array of strings",
                        field.name
                    ));
                    continue;
                };
                if field.non_empty && arr.is_empty() {
                    errors.push(format!(
                        "[fc_output_contract] field '{}' must contain at least one item",
                        field.name
                    ));
                }
                for (idx, item) in arr.iter().enumerate() {
                    if item.as_str().is_none_or(|s| s.trim().is_empty()) {
                        errors.push(format!(
                            "[fc_output_contract] field '{}[{idx}]' must be a non-empty string",
                            field.name
                        ));
                    }
                }
            }
            ContractFieldKind::Object => {
                if !val.is_object() {
                    errors.push(format!(
                        "[fc_output_contract] field '{}' must be a JSON object",
                        field.name
                    ));
                }
            }
        }
    }

    // Cross-field invariant 1: status='done' cannot report verification_passed=false.
    if obj.get("status").and_then(Value::as_str) == Some("done")
        && obj.get("verification_passed").and_then(Value::as_bool) == Some(false)
    {
        errors.push(
            "[fc_output_contract] status='done' requires verification_passed=true".to_string(),
        );
    }

    // Cross-field invariant 2: files_changed must remain strictly within contract.owned_paths.
    if !contract.owned_paths.is_empty()
        && let Some(arr) = obj.get("files_changed").and_then(Value::as_array)
    {
        for item in arr {
            if let Some(raw_path) = item.as_str() {
                let norm = normalize_rel_path(raw_path);
                let in_scope = !norm.is_empty()
                    && contract
                        .owned_paths
                        .iter()
                        .any(|pat| pat == &norm || glob_matches(pat, &norm));
                if !in_scope {
                    errors.push(format!(
                        "[fc_output_contract] files_changed path '{}' is outside owned_paths [{}]",
                        raw_path,
                        contract.owned_paths.join(", ")
                    ));
                }
            }
        }
    }

    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors)
    }
}
