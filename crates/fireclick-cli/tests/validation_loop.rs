use std::fs;
use std::io::Write;
use std::process::{Command, Stdio};

use fc_core::{
    FireclickHome, ValidationKind, ValidationTier, ValidationVerdict,
    compute_workspace_diff_fingerprint,
};
use serde_json::{Value, json};
use tempfile::tempdir;

fn init_git_repo(dir: &std::path::Path) {
    assert!(
        Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(["init", "-q"])
            .status()
            .expect("git init")
            .success()
    );
    assert!(
        Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(["config", "user.email", "test@example.com"])
            .status()
            .expect("git config email")
            .success()
    );
    assert!(
        Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(["config", "user.name", "Test User"])
            .status()
            .expect("git config name")
            .success()
    );
    fs::create_dir_all(dir.join("src")).expect("create src");
    fs::write(dir.join("src/a.ts"), "export const a = 1;\n").expect("write a.ts");
    fs::write(dir.join("src/b.ts"), "export const b = 2;\n").expect("write b.ts");
    assert!(
        Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(["add", "src/a.ts", "src/b.ts"])
            .status()
            .expect("git add")
            .success()
    );
    assert!(
        Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(["commit", "-q", "-m", "initial"])
            .status()
            .expect("git commit")
            .success()
    );
}

#[test]
fn diff_fingerprint_distinguishes_tier0_vs_tier1_and_invalidates_on_edit() {
    let dir = tempdir().expect("tempdir");
    init_git_repo(dir.path());

    let clean = compute_workspace_diff_fingerprint(dir.path());
    assert_eq!(clean.diff_sha, "clean");
    assert_eq!(clean.tier, ValidationTier::Tier0);

    // Small 1-file non-high-risk edit stays Tier 0.
    fs::write(dir.path().join("src/a.ts"), "export const a = 2;\n").expect("edit a.ts");
    let small = compute_workspace_diff_fingerprint(dir.path());
    assert_ne!(small.diff_sha, "clean");
    assert_eq!(small.tier, ValidationTier::Tier0);
    assert_eq!(small.changed_source_files, vec!["src/a.ts"]);

    // Editing a 2nd non-test source file upgrades to Tier 1 and changes diff_sha.
    fs::write(dir.path().join("src/b.ts"), "export const b = 3;\n").expect("edit b.ts");
    let multi = compute_workspace_diff_fingerprint(dir.path());
    assert_ne!(multi.diff_sha, small.diff_sha);
    assert_eq!(multi.tier, ValidationTier::Tier1);
    assert_eq!(multi.changed_source_files.len(), 2);

    // Subsequent edit changes diff_sha again so prior validation pass becomes stale.
    fs::write(dir.path().join("src/b.ts"), "export const b = 4;\n").expect("edit b.ts again");
    let edited = compute_workspace_diff_fingerprint(dir.path());
    assert_ne!(edited.diff_sha, multi.diff_sha);
}

#[test]
fn validation_ledger_enforces_severity_and_triage_invariants() {
    let dir = tempdir().expect("tempdir");
    init_git_repo(dir.path());
    let home_dir = tempdir().expect("home");
    let mut rt = fireclick_cli::runtime::AppRuntime::open_for_home(
        dir.path(),
        FireclickHome::from_path(home_dir.path().to_path_buf()),
    )
    .expect("open runtime");

    // Reject pass with Critical > 0.
    let err = rt
        .record_validation_run_from_json(&json!({
            "kind": "code",
            "verdict": "pass",
            "critical": 1,
            "high": 0,
            "validator_model": "claude-sonnet-5-5-high",
            "systemic_root_cause": "Consolidated policy guard in shared validator module",
            "data_check_evidence": "Executed live CLI health check returning 0 orphan rows"
        }))
        .expect_err("must reject critical > 0 on pass");
    assert!(err.to_string().contains("critical=1"));

    // Reject pass with placeholder data_check_evidence.
    let err2 = rt
        .record_validation_run_from_json(&json!({
            "kind": "code",
            "verdict": "pass",
            "critical": 0,
            "high": 0,
            "validator_model": "claude-sonnet-5-5-high",
            "systemic_root_cause": "Consolidated policy guard in shared validator module",
            "data_check_evidence": "ok"
        }))
        .expect_err("must reject placeholder data_check_evidence");
    assert!(err2.to_string().contains("data_check_evidence"));

    // Reject pass with medium > 0 and empty triaged_medium_low.
    let err3 = rt
        .record_validation_run_from_json(&json!({
            "kind": "code",
            "verdict": "pass",
            "critical": 0,
            "high": 0,
            "medium": 1,
            "validator_model": "claude-sonnet-5-5-high",
            "systemic_root_cause": "Consolidated policy guard in shared validator module",
            "data_check_evidence": "Executed live CLI health check returning 0 orphan rows"
        }))
        .expect_err("must require triaged_medium_low when medium > 0");
    assert!(err3.to_string().contains("triaged_medium_low"));

    // Clean pass with explicit medium triage succeeds and binds to current diff_sha.
    fs::write(dir.path().join("src/a.ts"), "export const a = 10;\n").expect("edit a");
    fs::write(dir.path().join("src/b.ts"), "export const b = 20;\n").expect("edit b");
    let expected_sha = compute_workspace_diff_fingerprint(dir.path()).diff_sha;

    let run = rt
        .record_validation_run_from_json(&json!({
            "kind": "code",
            "round": 2,
            "verdict": "pass",
            "critical": 0,
            "high": 0,
            "medium": 1,
            "low": 0,
            "validator_model": "claude-sonnet-5-5-high",
            "systemic_root_cause": "Extracted shared policy guard used by both createPolicy and updatePolicy",
            "data_check_evidence": "SQLite live query confirmed 0 orphan rows and HTTP 403 on malformed payload",
            "triaged_medium_low": [{
                "severity": "medium",
                "summary": "Normalize trailing whitespace on policy names",
                "disposition": "fixed",
                "reason": "Trimmed in shared normalizePolicyName helper"
            }]
        }))
        .expect("clean pass should record");
    assert_eq!(run.verdict, ValidationVerdict::Pass);
    assert_eq!(run.kind, ValidationKind::Code);
    assert_eq!(run.diff_sha, expected_sha);

    let status = rt.validation_status_json(None);
    assert_eq!(status["current_diff_passed"], json!(true));
    assert_eq!(status["needs_validation"], json!(false));

    // Any subsequent edit immediately marks prior pass stale!
    fs::write(dir.path().join("src/b.ts"), "export const b = 21;\n").expect("edit b again");
    let stale_status = rt.validation_status_json(None);
    assert_eq!(stale_status["current_diff_passed"], json!(false));
    assert_eq!(stale_status["stale_pass"], json!(true));
    assert_eq!(stale_status["needs_validation"], json!(true));

    // Research critic brief emits fc.validation_report.v1 contract.
    let brief = rt
        .run_kb_brief_with_role(
            "",
            &[],
            1200,
            false,
            false,
            Some("critic"),
            None,
            Some("research"),
        )
        .expect("research critic brief");
    assert!(brief.contains("fc.validation_report.v1"));
    assert!(brief.contains("Research & Evidence Validator Protocol"));

    // Atomic fc_batch upsert + validation + transition succeeds cleanly.
    let res = fireclick_cli::mcp::invoke_mcp_tool(
        &mut rt,
        "fc_batch",
        &json!({
            "tasks": [{
                "id": "t-guard",
                "title": "Build shared guard",
                "body": "Unify policy guards",
                "done_when": "All tests + live DB check pass",
                "kind": "build"
            }],
            "validation": {
                "task_id": "t-guard",
                "kind": "code",
                "verdict": "pass",
                "critical": 0,
                "high": 0,
                "validator_model": "claude-sonnet-5-5-high",
                "systemic_root_cause": "Unified validation guard shared across create and update",
                "data_check_evidence": "Real SQLite query returned 0 invalid policies after update"
            },
            "transitions": [{
                "id": "t-guard",
                "status": "done",
                "verified_by": "node --test — 12/12 pass + live SQLite integrity probe"
            }]
        }),
    )
    .expect("atomic validation + finish batch should succeed");
    assert_eq!(
        res["recorded_validations"].as_array().map(Vec::len),
        Some(1)
    );
    assert_eq!(res["transitioned_tasks"].as_array().map(Vec::len), Some(1));
}

#[test]
fn cli_validation_gate_blocks_unvalidated_tier1_finish_and_stop_hook_then_allows_after_pass() {
    let bin = env!("CARGO_BIN_EXE_fireclick");
    let dir = tempdir().expect("repo");
    let home = tempdir().expect("home");
    init_git_repo(dir.path());

    // Make a Tier-1 2-file edit.
    fs::write(dir.path().join("src/a.ts"), "export const a = 100;\n").expect("edit a");
    fs::write(dir.path().join("src/b.ts"), "export const b = 200;\n").expect("edit b");

    let run_mcp = |tool: &str, payload: Value| -> (bool, String) {
        let out = Command::new(bin)
            .current_dir(dir.path())
            .env("FIRECLICK_HOME", home.path())
            .env("HOME", home.path())
            .env("FIRECLICK_EXP_P15_VALIDATION_GATE", "1")
            .args(["mcp-call", tool, &payload.to_string()])
            .output()
            .expect("run fireclick mcp-call");
        let combined = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        (out.status.success(), combined)
    };

    // 1. Create Tier-1 build task and try to finish WITHOUT validation -> MUST FAIL!
    let (ok_create, out_create) = run_mcp(
        "fc_batch",
        json!({
            "task": {
                "id": "t-p15",
                "title": "Refactor guard",
                "body": "Shared guard",
                "done_when": "Tests pass",
                "kind": "build"
            }
        }),
    );
    assert!(ok_create, "create task failed: {out_create}");

    let (ok_finish_fail, out_finish_fail) = run_mcp(
        "fc_batch",
        json!({
            "transition": {
                "id": "t-p15",
                "status": "done",
                "verified_by": "node --test — 10/10 pass"
            }
        }),
    );
    assert!(
        !ok_finish_fail && out_finish_fail.contains("[fc_validation_gate]"),
        "expected [fc_validation_gate] refusal, got ok={ok_finish_fail} out={out_finish_fail}"
    );

    // 2. PostToolUse marks file edited, then Stop hook fires [fc_validation_gate] (bounded <= 2).
    let run_hook = |event_payload: Value| -> String {
        let mut child = Command::new(bin)
            .current_dir(dir.path())
            .env("FIRECLICK_HOME", home.path())
            .env("HOME", home.path())
            .env("FIRECLICK_EXP_P15_VALIDATION_GATE", "1")
            .args(["hook", "claude-code"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn hook");
        if let Some(mut stdin) = child.stdin.take() {
            stdin
                .write_all(event_payload.to_string().as_bytes())
                .expect("write stdin");
        }
        let out = child.wait_with_output().expect("wait hook");
        String::from_utf8_lossy(&out.stdout).to_string()
    };

    let _ = run_hook(json!({
        "hook_event_name": "PostToolUse",
        "session_id": "sess-p15",
        "tool_name": "Edit",
        "tool_input": { "file_path": "src/a.ts" }
    }));

    let stop1 = run_hook(json!({
        "hook_event_name": "Stop",
        "session_id": "sess-p15",
        "last_assistant_message": "All done"
    }));
    assert!(
        stop1.contains("[fc_validation_gate]") && stop1.contains("nudge 1/2"),
        "expected Stop validation gate nudge 1/2, got: {stop1}"
    );

    // 3. Record validation PASS + finish atomically -> MUST SUCCEED!
    let (ok_pass, out_pass) = run_mcp(
        "fc_batch",
        json!({
            "validation": {
                "task_id": "t-p15",
                "kind": "code",
                "verdict": "pass",
                "critical": 0,
                "high": 0,
                "validator_model": "claude-sonnet-5-5-high",
                "systemic_root_cause": "Consolidated policy guard across both write entrypoints",
                "data_check_evidence": "Live SQLite query returned 0 orphan rows and CLI probe passed"
            },
            "transition": {
                "id": "t-p15",
                "status": "done",
                "verified_by": "node --test — 10/10 pass + live SQLite probe"
            }
        }),
    );
    assert!(
        ok_pass,
        "expected atomic validation + finish to pass, got: {out_pass}"
    );

    // 4. Subsequent Stop hook now passes cleanly (diff_sha matches PASS).
    let stop2 = run_hook(json!({
        "hook_event_name": "Stop",
        "session_id": "sess-p15",
        "last_assistant_message": "Validated and complete"
    }));
    assert!(
        !stop2.contains("[fc_validation_gate]"),
        "expected clean Stop after PASS, got: {stop2}"
    );
}

#[test]
fn batched_memoized_anchor_drift_handles_head_moves_uncommitted_deletes_and_path_scoping() {
    let dir = tempdir().expect("repo");
    let home = tempdir().expect("home");
    init_git_repo(dir.path());

    let git_head = String::from_utf8_lossy(
        &Command::new("git")
            .arg("-C")
            .arg(dir.path())
            .args(["rev-parse", "HEAD"])
            .output()
            .expect("git head")
            .stdout,
    )
    .trim()
    .to_string();
    // Pure-Rust current_head_sha must match git rev-parse HEAD exactly.
    assert_eq!(
        fc_core::current_head_sha(dir.path()).as_deref(),
        Some(git_head.as_str())
    );

    let rt = fireclick_cli::runtime::AppRuntime::open_for_home(
        dir.path(),
        FireclickHome::from_path(home.path().to_path_buf()),
    )
    .expect("open runtime");

    let mut entry = fc_core::NewEntry::new(
        fc_core::ScopeRef::project(rt.config.workspace.project_id.clone()),
        fc_core::EntryKind::Fact,
        fc_core::Authority::AgentObserved,
        "Module A fact",
        "Export a=1 in src/a.ts",
    );
    entry.anchors = vec![fc_core::Anchor {
        kind: fc_core::AnchorKind::Symbol,
        path: "src/a.ts".to_string(),
        symbol: Some("a".to_string()),
        commit_sha: Some(git_head.clone()),
        drifted: false,
        drift_kind: None,
    }];
    rt.store.record_entry(entry).expect("record entry");

    // Clean repo: 0 drifted anchors.
    assert!(
        rt.store
            .mark_drifted_anchors_fast(dir.path())
            .expect("fast check")
            .is_empty()
    );

    // Path-scoped check on unrelated file returns 0 drifted without touching src/a.ts.
    assert!(
        rt.store
            .mark_drifted_anchors_for_paths(dir.path(), &["src/b.ts".to_string()])
            .expect("path scoped b")
            .is_empty()
    );

    // Uncommitted symbol deletion while HEAD is unchanged MUST still be caught immediately!
    fs::write(dir.path().join("src/a.ts"), "export const renamed_a = 1;\n").expect("rename sym");
    let sym_drifted = rt
        .store
        .mark_drifted_anchors_for_paths(dir.path(), &["src/a.ts".to_string()])
        .expect("path scoped a");
    assert_eq!(sym_drifted.len(), 1);

    // Restore symbol and commit a modification to src/a.ts -> HEAD moves -> fast check detects commit drift!
    fs::write(dir.path().join("src/a.ts"), "export const a = 42;\n").expect("modify a");
    assert!(
        Command::new("git")
            .arg("-C")
            .arg(dir.path())
            .args(["add", "src/a.ts"])
            .status()
            .expect("git add")
            .success()
    );
    assert!(
        Command::new("git")
            .arg("-C")
            .arg(dir.path())
            .args(["commit", "-q", "-m", "update a"])
            .status()
            .expect("git commit")
            .success()
    );
    let head_drifted = rt
        .store
        .mark_drifted_anchors_fast(dir.path())
        .expect("post-commit drift");
    assert_eq!(head_drifted.len(), 1);
    // Repeated check at same HEAD uses SQLite meta cache and still reports the exact drifted entry!
    let cached_drifted = rt
        .store
        .mark_drifted_anchors_fast(dir.path())
        .expect("cached drift");
    assert_eq!(cached_drifted.len(), 1);
}
