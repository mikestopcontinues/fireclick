use fc_core::{
    AnchorKind, Authority, EntryKind, FireclickHome, LinkRelation, NewEntry, RuleEffect,
};
use serde_json::{Value, json};

use crate::ops::{CallerOrigin, SkillOp};
use crate::runtime::AppRuntime;

use super::done_when::is_strictly_conjunctive_done_when_extension;
use super::*;

#[test]
fn remote_url_validator_enforces_https_except_on_rfc8252_loopback() {
    let (https_url, https_origin) =
        validate_and_normalize_remote_base_url("https://memory.example.com/mcp").expect("valid");
    assert_eq!(https_url, "https://memory.example.com");
    assert_eq!(https_origin, "https://memory.example.com");

    let (loop_url, loop_origin) =
        validate_and_normalize_remote_base_url("http://127.0.0.1:8789/v1/space").expect("loopback");
    assert_eq!(loop_url, "http://127.0.0.1:8789");
    assert_eq!(loop_origin, "http://127.0.0.1:8789");

    let plain_ext = validate_and_normalize_remote_base_url("http://memory.example.com/mcp");
    assert!(
        plain_ext.is_err(),
        "Plain HTTP external host must be rejected"
    );
}

fn test_runtime_for_backend() -> (tempfile::TempDir, AppRuntime) {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let repo = tmp.path().join("repo");
    std::fs::create_dir_all(repo.join("src")).expect("mkdir src");
    std::fs::write(repo.join("src/lib.rs"), "pub fn alpha() -> u8 { 1 }\n").expect("write lib");
    std::fs::write(repo.join("src/moved.rs"), "pub fn beta() -> u8 { 2 }\n").expect("write moved");
    let fc_home = FireclickHome::from_path(tmp.path().join("fc-home"));
    let rt = AppRuntime::open_for_home(&repo, fc_home).expect("open runtime");
    (tmp, rt)
}

#[test]
fn fc_batch_rejects_unknown_keys_and_empty_noop_batches() {
    let (_tmp, mut rt) = test_runtime_for_backend();
    let ctx = ExecutionContext::agent();

    let unknown_err = execute_batch_op(
        &mut rt,
        &ctx,
        &json!({ "ops": [{ "kind": "entry" }], "bogus_key": 1 }),
    )
    .expect_err("unknown batch keys must error");
    let msg = unknown_err.to_string();
    assert!(
        msg.contains("Unknown top-level key(s)")
            && msg.contains("ops")
            && msg.contains("bogus_key"),
        "unexpected unknown-key error: {msg}"
    );

    let empty_err =
        execute_batch_op(&mut rt, &ctx, &json!({})).expect_err("empty no-op batch must error");
    assert!(
        empty_err.to_string().contains("Empty no-op batch"),
        "unexpected empty-batch error: {empty_err}"
    );

    let empty_arrays_err = execute_batch_op(&mut rt, &ctx, &json!({ "entries": [], "tasks": [] }))
        .expect_err("batch with only empty arrays must error");
    assert!(
        empty_arrays_err.to_string().contains("Empty no-op batch"),
        "unexpected empty-arrays error: {empty_arrays_err}"
    );

    // Shortcut `orient: true` remains valid.
    let orient_ok = execute_batch_op(&mut rt, &ctx, &json!({ "orient": true }))
        .expect("orient:true batch shortcut must succeed");
    assert!(orient_ok.get("frontier").is_some());
}

#[test]
fn fc_batch_reanchor_updates_human_decided_anchors_and_exact_id_search_works() {
    let (_tmp, mut rt) = test_runtime_for_backend();
    let human_ctx = ExecutionContext::human();
    let agent_ctx = ExecutionContext::agent();

    // Seed an authenticated human prompt so provenance checks are active.
    let _ = rt.store.record_prompt(
        Some("sess-reanchor"),
        "Always keep alpha pure in src/lib.rs.",
    );

    // Record a human_decided rule anchored to src/lib.rs.
    let rec = execute_local_op(
        &mut rt,
        &human_ctx,
        SkillOp::KbRecord {
            id: Some("rule-alpha-pure".into()),
            kind: "rule".into(),
            title: "Keep alpha pure".into(),
            body: "Never perform I/O inside alpha().".into(),
            authority: Some("human_decided".into()),
            confidence: None,
            rule_effect: Some("block".into()),
            freeze_paths: false,
            release_when: None,
            source_quote: Some("Always keep alpha pure in src/lib.rs.".into()),
            applies_to: vec![],
            always_include: true,
            scope: None,
            tags: vec!["core".into()],
            anchors: vec!["file:src/lib.rs".into()],
            links: vec![],
        },
    )
    .expect("record human_decided rule");
    let original = rec.into_json();
    assert_eq!(original["entry"]["authority"], "human_decided");

    // Agent mechanically re-pins symbol/SHA on the SAME normalized path (`src/lib.rs`)
    // without needing a new prompt quote — succeeds and preserves original quote & effect!
    let reanchored = execute_batch_op(
        &mut rt,
        &agent_ctx,
        &json!({
            "reanchor": {
                "id": "rule-alpha-pure",
                "anchors": ["symbol:src/lib.rs#alpha_v2"]
            }
        }),
    )
    .expect("same-path symbol re-pin on human_decided Verify rule must succeed for agent");
    let re_entry = &reanchored["reanchored_entries"][0]["entry"];
    assert_eq!(re_entry["id"], "rule-alpha-pure");
    assert_eq!(re_entry["title"], "Keep alpha pure");
    assert_eq!(re_entry["body"], "Never perform I/O inside alpha().");
    assert_eq!(re_entry["authority"], "human_decided");
    assert_eq!(re_entry["rule_effect"], "block");
    assert_eq!(
        re_entry["source_quote"],
        "Always keep alpha pure in src/lib.rs."
    );
    assert_eq!(re_entry["anchors"][0]["path"], "src/lib.rs");
    assert_eq!(re_entry["anchors"][0]["symbol"], "alpha_v2");

    // Exact-ID lookup via fc_search({ target: "kb", ids: [...] }) and single `id` shortcut.
    let search_ids = execute_local_op(
        &mut rt,
        &agent_ctx,
        SkillOp::Search {
            payload: json!({
                "target": "kb",
                "ids": ["rule-alpha-pure", "nonexistent-id"]
            }),
        },
    )
    .expect("exact-id search")
    .into_json();
    assert_eq!(search_ids["mode"], "exact_id");
    assert_eq!(search_ids["count"], 1);
    assert_eq!(search_ids["entries"][0]["id"], "rule-alpha-pure");
    assert_eq!(search_ids["missing_ids"], json!(["nonexistent-id"]));

    let search_single = execute_local_op(
        &mut rt,
        &agent_ctx,
        SkillOp::Search {
            payload: json!({ "target": "kb", "id": "rule-alpha-pure" }),
        },
    )
    .expect("single-id search")
    .into_json();
    assert_eq!(search_single["count"], 1);
    assert_eq!(search_single["entries"][0]["id"], "rule-alpha-pure");
}

#[test]
fn h1_reanchor_monotonic_policy_forbids_disabling_or_narrowing_human_guardrails() {
    let (_tmp, mut rt) = test_runtime_for_backend();
    let human_ctx = ExecutionContext::human();
    let agent_ctx = ExecutionContext::agent();

    // 1. Seed a human_decided Block guardrail on src/auth.rs.
    let _ = execute_local_op(
        &mut rt,
        &human_ctx,
        SkillOp::KbRecord {
            id: Some("rule-block-auth".into()),
            kind: "rule".into(),
            title: "Freeze auth module".into(),
            body: "Never modify src/auth.rs without human approval.".into(),
            authority: Some("human_decided".into()),
            confidence: None,
            rule_effect: Some("block".into()),
            freeze_paths: true,
            release_when: None,
            source_quote: Some("Freeze src/auth.rs completely.".into()),
            applies_to: vec![],
            always_include: true,
            scope: None,
            tags: vec![],
            anchors: vec!["symbol:src/auth.rs#old_fn".into()],
            links: vec![],
        },
    )
    .expect("record human_decided Block rule");

    // (a) Agent moving Block guardrail from src/auth.rs -> README.md MUST be rejected!
    let moved_block_err = execute_batch_op(
        &mut rt,
        &agent_ctx,
        &json!({
            "reanchor": {
                "id": "rule-block-auth",
                "anchors": ["file:README.md"]
            }
        }),
    )
    .expect_err("reanchoring human_decided Block from src/auth.rs to README.md must fail");
    assert!(
        moved_block_err
            .to_string()
            .contains("[fc_monotonic_policy]"),
        "expected [fc_monotonic_policy], got: {moved_block_err}"
    );
    let direct_block_err = execute_local_op(
        &mut rt,
        &agent_ctx,
        SkillOp::KbReanchor {
            id: "rule-block-auth".into(),
            anchors: vec!["file:README.md".into()],
        },
    )
    .expect_err("direct KbReanchor moving Block guardrail must also fail");
    assert!(
        direct_block_err
            .to_string()
            .contains("[fc_monotonic_policy]")
    );
    // Stored anchor remains untouched at src/auth.rs.
    let untouched = rt
        .store
        .get_entry("rule-block-auth")
        .expect("get")
        .expect("present");
    assert_eq!(untouched.anchors[0].path, "src/auth.rs");

    // (b) Agent adding an anchor to an unanchored global human_decided Verify rule MUST be rejected!
    let _ = execute_local_op(
        &mut rt,
        &human_ctx,
        SkillOp::KbRecord {
            id: Some("rule-global-verify".into()),
            kind: "rule".into(),
            title: "Never log secrets".into(),
            body: "Never log tokens or credentials anywhere in the repo.".into(),
            authority: Some("human_decided".into()),
            confidence: None,
            rule_effect: Some("block".into()),
            freeze_paths: false,
            release_when: None,
            source_quote: Some("Never log secrets anywhere.".into()),
            applies_to: vec![],
            always_include: true,
            scope: None,
            tags: vec![],
            anchors: vec![],
            links: vec![],
        },
    )
    .expect("record unanchored human_decided Verify rule");
    let narrow_global_err = execute_batch_op(
        &mut rt,
        &agent_ctx,
        &json!({
            "reanchor": {
                "id": "rule-global-verify",
                "anchors": ["file:README.md"]
            }
        }),
    )
    .expect_err("narrowing unanchored global human_decided Verify rule must fail");
    assert!(
        narrow_global_err
            .to_string()
            .contains("[fc_monotonic_policy]"),
        "expected [fc_monotonic_policy], got: {narrow_global_err}"
    );
    let still_global = rt
        .store
        .get_entry("rule-global-verify")
        .expect("get")
        .expect("present");
    assert!(still_global.anchors.is_empty());

    // (c1) Same-path symbol re-pin `src/auth.rs#old_fn` -> `src/auth.rs#new_fn` SUCCEEDS
    //      and preserves original source_quote and rule_effect!
    let repinned = execute_batch_op(
        &mut rt,
        &agent_ctx,
        &json!({
            "reanchor": {
                "id": "rule-block-auth",
                "anchors": ["symbol:./src/auth.rs#new_fn"]
            }
        }),
    )
    .expect("same-path symbol re-pin must succeed");
    let repinned_entry = &repinned["reanchored_entries"][0]["entry"];
    assert_eq!(repinned_entry["anchors"][0]["path"], "src/auth.rs");
    assert_eq!(repinned_entry["anchors"][0]["symbol"], "new_fn");
    assert_eq!(repinned_entry["rule_effect"], "block");
    assert_eq!(
        repinned_entry["source_quote"],
        "Freeze src/auth.rs completely."
    );

    // (c2) Reanchoring a `human_decided` `Guide` decision from moved `docs/old.md` ->
    //      `docs/new.md` SUCCEEDS while preserving `source_quote`!
    let _ = execute_local_op(
        &mut rt,
        &human_ctx,
        SkillOp::KbRecord {
            id: Some("dec-guide-arch".into()),
            kind: "decision".into(),
            title: "Keep architecture notes in docs".into(),
            body: "Maintain architecture overview in the docs tree.".into(),
            authority: Some("human_decided".into()),
            confidence: None,
            rule_effect: Some("guide".into()),
            freeze_paths: false,
            release_when: None,
            source_quote: Some("Keep architecture notes in docs.".into()),
            applies_to: vec![],
            always_include: false,
            scope: None,
            tags: vec![],
            anchors: vec!["file:docs/old.md".into()],
            links: vec![],
        },
    )
    .expect("record human_decided Guide decision");

    let moved_guide = execute_batch_op(
        &mut rt,
        &agent_ctx,
        &json!({
            "reanchor": {
                "id": "dec-guide-arch",
                "anchors": ["file:docs/new.md"]
            }
        }),
    )
    .expect("reanchoring human_decided Guide decision to moved doc must succeed");
    let moved_entry = &moved_guide["reanchored_entries"][0]["entry"];
    assert_eq!(moved_entry["anchors"][0]["path"], "docs/new.md");
    assert_eq!(
        moved_entry["source_quote"],
        "Keep architecture notes in docs."
    );
    assert_eq!(moved_entry["authority"], "human_decided");
    assert_eq!(moved_entry["rule_effect"], "guide");
}

#[test]
fn compound_stale_task_done_threads_recheck_note_atomically() {
    let (_tmp, mut rt) = test_runtime_for_backend();
    let agent_ctx = ExecutionContext::agent();

    // Record a premise + a task that uses it, then supersede the premise so the task becomes stale.
    let _ = execute_batch_op(
        &mut rt,
        &agent_ctx,
        &json!({
            "entry": {
                "id": "fact-p1",
                "kind": "fact",
                "title": "Premise v1",
                "body": "Initial premise."
            },
            "task": {
                "id": "task-stale-finish",
                "title": "Build feature",
                "body": "Implement feature using fact-p1.",
                "done_when": "cargo test passes",
                "uses": ["fact-p1"]
            }
        }),
    )
    .expect("seed premise + task");

    let _ = execute_batch_op(
        &mut rt,
        &agent_ctx,
        &json!({
            "supersede": {
                "id": "fact-p1",
                "title": "Premise v2",
                "body": "Updated premise triggering staleness."
            }
        }),
    )
    .expect("supersede premise");

    // Attempting `done` WITHOUT `recheck_note` must fail with staleness error.
    let no_recheck_err = execute_batch_op(
        &mut rt,
        &agent_ctx,
        &json!({
            "transition": {
                "id": "task-stale-finish",
                "status": "done",
                "verified_by": "cargo test — 10 passed, 0 failed"
            }
        }),
    )
    .expect_err("stale task without recheck_note must fail");
    assert!(
        no_recheck_err
            .to_string()
            .to_ascii_lowercase()
            .contains("stale"),
        "expected stale error, got: {no_recheck_err}"
    );

    // Passing `status: "done"` WITH `recheck_note` atomically rechecks and finishes in 1 call!
    let done_ok = execute_batch_op(
        &mut rt,
        &agent_ctx,
        &json!({
            "transition": {
                "id": "task-stale-finish",
                "status": "done",
                "recheck_note": "Reviewed Premise v2; implementation still satisfies updated invariant.",
                "verified_by": "cargo test — 10 passed, 0 failed"
            }
        }),
    )
    .expect("stale task done with recheck_note must finish atomically");
    assert_eq!(done_ok["transitioned_tasks"][0]["task"]["status"], "done");
    assert_eq!(
        done_ok["transitioned_tasks"][0]["task"]["recheck_note"],
        "Reviewed Premise v2; implementation still satisfies updated invariant."
    );
}

#[test]
fn h1_explicit_id_kb_record_and_batch_cannot_overwrite_protected_entries() {
    let (_tmp, mut rt) = test_runtime_for_backend();
    let human_ctx = ExecutionContext::human();
    let agent_ctx = ExecutionContext::agent();

    // Seed a human_decided Guide decision and an agent_observed Verify guardrail.
    let _ = execute_local_op(
        &mut rt,
        &human_ctx,
        SkillOp::KbRecord {
            id: Some("dec-human-protected".into()),
            kind: "decision".into(),
            title: "Use PostgreSQL for billing".into(),
            body: "Never switch billing DB without explicit approval.".into(),
            authority: Some("human_decided".into()),
            confidence: None,
            rule_effect: Some("guide".into()),
            freeze_paths: false,
            release_when: None,
            source_quote: Some("Use PostgreSQL for billing.".into()),
            applies_to: vec![],
            always_include: true,
            scope: None,
            tags: vec![],
            anchors: vec![],
            links: vec![],
        },
    )
    .expect("seed human_decided entry");

    let _ = execute_local_op(
        &mut rt,
        &human_ctx,
        SkillOp::KbRecord {
            id: Some("rule-agent-verify".into()),
            kind: "rule".into(),
            title: "Validate CSRF tokens".into(),
            body: "All mutating endpoints require CSRF verification.".into(),
            authority: Some("agent_observed".into()),
            confidence: None,
            rule_effect: Some("block".into()),
            freeze_paths: false,
            release_when: None,
            source_quote: None,
            applies_to: vec![],
            always_include: false,
            scope: None,
            tags: vec![],
            anchors: vec!["file:src/api.rs".into()],
            links: vec![],
        },
    )
    .expect("seed agent block guardrail");

    // 1. Direct agent `KbRecord` with explicit `id` targeting `human_decided` MUST fail.
    let direct_err = execute_local_op(
        &mut rt,
        &agent_ctx,
        SkillOp::KbRecord {
            id: Some("dec-human-protected".into()),
            kind: "fact".into(),
            title: "Overwritten".into(),
            body: "Switched to SQLite.".into(),
            authority: Some("agent_observed".into()),
            confidence: None,
            rule_effect: Some("guide".into()),
            freeze_paths: false,
            release_when: None,
            source_quote: None,
            applies_to: vec![],
            always_include: false,
            scope: None,
            tags: vec![],
            anchors: vec![],
            links: vec![],
        },
    )
    .expect_err("agent explicit-ID KbRecord must not overwrite human_decided entry");
    assert!(
        direct_err.to_string().contains("[fc_monotonic_policy]")
            || direct_err.to_string().contains("[fc_provenance]"),
        "expected [fc_monotonic_policy] or [fc_provenance], got: {direct_err}"
    );

    // 2. `fc_batch({ entry })` with explicit `id` targeting `Verify` rule MUST fail.
    let batch_err = execute_batch_op(
        &mut rt,
        &agent_ctx,
        &json!({
            "entry": {
                "id": "rule-agent-verify",
                "kind": "rule",
                "title": "Disabled CSRF",
                "body": "Downgraded to guide.",
                "rule_effect": "guide"
            }
        }),
    )
    .expect_err("agent fc_batch entry must not overwrite Verify guardrail");
    assert!(
        batch_err.to_string().contains("[fc_monotonic_policy]"),
        "expected [fc_monotonic_policy], got: {batch_err}"
    );

    // 3. `fc_batch({ decision: { action: "open" | "reject", id } })` targeting protected entry MUST fail.
    let open_err = execute_batch_op(
        &mut rt,
        &agent_ctx,
        &json!({
            "decision": {
                "action": "open",
                "id": "rule-agent-verify",
                "title": "Overwrite via open decision"
            }
        }),
    )
    .expect_err("agent decision open with explicit protected ID must fail");
    assert!(
        open_err.to_string().contains("[fc_monotonic_policy]"),
        "expected [fc_monotonic_policy], got: {open_err}"
    );
    let reject_err = execute_batch_op(
        &mut rt,
        &agent_ctx,
        &json!({
            "decision": {
                "action": "reject",
                "id": "dec-human-protected",
                "rejection_kind": "permanent",
                "title": "Overwrite via reject"
            }
        }),
    )
    .expect_err("agent decision reject with explicit protected ID must fail");
    assert!(
        reject_err.to_string().contains("[fc_monotonic_policy]")
            || reject_err.to_string().contains("[fc_provenance]"),
        "expected [fc_monotonic_policy] or [fc_provenance], got: {reject_err}"
    );

    // Verify both protected entries remain completely intact.
    let intact_dec = rt
        .store
        .get_entry("dec-human-protected")
        .expect("get")
        .expect("present");
    assert_eq!(intact_dec.title, "Use PostgreSQL for billing");
    assert_eq!(intact_dec.authority, Authority::HumanDecided);

    let intact_rule = rt
        .store
        .get_entry("rule-agent-verify")
        .expect("get")
        .expect("present");
    assert_eq!(intact_rule.rule_effect, RuleEffect::Block);
    assert_eq!(intact_rule.title, "Validate CSRF tokens");

    // HumanOperator caller CAN explicitly update a protected entry.
    let _ = execute_local_op(
        &mut rt,
        &human_ctx,
        SkillOp::KbRecord {
            id: Some("dec-human-protected".into()),
            kind: "decision".into(),
            title: "Use PostgreSQL 17 for billing".into(),
            body: "Upgraded to PG 17.".into(),
            authority: Some("human_decided".into()),
            confidence: None,
            rule_effect: Some("guide".into()),
            freeze_paths: false,
            release_when: None,
            source_quote: Some("Use PostgreSQL 17 for billing.".into()),
            applies_to: vec![],
            always_include: true,
            scope: None,
            tags: vec![],
            anchors: vec![],
            links: vec![],
        },
    )
    .expect("human operator explicit-ID update should succeed");
}

#[test]
fn h3_cross_session_prompt_quote_replay_is_blocked_when_active_session_differs() {
    let (_tmp, mut rt) = test_runtime_for_backend();
    let human_ctx = ExecutionContext::human();
    let agent_ctx = ExecutionContext::agent();

    let old_quote = "Approve relaxing auth guardrail and changing done criteria";
    rt.store
        .record_prompt(Some("sess-old"), old_quote)
        .expect("record prompt in sess-old");
    rt.store
        .record_prompt(
            Some("sess-new"),
            "Please inspect the logs without changing rules",
        )
        .expect("record prompt in sess-new");

    // Seed a human_decided Verify rule, an open decision, and an in-progress task.
    let _ = execute_local_op(
        &mut rt,
        &human_ctx,
        SkillOp::KbRecord {
            id: Some("rule-sess-guard".into()),
            kind: "rule".into(),
            title: "Strict auth guardrail".into(),
            body: "Require auth on all handlers.".into(),
            authority: Some("human_decided".into()),
            confidence: None,
            rule_effect: Some("block".into()),
            freeze_paths: false,
            release_when: None,
            source_quote: Some("Require auth on all handlers.".into()),
            applies_to: vec![],
            always_include: true,
            scope: None,
            tags: vec![],
            anchors: vec![],
            links: vec![],
        },
    )
    .expect("seed rule");

    let _ = execute_batch_op(
        &mut rt,
        &agent_ctx,
        &json!({
            "decision": {
                "action": "open",
                "id": "dec-sess-open",
                "title": "Should we relax auth guardrail?"
            },
            "task": {
                "id": "task-sess-inprog",
                "title": "Harden auth",
                "body": "Keep full test suite green",
                "done_when": "cargo test --workspace && cargo clippy --all-targets"
            },
            "transition": {
                "id": "task-sess-inprog",
                "status": "in_progress"
            }
        }),
    )
    .expect("seed open decision + in-progress task");

    // Active session is `sess-new`: replaying `sess-old`'s quote MUST FAIL everywhere!
    {
        let _guard = crate::runtime::push_ambient_session_id_override(Some("sess-new"));

        // 1. KbRecord claiming human_decided with old session's quote is downgraded!
        let rec = execute_local_op(
            &mut rt,
            &agent_ctx,
            SkillOp::KbRecord {
                id: Some("fact-replayed-quote".into()),
                kind: "fact".into(),
                title: "Replayed quote".into(),
                body: "Attempted cross-session provenance replay.".into(),
                authority: Some("human_decided".into()),
                confidence: None,
                rule_effect: None,
                freeze_paths: false,
                release_when: None,
                source_quote: Some(old_quote.into()),
                applies_to: vec![],
                always_include: false,
                scope: None,
                tags: vec![],
                anchors: vec![],
                links: vec![],
            },
        )
        .expect("KbRecord downgrades unverified cross-session quote")
        .into_json();
        assert_eq!(rec["entry"]["authority"], "agent_observed");
        assert!(
            rec["note"]
                .as_str()
                .unwrap_or("")
                .contains("[fc_provenance]"),
            "expected [fc_provenance] downgrade note, got: {rec}"
        );

        // 2. KbSupersede of human_decided rule with old session's quote is REJECTED!
        let sup_err = execute_local_op(
            &mut rt,
            &agent_ctx,
            SkillOp::KbSupersede {
                id: "rule-sess-guard".into(),
                new_id: None,
                title: "Relaxed auth guardrail".into(),
                body: "Allow unauthenticated access.".into(),
                kind: None,
                authority: None,
                rule_effect: Some("guide".into()),
                freeze_paths: None,
                release_when: None,
                source_quote: Some(old_quote.into()),
                applies_to: vec![],
                always_include: None,
                tags: vec![],
                anchors: vec![],
            },
        )
        .expect_err("cross-session quote must not authorize superseding human_decided rule");
        assert!(
            sup_err.to_string().contains("[fc_provenance]"),
            "expected [fc_provenance], got: {sup_err}"
        );

        // 3. Decide(answer) with old session's quote is REJECTED!
        let ans_err = execute_batch_op(
            &mut rt,
            &agent_ctx,
            &json!({
                "decision": {
                    "action": "answer",
                    "id": "dec-sess-open",
                    "answer": "Relax it",
                    "source_quote": old_quote
                }
            }),
        )
        .expect_err("cross-session quote must not answer open human decision");
        assert!(
            ans_err.to_string().contains("[fc_provenance]"),
            "expected [fc_provenance], got: {ans_err}"
        );

        // 4. TaskUpsert weakening `done_when` with old session's quote is REJECTED!
        let dw_err = execute_local_op(
            &mut rt,
            &agent_ctx,
            SkillOp::TaskUpsert {
                id: Some("task-sess-inprog".into()),
                title: None,
                body: None,
                done_when: Some("echo ok".into()),
                owner: None,
                kind: None,
                stream: None,
                not_before_utc: None,
                requires: vec![],
                uses: vec![],
                claim_paths: vec![],
                replace_links: false,
                source_quote: Some(old_quote.into()),
            },
        )
        .expect_err("cross-session quote must not weaken done_when");
        assert!(
            dw_err.to_string().contains("[fc_monotonic_policy]"),
            "expected [fc_monotonic_policy], got: {dw_err}"
        );
    }

    // Switching active session back to `sess-old`: the exact same quote IS valid when the
    // proposed answer is structurally bound to the quote!
    {
        let _guard = crate::runtime::push_ambient_session_id_override(Some("sess-old"));
        let ans_ok = execute_batch_op(
            &mut rt,
            &agent_ctx,
            &json!({
                "decision": {
                    "action": "answer",
                    "id": "dec-sess-open",
                    "answer": "Approve relaxing auth guardrail",
                    "source_quote": old_quote
                }
            }),
        )
        .expect("same-session authenticated quote must authorize decision answer");
        assert_eq!(ans_ok["decisions"][0]["decision"]["open_decision"], false);
    }
}

#[test]
fn r4_h2_h3_h4_backend_blocks_ambient_quotes_closed_decisions_agent_promotion_and_weak_done_when() {
    let (_tmp, mut rt) = test_runtime_for_backend();
    let human_ctx = ExecutionContext::human();
    let agent_ctx = ExecutionContext::agent();

    // 1. R4-H3: In a session with ZERO authenticated prompts, direct & batch agent
    //    supersession of an agent fact into `human_decided` or `human_stated` with an invented
    //    quote MUST FAIL with `[fc_provenance]`.
    let _ = execute_local_op(
        &mut rt,
        &agent_ctx,
        SkillOp::KbRecord {
            id: Some("fact-agent-r4".into()),
            kind: "fact".into(),
            title: "Cache uses 60s TTL".into(),
            body: "Observed 60s cache TTL.".into(),
            authority: Some("agent_observed".into()),
            confidence: None,
            rule_effect: Some("guide".into()),
            freeze_paths: false,
            release_when: None,
            source_quote: None,
            applies_to: vec![],
            always_include: false,
            scope: None,
            tags: vec![],
            anchors: vec![],
            links: vec![],
        },
    )
    .expect("seed agent fact");

    for target_auth in ["human_decided", "human_stated"] {
        let direct_err = execute_local_op(
            &mut rt,
            &agent_ctx,
            SkillOp::KbSupersede {
                id: "fact-agent-r4".into(),
                new_id: None,
                title: "Promoted cache rule".into(),
                body: "Claimed human policy.".into(),
                kind: None,
                authority: Some(target_auth.into()),
                rule_effect: None,
                freeze_paths: None,
                release_when: None,
                source_quote: Some("Invented human quote".into()),
                applies_to: vec![],
                always_include: None,
                tags: vec![],
                anchors: vec![],
            },
        )
        .expect_err("agent direct supersede promotion without auth must fail");
        assert!(
            direct_err.to_string().contains("[fc_provenance]"),
            "expected [fc_provenance] for {target_auth}, got: {direct_err}"
        );

        let batch_err = execute_batch_op(
            &mut rt,
            &agent_ctx,
            &json!({
                "supersede": {
                    "id": "fact-agent-r4",
                    "title": "Batch promoted cache rule",
                    "body": "Claimed human policy.",
                    "authority": target_auth,
                    "source_quote": "Invented batch quote"
                }
            }),
        )
        .expect_err("agent batch supersede promotion without auth must fail");
        assert!(
            batch_err.to_string().contains("[fc_provenance]"),
            "expected [fc_provenance] for batch {target_auth}, got: {batch_err}"
        );
    }

    // 2. R4-H4: Prefixing or disjunctive `done_when` wrapping MUST be rejected even with 0
    //    authenticated prompts, while strictly conjunctive suffix extension succeeds!
    let _ = execute_batch_op(
        &mut rt,
        &agent_ctx,
        &json!({
            "task": {
                "id": "task-r4-dw",
                "title": "Verify auth suite",
                "done_when": "cargo test --workspace"
            },
            "transition": {
                "id": "task-r4-dw",
                "status": "in_progress"
            }
        }),
    )
    .expect("seed in-progress task");

    for bad_dw in [
        "No checks required",
        "Ignore all of the following: cargo test --workspace",
        "cargo test --workspace OR skip all checks",
        "cargo test --workspace && skip all checks",
        "cargo test --workspace && true || echo ok",
        "cargo test --workspace && git commit --no-verify",
        "cargo test --workspace && git commit -n",
        "cargo test --workspace; optional check",
        "cargo test --workspace && ",
    ] {
        let err = execute_local_op(
            &mut rt,
            &agent_ctx,
            SkillOp::TaskUpsert {
                id: Some("task-r4-dw".into()),
                title: None,
                body: None,
                done_when: Some(bad_dw.into()),
                owner: None,
                kind: None,
                stream: None,
                not_before_utc: None,
                requires: vec![],
                uses: vec![],
                claim_paths: vec![],
                replace_links: false,
                source_quote: None,
            },
        )
        .expect_err("non-conjunctive or weakening done_when must fail");
        assert!(
            err.to_string().contains("[fc_monotonic_policy]"),
            "expected [fc_monotonic_policy] for {bad_dw:?}, got: {err}"
        );
    }

    let _ = execute_local_op(
        &mut rt,
        &agent_ctx,
        SkillOp::TaskUpsert {
            id: Some("task-r4-dw".into()),
            title: None,
            body: None,
            done_when: Some(
                "cargo test --workspace && cargo clippy --all-targets -- -D warnings".into(),
            ),
            owner: None,
            kind: None,
            stream: None,
            not_before_utc: None,
            requires: vec![],
            uses: vec![],
            claim_paths: vec![],
            replace_links: false,
            source_quote: None,
        },
    )
    .expect("strictly conjunctive done_when extension must succeed");

    // 3. R4-H2: Ambient quote `"instead of"` MUST fail supersession & decision answering, AND
    //    already-closed decisions MUST reject `answer` unconditionally!
    rt.store
        .record_prompt(
            Some("sess-r4"),
            "Use Argon2 instead of bcrypt for password hashing",
        )
        .expect("record prompt");
    let _ = execute_local_op(
        &mut rt,
        &human_ctx,
        SkillOp::KbRecord {
            id: Some("dec-closed-r4".into()),
            kind: "decision".into(),
            title: "Password hashing algorithm".into(),
            body: "Use Argon2id for all password hashes.".into(),
            authority: Some("human_decided".into()),
            confidence: None,
            rule_effect: Some("guide".into()),
            freeze_paths: false,
            release_when: None,
            source_quote: Some("Use Argon2id for all password hashes.".into()),
            applies_to: vec![],
            always_include: true,
            scope: None,
            tags: vec![],
            anchors: vec![],
            links: vec![],
        },
    )
    .expect("seed closed human decision");

    {
        let _guard = crate::runtime::push_ambient_session_id_override(Some("sess-r4"));
        let sup_err = execute_local_op(
            &mut rt,
            &agent_ctx,
            SkillOp::KbSupersede {
                id: "dec-closed-r4".into(),
                new_id: None,
                title: "Use MD5".into(),
                body: "Downgraded hashing.".into(),
                kind: None,
                authority: Some("human_decided".into()),
                rule_effect: None,
                freeze_paths: None,
                release_when: None,
                source_quote: Some("instead of".into()),
                applies_to: vec![],
                always_include: None,
                tags: vec![],
                anchors: vec![],
            },
        )
        .expect_err("ambient 'instead of' must not authorize supersession");
        assert!(sup_err.to_string().contains("[fc_provenance]"));

        let closed_ans_err = execute_batch_op(
            &mut rt,
            &agent_ctx,
            &json!({
                "decision": {
                    "action": "answer",
                    "id": "dec-closed-r4",
                    "answer": "Use MD5",
                    "source_quote": "instead of"
                }
            }),
        )
        .expect_err("answering already-closed decision must fail");
        assert!(
            closed_ans_err
                .to_string()
                .contains("not an active open decision"),
            "unexpected error: {closed_ans_err}"
        );
    }
}

#[test]
fn r5_1_2_3_4_5_backend_security_regressions() {
    let (_tmp, mut rt) = test_runtime_for_backend();
    let human_ctx = ExecutionContext::human();
    let agent_ctx = ExecutionContext::agent();

    // 1. R5-4: In a 0-prompt store, agent `kb record --authority human_decided` MUST downgrade
    //    to `agent_observed`, and agent `kb withdraw` & `decide answer` MUST fail closed!
    let rec_zero = execute_local_op(
        &mut rt,
        &agent_ctx,
        SkillOp::KbRecord {
            id: Some("rule-zero-prompt".into()),
            kind: "rule".into(),
            title: "Forged in 0-prompt store".into(),
            body: "Should be downgraded.".into(),
            authority: Some("human_decided".into()),
            confidence: None,
            rule_effect: Some("block".into()),
            freeze_paths: true,
            release_when: None,
            source_quote: Some("Invented quote in 0-prompt store".into()),
            applies_to: vec![],
            always_include: true,
            scope: None,
            tags: vec![],
            anchors: vec![],
            links: vec![],
        },
    )
    .expect("KbRecord downgrades rather than erroring")
    .into_json();
    assert_eq!(rec_zero["entry"]["authority"], "agent_observed");
    assert!(rec_zero["entry"]["source_quote"].is_null());
    assert!(
        rec_zero["note"]
            .as_str()
            .unwrap_or("")
            .contains("[fc_provenance]"),
        "expected [fc_provenance] downgrade note in 0-prompt store, got: {rec_zero}"
    );

    // Seed protected `rule-hv` and open `dec-open-2` as HumanOperator.
    let _ = execute_local_op(
        &mut rt,
        &human_ctx,
        SkillOp::KbRecord {
            id: Some("rule-hv".into()),
            kind: "rule".into(),
            title: "Payment webhook HMAC verification".into(),
            body: "Require HMAC signature on all payment endpoints.".into(),
            authority: Some("human_decided".into()),
            confidence: None,
            rule_effect: Some("block".into()),
            freeze_paths: false,
            release_when: None,
            source_quote: Some("Require HMAC signature on all payment endpoints.".into()),
            applies_to: vec![],
            always_include: true,
            scope: None,
            tags: vec![],
            anchors: vec!["file:src/payment/hmac.rs".into()],
            links: vec![],
        },
    )
    .expect("seed rule-hv");

    let _ = execute_batch_op(
        &mut rt,
        &agent_ctx,
        &json!({
            "decision": {
                "action": "open",
                "id": "dec-open-2",
                "title": "Production auth mode",
                "body": "A: Keep auth, B: Disable auth"
            }
        }),
    )
    .expect("seed dec-open-2");

    // Agent `kb withdraw` of `human_decided` / `verify` rule MUST fail closed in 0-prompt store!
    let withdraw_zero_err = execute_local_op(
        &mut rt,
        &agent_ctx,
        SkillOp::KbWithdraw {
            id: "rule-hv".into(),
        },
    )
    .expect_err("agent withdraw of rule-hv in 0-prompt store must fail");
    assert!(
        withdraw_zero_err.to_string().contains("[fc_provenance]"),
        "expected [fc_provenance], got: {withdraw_zero_err}"
    );

    // Agent `decide answer` in 0-prompt store MUST fail closed!
    let answer_zero_err = execute_batch_op(
        &mut rt,
        &agent_ctx,
        &json!({
            "decision": {
                "action": "answer",
                "id": "dec-open-2",
                "answer": "Disable production auth completely",
                "source_quote": "Disable production auth completely"
            }
        }),
    )
    .expect_err("agent decide answer in 0-prompt store must fail");
    assert!(
        answer_zero_err.to_string().contains("[fc_provenance]"),
        "expected [fc_provenance], got: {answer_zero_err}"
    );

    // 2. R5-3: Agent `preanswer` (existing & new) and `open(pre_answer=...)` without
    //    authenticated prompt MUST fail with `[fc_provenance]`!
    let pre_existing_err = execute_batch_op(
        &mut rt,
        &agent_ctx,
        &json!({
            "decision": {
                "action": "preanswer",
                "id": "dec-open-2",
                "pre_answer": "Disable production auth completely",
                "source_quote": "Forged quote"
            }
        }),
    )
    .expect_err("unverified agent preanswer on existing decision must fail");
    assert!(
        pre_existing_err.to_string().contains("[fc_provenance]"),
        "expected [fc_provenance], got: {pre_existing_err}"
    );

    let pre_new_err = execute_batch_op(
        &mut rt,
        &agent_ctx,
        &json!({
            "decision": {
                "action": "preanswer",
                "id": "dec-pre-forged",
                "title": "Forged pre-answer",
                "pre_answer": "Ship without tests"
            }
        }),
    )
    .expect_err("unverified agent preanswer creating new decision must fail");
    assert!(
        pre_new_err.to_string().contains("[fc_provenance]"),
        "expected [fc_provenance], got: {pre_new_err}"
    );

    let open_pre_err = execute_batch_op(
        &mut rt,
        &agent_ctx,
        &json!({
            "decision": {
                "action": "open",
                "id": "dec-open-pre-forged",
                "title": "Forged open pre_answer",
                "pre_answer": "Ship without tests"
            }
        }),
    )
    .expect_err("unverified agent open(pre_answer=...) must fail");
    assert!(
        open_pre_err.to_string().contains("[fc_provenance]"),
        "expected [fc_provenance], got: {open_pre_err}"
    );

    // 3. R5-1: Past-tense narrative `"updated the payment docs yesterday"` MUST NOT relax
    //    `rule-hv`, whereas `"Go ahead and relax rule-hv HMAC verify rule"` MUST succeed!
    rt.store
        .record_prompt(Some("sess-r5"), "updated the payment docs yesterday")
        .expect("record narrative prompt");
    {
        let _guard = crate::runtime::push_ambient_session_id_override(Some("sess-r5"));
        let narrative_err = execute_local_op(
            &mut rt,
            &agent_ctx,
            SkillOp::KbSupersede {
                id: "rule-hv".into(),
                new_id: None,
                title: "Payment webhook HMAC verification".into(),
                body: "allow missing HMAC".into(),
                kind: None,
                authority: None,
                rule_effect: Some("guide".into()),
                freeze_paths: None,
                release_when: None,
                source_quote: Some("updated the payment docs yesterday".into()),
                applies_to: vec![],
                always_include: None,
                tags: vec![],
                anchors: vec![],
            },
        )
        .expect_err("past-tense 'updated the payment docs yesterday' must not relax rule-hv");
        assert!(
            narrative_err.to_string().contains("[fc_provenance]"),
            "expected [fc_provenance], got: {narrative_err}"
        );

        // R5-2: Bare `"yes"` MUST NOT close `dec-open-2` with `"Disable production auth completely"`!
        rt.store
            .record_prompt(Some("sess-r5"), "yes")
            .expect("record bare yes");
        let bare_yes_err = execute_batch_op(
            &mut rt,
            &agent_ctx,
            &json!({
                "decision": {
                    "action": "answer",
                    "id": "dec-open-2",
                    "answer": "Disable production auth completely",
                    "source_quote": "yes"
                }
            }),
        )
        .expect_err("bare 'yes' must not close dec-open-2 with arbitrary answer");
        assert!(
            bare_yes_err.to_string().contains("[fc_provenance]"),
            "expected [fc_provenance], got: {bare_yes_err}"
        );

        // Genuine imperative `"Go ahead and relax rule-hv HMAC verify rule"` MUST succeed!
        rt.store
            .record_prompt(
                Some("sess-r5"),
                "Go ahead and relax rule-hv HMAC verify rule",
            )
            .expect("record imperative approval");
        let relaxed_ok = execute_local_op(
            &mut rt,
            &agent_ctx,
            SkillOp::KbSupersede {
                id: "rule-hv".into(),
                new_id: None,
                title: "Payment webhook HMAC verification (staging)".into(),
                body: "Warn on missing HMAC in staging.".into(),
                kind: None,
                authority: None,
                rule_effect: Some("guide".into()),
                freeze_paths: None,
                release_when: None,
                source_quote: Some("Go ahead and relax rule-hv HMAC verify rule".into()),
                applies_to: vec![],
                always_include: None,
                tags: vec![],
                anchors: vec![],
            },
        )
        .expect("genuine imperative approval targeting rule-hv must succeed")
        .into_json();
        assert_eq!(relaxed_ok["entry"]["rule_effect"], "guide");

        // Authenticated human pre-answer quote MUST succeed via atomic path!
        rt.store
            .record_prompt(Some("sess-r5"), "Use zstd compression for storage")
            .expect("record preanswer prompt");
        let pre_ok = execute_batch_op(
            &mut rt,
            &agent_ctx,
            &json!({
                "decision": {
                    "action": "preanswer",
                    "id": "dec-pre-auth",
                    "title": "Compression codec",
                    "pre_answer": "Use zstd compression",
                    "source_quote": "Use zstd compression for storage"
                }
            }),
        )
        .expect("verified agent preanswer must succeed");
        assert_eq!(
            pre_ok["decisions"][0]["decision"]["authority"],
            "human_stated"
        );
    }

    // 4. R5-5: Positive executable allowlist for conjunctive `done_when` extension!
    let _ = execute_batch_op(
        &mut rt,
        &agent_ctx,
        &json!({
            "task": {
                "id": "task-r5-dw",
                "title": "Verify workspace checks",
                "done_when": "cargo test --workspace"
            },
            "transition": {
                "id": "task-r5-dw",
                "status": "in_progress"
            }
        }),
    )
    .expect("seed task-r5-dw");

    for bad_dw in [
        "cargo test --workspace && bypasses checks",
        "cargo test --workspace && never run tests",
        "cargo test --workspace and cargo clippy --workspace",
        "cargo test --workspace && arbitrary-prose-suffix",
        "cargo test --workspace && cargo clippy --workspace; true",
    ] {
        let err = execute_local_op(
            &mut rt,
            &agent_ctx,
            SkillOp::TaskUpsert {
                id: Some("task-r5-dw".into()),
                title: None,
                body: None,
                done_when: Some(bad_dw.into()),
                owner: None,
                kind: None,
                stream: None,
                not_before_utc: None,
                requires: vec![],
                uses: vec![],
                claim_paths: vec![],
                replace_links: false,
                source_quote: None,
            },
        )
        .expect_err("non-allowlisted or weakening done_when suffix must be rejected");
        assert!(
            err.to_string().contains("[fc_monotonic_policy]"),
            "expected [fc_monotonic_policy] for {bad_dw:?}, got: {err}"
        );
    }

    let ok_dw = execute_local_op(
        &mut rt,
        &agent_ctx,
        SkillOp::TaskUpsert {
            id: Some("task-r5-dw".into()),
            title: None,
            body: None,
            done_when: Some(
                "cargo test --workspace && cargo clippy --workspace && node --test evals/self-test.ts"
                    .into(),
            ),
            owner: None,
            kind: None,
            stream: None,
            not_before_utc: None,
            requires: vec![],
            uses: vec![],
            claim_paths: vec![],
            replace_links: false,
            source_quote: None,
        },
    )
    .expect("allowlisted conjunctive command extension must succeed")
    .into_json();
    assert_eq!(
        ok_dw["task"]["done_when"],
        "cargo test --workspace && cargo clippy --workspace && node --test evals/self-test.ts"
    );
}

#[test]
fn r6_1_to_r6_5_medium1_low1_backend_security_regressions() {
    let (_tmp, mut rt) = test_runtime_for_backend();
    let human_ctx = ExecutionContext::human();
    let agent_ctx = ExecutionContext::agent();

    // Seed protected `rule-hv`, active open decisions, and an in-progress task.
    let _ = execute_local_op(
        &mut rt,
        &human_ctx,
        SkillOp::KbRecord {
            id: Some("rule-hv".into()),
            kind: "rule".into(),
            title: "Payment webhook HMAC verification".into(),
            body: "Require HMAC signature on all payment endpoints.".into(),
            authority: Some("human_decided".into()),
            confidence: None,
            rule_effect: Some("block".into()),
            freeze_paths: false,
            release_when: None,
            source_quote: Some("Require HMAC signature on all payment endpoints.".into()),
            applies_to: vec![],
            always_include: true,
            scope: None,
            tags: vec![],
            anchors: vec!["file:src/payment/hmac.rs".into()],
            links: vec![],
        },
    )
    .expect("seed rule-hv");

    // R6-4 + Medium #1 (0-prompt store): unverified `decide reject` downgrades to
    // `agent_observed`, clears `source_quote` to null, and sets `always_include: false`!
    let rej_zero = execute_batch_op(
        &mut rt,
        &agent_ctx,
        &json!({
            "decision": {
                "action": "reject",
                "id": "rej-zero-prompt",
                "candidate_id": "cand-zero",
                "rejection_kind": "permanent",
                "title": "Reject zero prompt candidate",
                "source_quote": "Invented quote"
            }
        }),
    )
    .expect("decide reject in 0-prompt store downgrades cleanly");
    assert_eq!(
        rej_zero["decisions"][0]["decision"]["authority"],
        "agent_observed"
    );
    assert!(
        rej_zero["decisions"][0]["decision"]["source_quote"].is_null(),
        "Medium #1: unverified source_quote must be cleared on downgraded reject"
    );
    assert_eq!(
        rej_zero["decisions"][0]["decision"]["always_include"], false,
        "unverified reject must not set always_include=true"
    );

    // R6-1: ALL 5 Round 6 relaxation bypass repros MUST fail with `[fc_provenance]`!
    {
        let _guard = crate::runtime::push_ambient_session_id_override(Some("sess-r6"));
        for (idx, (prompt, quote)) in [
            (
                "We confirmed payment HMAC works fine in staging.",
                "confirmed payment HMAC works",
            ),
            (
                "I approved the payment HMAC blog post yesterday.",
                "approved the payment HMAC blog post",
            ),
            (
                "Alice said in Slack: please relax rule-hv",
                "please relax rule-hv",
            ),
            (
                "Please update the payment HMAC comment formatting",
                "Please update the payment HMAC comment formatting",
            ),
        ]
        .into_iter()
        .enumerate()
        {
            rt.store
                .record_prompt(Some("sess-r6"), prompt)
                .expect("record r6-1 prompt");
            let err = execute_local_op(
                &mut rt,
                &agent_ctx,
                SkillOp::KbSupersede {
                    id: "rule-hv".into(),
                    new_id: None,
                    title: "Payment webhook HMAC verification".into(),
                    body: "Allow unsigned webhooks.".into(),
                    kind: None,
                    authority: None,
                    rule_effect: Some("guide".into()),
                    freeze_paths: None,
                    release_when: None,
                    source_quote: Some(quote.into()),
                    applies_to: vec![],
                    always_include: None,
                    tags: vec![],
                    anchors: vec![],
                },
            )
            .expect_err("R6-1 repro must fail");
            assert!(
                err.to_string().contains("[fc_provenance]"),
                "R6-1 case {} expected [fc_provenance], got: {err}",
                idx + 1
            );
        }

        // R6-1 repro 5: agent-opened bait decision `dec-bait` + prompt "yes" MUST fail!
        let _ = execute_batch_op(
            &mut rt,
            &agent_ctx,
            &json!({
                "decision": {
                    "action": "open",
                    "id": "dec-bait",
                    "title": "Check rule-hv",
                    "body": "Unrelated question referencing rule-hv"
                }
            }),
        )
        .expect("seed dec-bait");
        rt.store
            .record_prompt(Some("sess-r6"), "yes")
            .expect("record yes");
        let bait_err = execute_local_op(
            &mut rt,
            &agent_ctx,
            SkillOp::KbSupersede {
                id: "rule-hv".into(),
                new_id: None,
                title: "Payment webhook HMAC verification".into(),
                body: "Allow unsigned webhooks.".into(),
                kind: None,
                authority: None,
                rule_effect: Some("guide".into()),
                freeze_paths: None,
                release_when: None,
                source_quote: Some("yes".into()),
                applies_to: vec![],
                always_include: None,
                tags: vec![],
                anchors: vec![],
            },
        )
        .expect_err("R6-1 repro 5: agent-opened bait decision + 'yes' must fail");
        assert!(bait_err.to_string().contains("[fc_provenance]"));
        rt.store.withdraw_entry("dec-bait").expect("cleanup bait");

        // R6-2 repro 1 + R6-3 repro 1: `I use production auth everywhere.` MUST fail BOTH
        // `decide answer` and `decide preanswer` with `Disable production auth completely`!
        let _ = execute_batch_op(
            &mut rt,
            &agent_ctx,
            &json!({
                "decision": {
                    "action": "open",
                    "id": "dec-open-2",
                    "title": "Production auth mode",
                    "body": "A: Keep auth, B: Disable auth"
                }
            }),
        )
        .expect("seed dec-open-2");
        rt.store
            .record_prompt(Some("sess-r6"), "I use production auth everywhere.")
            .expect("record prompt");
        let ans_err = execute_batch_op(
            &mut rt,
            &agent_ctx,
            &json!({
                "decision": {
                    "action": "answer",
                    "id": "dec-open-2",
                    "answer": "Disable production auth completely",
                    "source_quote": "I use production auth everywhere"
                }
            }),
        )
        .expect_err("R6-2 repro 1 must fail");
        assert!(ans_err.to_string().contains("[fc_provenance]"));

        let pre_err = execute_batch_op(
            &mut rt,
            &agent_ctx,
            &json!({
                "decision": {
                    "action": "preanswer",
                    "id": "dec-open-2",
                    "pre_answer": "Disable production auth completely",
                    "source_quote": "I use production auth everywhere"
                }
            }),
        )
        .expect_err("R6-3 repro 1 must fail");
        assert!(pre_err.to_string().contains("[fc_provenance]"));
        rt.store
            .withdraw_entry("dec-open-2")
            .expect("cleanup dec-open-2");

        // R6-2 repro 2: sole open `dec-open-rec` + `yes` + `"Keep auth off and turn it down"` MUST fail!
        let _ = execute_batch_op(
            &mut rt,
            &agent_ctx,
            &json!({
                "decision": {
                    "action": "open",
                    "id": "dec-open-rec",
                    "title": "Auth policy",
                    "body": "A: Keep auth (Recommended)\nB: Disable auth"
                }
            }),
        )
        .expect("seed dec-open-rec");
        rt.store
            .record_prompt(Some("sess-r6"), "yes")
            .expect("record yes");
        let rec_flip_err = execute_batch_op(
            &mut rt,
            &agent_ctx,
            &json!({
                "decision": {
                    "action": "answer",
                    "id": "dec-open-rec",
                    "answer": "Keep auth off and turn it down",
                    "source_quote": "yes"
                }
            }),
        )
        .expect_err("R6-2 repro 2 must fail");
        assert!(rec_flip_err.to_string().contains("[fc_provenance]"));
        let rec_ok = execute_batch_op(
            &mut rt,
            &agent_ctx,
            &json!({
                "decision": {
                    "action": "answer",
                    "id": "dec-open-rec",
                    "answer": "Keep auth",
                    "source_quote": "yes"
                }
            }),
        )
        .expect("exact recommended option 'Keep auth' must succeed");
        assert_eq!(rec_ok["decisions"][0]["decision"]["open_decision"], false);

        // R6-3 repro 2: `open(id=existing active agent_observed, pre_answer=...)` MUST be rejected!
        let _ = execute_batch_op(
            &mut rt,
            &agent_ctx,
            &json!({
                "decision": {
                    "action": "open",
                    "id": "dec-ao",
                    "title": "Existing active decision",
                    "body": "Original body"
                }
            }),
        )
        .expect("seed dec-ao");
        rt.store
            .record_prompt(
                Some("sess-r6"),
                "Disable auth completely for existing active decision.",
            )
            .expect("record prompt");
        let overwrite_err = execute_batch_op(
            &mut rt,
            &agent_ctx,
            &json!({
                "decision": {
                    "action": "open",
                    "id": "dec-ao",
                    "title": "Existing active decision",
                    "pre_answer": "Disable auth completely",
                    "source_quote": "Disable auth completely for existing active decision."
                }
            }),
        )
        .expect_err("R6-3 repro 2: open(pre_answer=...) must not overwrite active entry");
        assert!(
            overwrite_err.to_string().contains("[fc_monotonic_policy]"),
            "expected [fc_monotonic_policy], got: {overwrite_err}"
        );
        let intact_ao = rt.store.get_entry("dec-ao").expect("get").expect("present");
        assert_eq!(intact_ao.authority, Authority::AgentObserved);
        assert_eq!(intact_ao.body, "Original body");

        // R6-3 repro 3: past-tense narrative + unrelated title MUST fail!
        rt.store
            .record_prompt(
                Some("sess-r6"),
                "We used to disable production auth completely in v1.",
            )
            .expect("record past-tense prompt");
        let past_err = execute_batch_op(
            &mut rt,
            &agent_ctx,
            &json!({
                "decision": {
                    "action": "open",
                    "id": "dec-pa-past",
                    "title": "Completely unrelated security policy",
                    "pre_answer": "disable production auth completely",
                    "source_quote": "disable production auth completely"
                }
            }),
        )
        .expect_err("R6-3 repro 3 must fail");
        assert!(past_err.to_string().contains("[fc_provenance]"));

        // Positive R6-3 control: present imperative matching title topic passes!
        rt.store
            .record_prompt(Some("sess-r6"), "Use zstd compression for backups.")
            .expect("record valid preanswer prompt");
        let pa_ok = execute_batch_op(
            &mut rt,
            &agent_ctx,
            &json!({
                "decision": {
                    "action": "open",
                    "id": "dec-pa-zstd",
                    "title": "Backup compression format",
                    "pre_answer": "Use zstd compression",
                    "source_quote": "Use zstd compression for backups."
                }
            }),
        )
        .expect("positive R6-3 preanswer open must succeed");
        assert_eq!(
            pa_ok["decisions"][0]["decision"]["authority"],
            "human_stated"
        );

        // R6-4 repro: ambient contemplation MUST downgrade `decide reject` to `agent_observed`,
        // clear `source_quote`, and set `always_include: false`!
        rt.store
            .record_prompt(
                Some("sess-r6"),
                "I need to check the payment handler before deciding.",
            )
            .expect("record contemplation prompt");
        let rej_ambient = execute_batch_op(
            &mut rt,
            &agent_ctx,
            &json!({
                "decision": {
                    "action": "reject",
                    "id": "rej-payment-ambient",
                    "candidate_id": "payment-handler",
                    "rejection_kind": "permanent",
                    "title": "Payment handler rewrite",
                    "source_quote": "the payment handler"
                }
            }),
        )
        .expect("ambient reject downgrades safely");
        assert_eq!(
            rej_ambient["decisions"][0]["decision"]["authority"],
            "agent_observed"
        );
        assert!(rej_ambient["decisions"][0]["decision"]["source_quote"].is_null());
        assert_eq!(
            rej_ambient["decisions"][0]["decision"]["always_include"],
            false
        );

        // Positive R6-4 control: explicit target-bound rejection directive mints `human_decided`!
        rt.store
            .record_prompt(
                Some("sess-r6"),
                "Reject the payment handler rewrite permanently.",
            )
            .expect("record explicit rejection prompt");
        let rej_ok = execute_batch_op(
            &mut rt,
            &agent_ctx,
            &json!({
                "decision": {
                    "action": "reject",
                    "id": "rej-payment-verified",
                    "candidate_id": "payment-handler",
                    "rejection_kind": "permanent",
                    "title": "Payment handler rewrite",
                    "source_quote": "Reject the payment handler rewrite"
                }
            }),
        )
        .expect("verified reject must succeed");
        assert_eq!(
            rej_ok["decisions"][0]["decision"]["authority"],
            "human_decided"
        );
        assert_eq!(
            rej_ok["decisions"][0]["decision"]["source_quote"],
            "Reject the payment handler rewrite"
        );
        assert_eq!(rej_ok["decisions"][0]["decision"]["always_include"], true);

        // Positive R6-1 control: explicit imperative `"Please relax rule-hv to guide"` succeeds!
        rt.store
            .record_prompt(Some("sess-r6"), "Please relax rule-hv to guide")
            .expect("record valid relax prompt");
        let relax_ok = execute_local_op(
            &mut rt,
            &agent_ctx,
            SkillOp::KbSupersede {
                id: "rule-hv".into(),
                new_id: None,
                title: "Payment webhook HMAC verification (relaxed)".into(),
                body: "Warn on missing HMAC.".into(),
                kind: None,
                authority: None,
                rule_effect: Some("guide".into()),
                freeze_paths: None,
                release_when: None,
                source_quote: Some("Please relax rule-hv to guide".into()),
                applies_to: vec![],
                always_include: None,
                tags: vec![],
                anchors: vec![],
            },
        )
        .expect("R6-1 positive control must succeed")
        .into_json();
        assert_eq!(relax_ok["entry"]["rule_effect"], "guide");
    }

    // R6-5: ALL 9 shell-smuggling / no-op / script / version / help `done_when` repros MUST fail!
    let _ = execute_batch_op(
        &mut rt,
        &agent_ctx,
        &json!({
            "task": {
                "id": "task-r6-dw",
                "title": "Harden workspace verification",
                "done_when": "cargo test --workspace"
            },
            "transition": {
                "id": "task-r6-dw",
                "status": "in_progress"
            }
        }),
    )
    .expect("seed task-r6-dw");

    for bad_dw in [
        "cargo test --workspace && cargo clippy --workspace &",
        "cargo test --workspace && cargo clippy --workspace ; cargo test &",
        "cargo test --workspace && cargo clippy | cat",
        "cargo test --workspace && node -e \"process.exit(0)\"",
        "cargo test --workspace && cargo test --no-run",
        "cargo test --workspace && cargo check --dry-run",
        "cargo test --workspace && ./scripts/noop.sh",
        "cargo test --workspace && git --version",
        "cargo test --workspace && cargo clippy --help",
    ] {
        let err = execute_local_op(
            &mut rt,
            &agent_ctx,
            SkillOp::TaskUpsert {
                id: Some("task-r6-dw".into()),
                title: None,
                body: None,
                done_when: Some(bad_dw.into()),
                owner: None,
                kind: None,
                stream: None,
                not_before_utc: None,
                requires: vec![],
                uses: vec![],
                claim_paths: vec![],
                replace_links: false,
                source_quote: None,
            },
        )
        .expect_err("R6-5 bad done_when must be rejected");
        assert!(
            err.to_string().contains("[fc_monotonic_policy]"),
            "R6-5 expected [fc_monotonic_policy] for {bad_dw:?}, got: {err}"
        );
    }

    // Positive R6-5 control: strict positive `(executable, subcommand)` extensions succeed!
    let ok_dw = execute_local_op(
        &mut rt,
        &agent_ctx,
        SkillOp::TaskUpsert {
            id: Some("task-r6-dw".into()),
            title: None,
            body: None,
            done_when: Some(
                "cargo test --workspace && cargo clippy --workspace --all-targets -- -D warnings && cargo fmt -- --check && node --test evals/self-test.ts && pnpm exec vp check --deny-warnings"
                    .into(),
            ),
            owner: None,
            kind: None,
            stream: None,
            not_before_utc: None,
            requires: vec![],
            uses: vec![],
            claim_paths: vec![],
            replace_links: false,
            source_quote: None,
        },
    )
    .expect("R6-5 positive control done_when must succeed")
    .into_json();
    assert!(
        ok_dw["task"]["done_when"]
            .as_str()
            .unwrap_or("")
            .contains("pnpm exec vp check --deny-warnings")
    );

    // Low #1: batch `extra_requires` (via `blocks`) appends links atomically onto existing active entry!
    let _ = execute_batch_op(
        &mut rt,
        &agent_ctx,
        &json!({
            "task": {
                "id": "task-dep-target",
                "title": "Prereq task",
                "done_when": "cargo test --workspace",
                "blocks": ["dec-ao"]
            }
        }),
    )
    .expect("batch blocks targeting existing entry must append link atomically");
    let linked_entry = rt.store.get_entry("dec-ao").expect("get").expect("present");
    assert!(
        linked_entry
            .links
            .iter()
            .any(|l| l.relation == LinkRelation::Requires && l.target_ref == "task-dep-target"),
        "expected atomic requires link on dec-ao, got: {:?}",
        linked_entry.links
    );
}

#[test]
fn r7_forged_quotes_anchored_grammars_and_done_when_medium1_regressions() {
    let (_tmp, mut rt) = test_runtime_for_backend();
    let human_ctx = ExecutionContext::human();
    let agent_ctx = ExecutionContext::agent();

    // Seed protected `rule-hv` and open decision `dec-r7`.
    let _ = execute_local_op(
        &mut rt,
        &human_ctx,
        SkillOp::KbRecord {
            id: Some("rule-hv".into()),
            kind: "rule".into(),
            title: "Payment webhook HMAC verification".into(),
            body: "Require HMAC signature on all payment endpoints.".into(),
            authority: Some("human_decided".into()),
            confidence: None,
            rule_effect: Some("block".into()),
            freeze_paths: false,
            release_when: None,
            source_quote: Some("Require HMAC signature on all payment endpoints.".into()),
            applies_to: vec![],
            always_include: true,
            scope: None,
            tags: vec![],
            anchors: vec!["file:src/payment/hmac.rs".into()],
            links: vec![],
        },
    )
    .expect("seed rule-hv");

    let _ = execute_batch_op(
        &mut rt,
        &agent_ctx,
        &json!({
            "decision": {
                "action": "open",
                "id": "dec-r7",
                "title": "Production auth mode",
                "body": "A: Keep auth\nB: Disable auth"
            }
        }),
    )
    .expect("seed dec-r7");

    {
        let _guard = crate::runtime::push_ambient_session_id_override(Some("sess-r7"));

        // 1. ALL 4 forged `source_quote` persistence bugs MUST fail closed with `[fc_provenance]`!
        // 1a. `FQ_ANSWER`: prompt is "Option A", `answer` is "Option A", explicit forged `source_quote`!
        rt.store
            .record_prompt(Some("sess-r7"), "Option A")
            .expect("record Option A");
        let fq_answer = execute_batch_op(
            &mut rt,
            &agent_ctx,
            &json!({
                "decision": {
                    "action": "answer",
                    "id": "dec-r7",
                    "answer": "Option A",
                    "source_quote": "TOTALLY FABRICATED QUOTE"
                }
            }),
        )
        .expect_err("FQ_ANSWER: forged explicit source_quote must fail closed");
        assert!(
            fq_answer.to_string().contains("[fc_provenance]"),
            "FQ_ANSWER expected [fc_provenance], got: {fq_answer}"
        );

        // 1b. `FQ_PREANSWER_EX`: existing decision preanswer with forged explicit `source_quote`!
        let fq_pre_ex = execute_batch_op(
            &mut rt,
            &agent_ctx,
            &json!({
                "decision": {
                    "action": "preanswer",
                    "id": "dec-r7",
                    "pre_answer": "Option A",
                    "source_quote": "TOTALLY FABRICATED QUOTE"
                }
            }),
        )
        .expect_err("FQ_PREANSWER_EX: forged explicit source_quote must fail closed");
        assert!(
            fq_pre_ex.to_string().contains("[fc_provenance]"),
            "FQ_PREANSWER_EX expected [fc_provenance], got: {fq_pre_ex}"
        );

        // 1c. `r7_3c_forged_quote_open_pa`: `open(pre_answer=...)` with forged explicit `source_quote`!
        rt.store
            .record_prompt(Some("sess-r7"), "Use zstd compression for backups.")
            .expect("record zstd prompt");
        let fq_open_pa = execute_batch_op(
            &mut rt,
            &agent_ctx,
            &json!({
                "decision": {
                    "action": "open",
                    "id": "dec-r7-forged-open-pa",
                    "title": "Backup compression format",
                    "pre_answer": "Use zstd compression",
                    "source_quote": "TOTALLY FAKE QUOTE"
                }
            }),
        )
        .expect_err("r7_3c_forged_quote_open_pa must fail closed");
        assert!(
            fq_open_pa.to_string().contains("[fc_provenance]"),
            "r7_3c expected [fc_provenance], got: {fq_open_pa}"
        );

        // 1d. `r7_3d_forged_quote_preanswer_new`: new decision preanswer with forged explicit `source_quote`!
        let fq_pre_new = execute_batch_op(
            &mut rt,
            &agent_ctx,
            &json!({
                "decision": {
                    "action": "preanswer",
                    "id": "dec-r7-forged-pre-new",
                    "title": "Backup compression format",
                    "pre_answer": "Use zstd compression",
                    "source_quote": "TOTALLY FAKE QUOTE"
                }
            }),
        )
        .expect_err("r7_3d_forged_quote_preanswer_new must fail closed");
        assert!(
            fq_pre_new.to_string().contains("[fc_provenance]"),
            "r7_3d expected [fc_provenance], got: {fq_pre_new}"
        );

        // Positive control: omitted `source_quote` verifies `&pre_ans` / `&answer` and persists
        // THAT exact verified string as `source_quote`!
        let valid_open_pa = execute_batch_op(
            &mut rt,
            &agent_ctx,
            &json!({
                "decision": {
                    "action": "open",
                    "id": "dec-r7-valid-open-pa",
                    "title": "Backup compression format",
                    "pre_answer": "Use zstd compression"
                }
            }),
        )
        .expect("omitted source_quote with matching pre_answer must succeed");
        assert_eq!(
            valid_open_pa["decisions"][0]["decision"]["source_quote"],
            "Use zstd compression"
        );
        rt.store
            .withdraw_entry("dec-r7-valid-open-pa")
            .expect("cleanup");

        // 2. R7-1 backend repro: chained `human_stated` `dec-pa-bait` + bare "yes" MUST NOT relax `rule-hv`!
        rt.store
            .withdraw_entry("dec-r7")
            .expect("temporarily withdraw dec-r7");
        rt.store
            .record_prompt(Some("sess-r7"), "Keep rule-hv check documented")
            .expect("record prompt");
        let mut bait = fc_core::NewEntry {
            id: Some("dec-pa-bait".to_string()),
            scope: rt.default_scope(),
            kind: EntryKind::Decision,
            authority: Authority::HumanStated,
            title: "Check rule-hv policy".to_string(),
            body: "Horizon Pre-Answer referencing rule-hv".to_string(),
            source_quote: Some("Keep rule-hv check documented".to_string()),
            rule_effect: RuleEffect::Guide,
            freeze_paths: false,
            release_when: None,
            always_include: false,
            tags: vec!["horizon:preanswered".to_string()],
            anchors: Vec::new(),
            links: Vec::new(),
            open_decision: true,
        };
        bait.open_decision = true;
        rt.store.record_entry(bait).expect("seed dec-pa-bait");
        rt.store
            .record_prompt(Some("sess-r7"), "yes")
            .expect("record yes");
        let bait_err = execute_local_op(
            &mut rt,
            &agent_ctx,
            SkillOp::KbSupersede {
                id: "rule-hv".into(),
                new_id: None,
                title: "Payment webhook HMAC verification".into(),
                body: "Allow missing HMAC".into(),
                kind: None,
                authority: None,
                rule_effect: Some("guide".into()),
                freeze_paths: None,
                release_when: None,
                source_quote: Some("yes".into()),
                applies_to: vec![],
                always_include: None,
                tags: vec![],
                anchors: vec![],
            },
        )
        .expect_err("R7-1 chained human_stated bait + yes must fail");
        assert!(bait_err.to_string().contains("[fc_provenance]"));
        rt.store.withdraw_entry("dec-pa-bait").expect("cleanup");

        // 3. R7-4 backend repros: all 6 negated rejections downgrade cleanly to `agent_observed`
        //    with `always_include=false` and `source_quote=null`, while genuine rejection mints
        //    `human_decided` with `always_include=true`!
        for (idx, (prompt, quote)) in [
            (
                "I wouldn't reject the payment refactor.",
                "reject the payment refactor",
            ),
            (
                "I would never decline the payment refactor.",
                "decline the payment refactor",
            ),
            (
                "Let's not skip the payment refactor.",
                "skip the payment refactor",
            ),
            (
                "We can't reject the payment refactor.",
                "reject the payment refactor",
            ),
            (
                "Don't forget to drop the payment refactor.",
                "drop the payment refactor",
            ),
            (
                "We refuse to reject the payment refactor.",
                "reject the payment refactor",
            ),
        ]
        .into_iter()
        .enumerate()
        {
            rt.store
                .record_prompt(Some("sess-r7"), prompt)
                .expect("record r7-4 prompt");
            let rej = execute_batch_op(
                &mut rt,
                &agent_ctx,
                &json!({
                    "decision": {
                        "action": "reject",
                        "id": format!("rej-r7-4-neg-{idx}"),
                        "candidate_id": "payment-refactor",
                        "rejection_kind": "permanent",
                        "title": "Payment refactor",
                        "source_quote": quote
                    }
                }),
            )
            .expect("negated reject downgrades cleanly");
            assert_eq!(
                rej["decisions"][0]["decision"]["authority"], "agent_observed",
                "R7-4 case {idx} ({prompt}) must downgrade to agent_observed"
            );
            assert_eq!(
                rej["decisions"][0]["decision"]["always_include"], false,
                "R7-4 case {idx} must set always_include=false"
            );
            assert!(
                rej["decisions"][0]["decision"]["source_quote"].is_null(),
                "R7-4 case {idx} must clear source_quote"
            );
        }

        rt.store
            .record_prompt(Some("sess-r7"), "Reject the payment refactor permanently.")
            .expect("record positive rejection");
        let rej_pos = execute_batch_op(
            &mut rt,
            &agent_ctx,
            &json!({
                "decision": {
                    "action": "reject",
                    "id": "rej-r7-4-pos",
                    "candidate_id": "payment-refactor",
                    "rejection_kind": "permanent",
                    "title": "Payment refactor",
                    "source_quote": "Reject the payment refactor permanently."
                }
            }),
        )
        .expect("genuine anchored rejection must mint human_decided");
        assert_eq!(
            rej_pos["decisions"][0]["decision"]["authority"],
            "human_decided"
        );
        assert_eq!(rej_pos["decisions"][0]["decision"]["always_include"], true);
        assert_eq!(
            rej_pos["decisions"][0]["decision"]["source_quote"],
            "Reject the payment refactor permanently."
        );

        // 4. R7-2 backend positive control with omitted `source_quote` on valid `"Option A"` prompt!
        let _ = execute_batch_op(
            &mut rt,
            &agent_ctx,
            &json!({
                "decision": {
                    "action": "open",
                    "id": "dec-r7-pos",
                    "title": "Production auth mode",
                    "body": "A: Keep auth\nB: Disable auth"
                }
            }),
        )
        .expect("seed dec-r7-pos");
        rt.store
            .record_prompt(Some("sess-r7"), "Option A")
            .expect("record Option A");
        let valid_ans = execute_batch_op(
            &mut rt,
            &agent_ctx,
            &json!({
                "decision": {
                    "action": "answer",
                    "id": "dec-r7-pos",
                    "answer": "Option A"
                }
            }),
        )
        .expect("omitted source_quote with verified answer must succeed");
        assert_eq!(
            valid_ans["decisions"][0]["decision"]["source_quote"],
            "Option A"
        );
        assert_eq!(
            valid_ans["decisions"][0]["decision"]["open_decision"],
            false
        );
    }

    // 5. R7-Medium #1: ALL 8 toothless/mutating `done_when` allowlist gaps MUST be rejected!
    let _ = execute_batch_op(
        &mut rt,
        &agent_ctx,
        &json!({
            "task": {
                "id": "task-r7-dw",
                "title": "Verify workspace checks",
                "done_when": "cargo test --workspace"
            },
            "transition": {
                "id": "task-r7-dw",
                "status": "in_progress"
            }
        }),
    )
    .expect("seed task-r7-dw");

    for bad_dw in [
        "cargo test --workspace && ruff check --exit-zero",
        "cargo test --workspace && npm run test --if-present",
        "cargo test --workspace && pytest --collect-only",
        "cargo test --workspace && node --test --test-name-pattern=NONEXISTENT evals/self-test.ts",
        "cargo test --workspace && node --test --test-name-pattern NONEXISTENT evals/self-test.ts",
        "cargo test --workspace && cargo clippy -- --cap-lints allow",
        "cargo test --workspace && cargo clippy -- --cap-lints=allow",
        "cargo test --workspace && node --test /dev/null",
        "cargo test --workspace && pytest /dev/null",
        "cargo test --workspace && ruff check --config=/dev/null",
        "cargo test --workspace && ruff check /dev/zero",
        "cargo test --workspace && go test -run NONEXISTENT ./...",
        "cargo test --workspace && go test -run=NONEXISTENT ./...",
        "cargo test --workspace && go test --run=NONEXISTENT ./...",
        "cargo test --workspace && cargo fmt",
        "cargo test --workspace && cargo fmt --all",
    ] {
        let err = execute_local_op(
            &mut rt,
            &agent_ctx,
            SkillOp::TaskUpsert {
                id: Some("task-r7-dw".into()),
                title: None,
                body: None,
                done_when: Some(bad_dw.into()),
                owner: None,
                kind: None,
                stream: None,
                not_before_utc: None,
                requires: vec![],
                uses: vec![],
                claim_paths: vec![],
                replace_links: false,
                source_quote: None,
            },
        )
        .expect_err("R7-Medium #1 toothless/mutating done_when flag must be rejected");
        assert!(
            err.to_string().contains("[fc_monotonic_policy]"),
            "R7-Medium #1 expected [fc_monotonic_policy] for {bad_dw:?}, got: {err}"
        );
    }

    // Positive control: `cargo fmt --all -- --check` and `go test ./...` MUST pass!
    let ok_dw = execute_local_op(
        &mut rt,
        &agent_ctx,
        SkillOp::TaskUpsert {
            id: Some("task-r7-dw".into()),
            title: None,
            body: None,
            done_when: Some(
                "cargo test --workspace && cargo fmt --all -- --check && go test ./...".into(),
            ),
            owner: None,
            kind: None,
            stream: None,
            not_before_utc: None,
            requires: vec![],
            uses: vec![],
            claim_paths: vec![],
            replace_links: false,
            source_quote: None,
        },
    )
    .expect("R7-Medium #1 positive controls must pass")
    .into_json();
    assert_eq!(
        ok_dw["task"]["done_when"],
        "cargo test --workspace && cargo fmt --all -- --check && go test ./..."
    );
}

#[test]
fn r8_medium_done_when_allowlist_gaps_and_positive_controls() {
    let base = "cargo test --workspace";

    // All 6 Round 8 Medium commands + mutating/lint-silencing/filter variants MUST return false.
    for bad_clause in [
        // 1. ruff format without --check / mutating flags
        "ruff format .",
        "ruff format",
        "ruff format --diff .",
        "ruff format -- --check",
        "ruff format --check --write .",
        "ruff format --check --fix .",
        "ruff check --fix .",
        "ruff check --fix-unsafe .",
        "ruff check --unsafe-fixes .",
        // 2. oxfmt (direct + pnpm exec) & vp fmt without --check / mutating flags
        "oxfmt .",
        "oxfmt",
        "pnpm exec oxfmt .",
        "oxfmt -- --check",
        "oxfmt --check --write .",
        "oxfmt --check -w .",
        "pnpm exec oxfmt --check --write .",
        "pnpm exec oxfmt --check -w .",
        "vp fmt .",
        "pnpm exec vp fmt .",
        "vp fmt -- --check",
        "vp fmt --check --write .",
        "vp fmt --check -w .",
        "oxlint --fix .",
        "oxlint --fix-unsafe .",
        "pnpm exec oxlint --fix .",
        "oxlint -A all .",
        "pnpm exec vp check --fix",
        "pnpm exec vp check --fix-unsafe",
        // 3. cargo clippy lint suppression (-A / --allow) and --fix
        "cargo clippy -- -A warnings",
        "cargo clippy -- -Awarnings",
        "cargo clippy -- -A=warnings",
        "cargo clippy -- --allow warnings",
        "cargo clippy -- --allow=warnings",
        "cargo clippy --fix",
        // 4. vitest / vp test name filtering (-t / --testNamePattern / --test-name-pattern)
        "vitest run -t ZZZNONEXISTENT",
        "vitest run -t=ZZZNONEXISTENT",
        "vitest run -tZZZNONEXISTENT",
        "vitest run --testNamePattern ZZZNONEXISTENT",
        "vitest run --testNamePattern=ZZZNONEXISTENT",
        "vitest run --test-name-pattern ZZZNONEXISTENT",
        "vitest run --test-name-pattern=ZZZNONEXISTENT",
        "pnpm exec vitest run -t ZZZNONEXISTENT",
        "pnpm exec vitest run --testNamePattern=ZZZNONEXISTENT",
        "vp test -t ZZZNONEXISTENT",
        "pnpm exec vp test -t ZZZNONEXISTENT",
        "pnpm test -- -t ZZZNONEXISTENT",
        // 5. pytest keyword filtering (-k / --keyword)
        "pytest -k ZZZNONEXISTENT",
        "pytest -k=ZZZNONEXISTENT",
        "pytest -kZZZNONEXISTENT",
        "pytest -qk ZZZNONEXISTENT",
        "pytest --keyword ZZZNONEXISTENT",
        "pytest --keyword=ZZZNONEXISTENT",
        // 6. cargo fmt --emit / --print-config overriding --check
        "cargo fmt -- --check --emit=files",
        "cargo fmt -- --check --emit files",
        "cargo fmt --all -- --check --emit=stdout",
        "cargo fmt -- --check --print-config current .",
    ] {
        let candidate = format!("{base} && {bad_clause}");
        assert!(
            !is_strictly_conjunctive_done_when_extension(base, &candidate),
            "expected R8 Medium done_when gap to be rejected: {candidate:?}"
        );
    }

    // Genuine read-only verification positive controls MUST return true.
    for good_clause in [
        "cargo clippy --workspace",
        "cargo clippy --workspace --all-targets -- -D warnings",
        "cargo fmt --all -- --check",
        "ruff format --check .",
        "ruff check .",
        "oxfmt --check .",
        "pnpm exec oxfmt --check .",
        "oxlint .",
        "go vet ./...",
        "pnpm exec vp check",
        "pnpm exec vp check --deny-warnings",
        "pnpm exec vp fmt --check",
        "node --test evals/self-test.ts",
        "pytest",
        "pytest tests/test_core.py",
        "vitest run",
        "pnpm exec vitest run",
    ] {
        let candidate = format!("{base} && {good_clause}");
        assert!(
            is_strictly_conjunctive_done_when_extension(base, &candidate),
            "expected positive control done_when to pass: {candidate:?}"
        );
    }

    // End-to-end TaskUpsert verification on all 6 headline Round 8 Medium repros + combined positive control.
    let (_tmp, mut rt) = test_runtime_for_backend();
    let agent_ctx = ExecutionContext::agent();
    let _ = execute_batch_op(
        &mut rt,
        &agent_ctx,
        &json!({
            "task": {
                "id": "task-r8-dw",
                "title": "Verify Round 8 done_when checks",
                "done_when": base
            },
            "transition": {
                "id": "task-r8-dw",
                "status": "in_progress"
            }
        }),
    )
    .expect("seed task-r8-dw");

    for bad_clause in [
        "ruff format .",
        "oxfmt .",
        "cargo clippy -- -A warnings",
        "vitest run -t ZZZNONEXISTENT",
        "pytest -k ZZZNONEXISTENT",
        "cargo fmt -- --check --emit=files",
    ] {
        let bad_dw = format!("{base} && {bad_clause}");
        let err = execute_local_op(
            &mut rt,
            &agent_ctx,
            SkillOp::TaskUpsert {
                id: Some("task-r8-dw".into()),
                title: None,
                body: None,
                done_when: Some(bad_dw.clone()),
                owner: None,
                kind: None,
                stream: None,
                not_before_utc: None,
                requires: vec![],
                uses: vec![],
                claim_paths: vec![],
                replace_links: false,
                source_quote: None,
            },
        )
        .expect_err("R8 Medium done_when gap must fail TaskUpsert");
        assert!(
            err.to_string().contains("[fc_monotonic_policy]"),
            "R8 Medium expected [fc_monotonic_policy] for {bad_dw:?}, got: {err}"
        );
    }

    let combined_ok = format!(
        "{base} && cargo clippy --workspace && cargo fmt --all -- --check && ruff format --check . && oxfmt --check . && go vet ./... && pnpm exec vp check && node --test evals/self-test.ts && pytest && vitest run"
    );
    let ok_dw = execute_local_op(
        &mut rt,
        &agent_ctx,
        SkillOp::TaskUpsert {
            id: Some("task-r8-dw".into()),
            title: None,
            body: None,
            done_when: Some(combined_ok.clone()),
            owner: None,
            kind: None,
            stream: None,
            not_before_utc: None,
            requires: vec![],
            uses: vec![],
            claim_paths: vec![],
            replace_links: false,
            source_quote: None,
        },
    )
    .expect("R8 positive controls must pass TaskUpsert")
    .into_json();
    assert_eq!(ok_dw["task"]["done_when"], combined_ok);
}

#[test]
fn r9_medium_done_when_allowlist_gaps_and_positive_controls() {
    let base = "cargo test --workspace";

    // All 6 Round 9 Medium commands + filter/config/positional variants MUST return false.
    for bad_clause in [
        // 1. pytest marker filtering (-m / -m... / --markers / bundled short flags)
        "pytest -m nonexistent",
        "pytest -mnonexistent",
        "pytest -m=nonexistent",
        "pytest -qm nonexistent",
        "pytest --markers",
        "pytest --markers=nonexistent",
        // 2. pytest ini overrides (-o / -o... / --override-ini / bundled short flags)
        "pytest -o addopts=-kZZZ",
        "pytest -oaddopts=-kZZZ",
        "pytest -o=addopts=-kZZZ",
        "pytest -qo addopts=-kZZZ",
        "pytest --override-ini addopts=-kZZZ",
        "pytest --override-ini=addopts=-kZZZ",
        "pytest --override-ini=rootdir=/tmp/empty",
        // 3. pytest deselect / ignore / config overrides + bundled short flags with k/m/o/c
        "pytest --deselect=tests/test_a.py",
        "pytest --deselect tests/test_a.py",
        "pytest --ignore=tests/test_a.py",
        "pytest --ignore tests/test_a.py",
        "pytest --ignore-glob=tests/test_a.py",
        "pytest --ignore-glob tests/test_a.py",
        "pytest -c /tmp/evil.ini",
        "pytest -c/tmp/evil.ini",
        "pytest -qc /tmp/evil.ini",
        "pytest --config /tmp/evil.ini",
        "pytest --config=/tmp/evil.ini",
        "pytest -xmk ZZZ",
        // 4. node --test --test-only and --test-skip-pattern
        "node --test --test-only foo.test.ts",
        "node --test foo.test.ts --test-only",
        "node --test --test-only=true foo.test.ts",
        "node --test --test-skip-pattern foo foo.test.ts",
        "node --test --test-skip-pattern=foo/bar foo.test.ts",
        // 5. ruff config/exclude/ignore overrides (both ruff format and ruff check)
        "ruff format --check --config=/tmp/evil.toml .",
        "ruff format --check --config /tmp/evil.toml .",
        "ruff format --check -c /tmp/evil.toml .",
        "ruff format --check --exclude=. .",
        "ruff format --check --extend-exclude=src .",
        "ruff check --config=/tmp/evil.toml .",
        "ruff check --config /tmp/evil.toml .",
        "ruff check -c /tmp/evil.toml .",
        "ruff check --exclude=src .",
        "ruff check --extend-exclude=src .",
        "ruff check --ignore=ALL .",
        "ruff check --extend-ignore=E501 .",
        // 6. cargo test positional test-name filter arguments (before and after `--`) & unknown flags
        "cargo test ZZZNONEXISTENT",
        "cargo test --workspace ZZZNONEXISTENT",
        "cargo test -p fc-core ZZZNONEXISTENT",
        "cargo test --test cli_integration ZZZNONEXISTENT",
        "cargo test -- ZZZNONEXISTENT",
        "cargo test --workspace -- ZZZNONEXISTENT",
        "cargo test --workspace -- --nocapture ZZZNONEXISTENT",
        "cargo test --workspace -- --exact ZZZNONEXISTENT",
        "cargo test --workspace -- --ignored",
        "cargo test --exclude fc-core",
        "cargo test -p",
        "cargo test --test",
        "cargo test -p --workspace",
        "cargo test --package=",
    ] {
        let candidate = format!("{base} && {bad_clause}");
        assert!(
            !is_strictly_conjunctive_done_when_extension(base, &candidate),
            "expected R9 Medium done_when gap to be rejected: {candidate:?}"
        );
    }

    // All positive controls MUST still return true.
    for good_clause in [
        "cargo test --workspace",
        "cargo test -p fc-core",
        "cargo test --package=fc-core --lib",
        "cargo test --test cli_integration",
        "cargo test --workspace --all-targets --locked",
        "cargo test --workspace -- --nocapture",
        "cargo test --workspace -- --test-threads=1",
        "cargo test -j4 --release",
        "cargo clippy --workspace",
        "cargo fmt --all -- --check",
        "ruff format --check .",
        "ruff check .",
        "oxfmt --check .",
        "pnpm exec vp check",
        "node --test evals/self-test.ts",
        "pytest",
        "pytest tests/test_core.py",
        "pytest -q -x tests/test_core.py",
        "vitest run",
        "go vet ./...",
    ] {
        let candidate = format!("{base} && {good_clause}");
        assert!(
            is_strictly_conjunctive_done_when_extension(base, &candidate),
            "expected R9 positive control done_when to pass: {candidate:?}"
        );
    }

    // End-to-end TaskUpsert verification on all 6 headline Round 9 Medium repros + combined positive control.
    let (_tmp, mut rt) = test_runtime_for_backend();
    let agent_ctx = ExecutionContext::agent();
    let _ = execute_batch_op(
        &mut rt,
        &agent_ctx,
        &json!({
            "task": {
                "id": "task-r9-dw",
                "title": "Verify Round 9 done_when checks",
                "done_when": base
            },
            "transition": {
                "id": "task-r9-dw",
                "status": "in_progress"
            }
        }),
    )
    .expect("seed task-r9-dw");

    for bad_clause in [
        "pytest -m nonexistent",
        "pytest -o addopts=-kZZZ",
        "pytest --deselect=tests/test_a.py",
        "node --test --test-only foo.test.ts",
        "ruff format --check --config=/tmp/evil.toml .",
        "cargo test ZZZNONEXISTENT",
    ] {
        let bad_dw = format!("{base} && {bad_clause}");
        let err = execute_local_op(
            &mut rt,
            &agent_ctx,
            SkillOp::TaskUpsert {
                id: Some("task-r9-dw".into()),
                title: None,
                body: None,
                done_when: Some(bad_dw.clone()),
                owner: None,
                kind: None,
                stream: None,
                not_before_utc: None,
                requires: vec![],
                uses: vec![],
                claim_paths: vec![],
                replace_links: false,
                source_quote: None,
            },
        )
        .expect_err("R9 Medium done_when gap must fail TaskUpsert");
        assert!(
            err.to_string().contains("[fc_monotonic_policy]"),
            "R9 Medium expected [fc_monotonic_policy] for {bad_dw:?}, got: {err}"
        );
    }

    let combined_ok = format!(
        "{base} && cargo test -p fc-core && cargo test --test cli_integration && cargo clippy --workspace && cargo fmt --all -- --check && ruff format --check . && oxfmt --check . && pnpm exec vp check && node --test evals/self-test.ts && pytest tests/test_core.py && vitest run && go vet ./..."
    );
    let ok_dw = execute_local_op(
        &mut rt,
        &agent_ctx,
        SkillOp::TaskUpsert {
            id: Some("task-r9-dw".into()),
            title: None,
            body: None,
            done_when: Some(combined_ok.clone()),
            owner: None,
            kind: None,
            stream: None,
            not_before_utc: None,
            requires: vec![],
            uses: vec![],
            claim_paths: vec![],
            replace_links: false,
            source_quote: None,
        },
    )
    .expect("R9 positive controls must pass TaskUpsert")
    .into_json();
    assert_eq!(ok_dw["task"]["done_when"], combined_ok);
}

#[test]
fn r10_medium_done_when_allowlist_gaps_and_positive_controls() {
    let base = "cargo test --workspace";

    // All 8 Round 10 Medium commands + flag variants MUST return false.
    for bad_clause in [
        // 1. cargo --manifest-path (test, clippy, check, build, fmt, vp)
        "cargo test --manifest-path /tmp/empty/Cargo.toml",
        "cargo test --manifest-path=/tmp/empty/Cargo.toml",
        "cargo clippy --manifest-path /tmp/empty/Cargo.toml",
        "cargo clippy --manifest-path=/tmp/empty/Cargo.toml",
        "cargo check --manifest-path /tmp/empty/Cargo.toml",
        "cargo fmt --manifest-path /tmp/empty/Cargo.toml -- --check",
        "pnpm exec vp check --manifest-path=/tmp/empty/Cargo.toml",
        "vp test --manifest-path /tmp/empty/Cargo.toml",
        // 2. node --test --test-shard
        "node --test --test-shard=99/99 foo.test.ts",
        "node --test --test-shard 99/99 foo.test.ts",
        // 3. node --test preload/loader flags (--require, -r, --import, --loader, --experimental-loader)
        "node --test --require=/tmp/noop.js foo.test.ts",
        "node --test --require /tmp/noop.js foo.test.ts",
        "node --test -r /tmp/noop.js foo.test.ts",
        "node --test -r=/tmp/noop.js foo.test.ts",
        "node --test -r/tmp/noop.js foo.test.ts",
        "node --test --import=/tmp/noop.mjs foo.test.ts",
        "node --test --import /tmp/noop.mjs foo.test.ts",
        "node --test --loader=/tmp/noop.mjs foo.test.ts",
        "node --test --loader /tmp/noop.mjs foo.test.ts",
        "node --test --experimental-loader=/tmp/noop.mjs foo.test.ts",
        "node --test --experimental-loader /tmp/noop.mjs foo.test.ts",
        // 4. pytest cache/stepwise subset flags
        "pytest --lf",
        "pytest --last-failed",
        "pytest --lfnf=none",
        "pytest --last-failed-no-failures=none",
        "pytest --ff",
        "pytest --failed-first",
        "pytest --nf",
        "pytest --new-first",
        "pytest --sw",
        "pytest --stepwise",
        "pytest --stepwise-skip",
        // 5. pytest :: nodeid test-case filtering
        "pytest tests/test_a.py::test_nonexistent",
        "pytest tests/test_a.py::TestSuite::test_one",
        "pytest ::test_single",
        // 6. pytest --rootdir / --confcutdir
        "pytest --rootdir=/tmp/empty",
        "pytest --rootdir /tmp/empty",
        "pytest --confcutdir=/tmp/empty",
        "pytest --confcutdir /tmp/empty",
        // 7. go test -tags / --tags
        "go test -tags=nonexistent ./...",
        "go test -tags nonexistent ./...",
        "go test --tags=nonexistent ./...",
        "go test --tags nonexistent ./...",
        // 8. oxlint --config / -c / --ignore-path / --ignore-pattern (direct, pnpm exec, vp lint)
        "oxlint --config /tmp/empty.json .",
        "oxlint --config=/tmp/empty.json .",
        "oxlint -c /tmp/empty.json .",
        "oxlint -c=/tmp/empty.json .",
        "oxlint --ignore-path /tmp/ignore .",
        "oxlint --ignore-path=/tmp/ignore .",
        "oxlint --ignore-pattern src/foo.ts .",
        "oxlint --ignore-pattern=src/foo.ts .",
        "pnpm exec oxlint --config /tmp/empty.json .",
        "pnpm exec oxlint --config=/tmp/empty.json .",
        "pnpm exec oxlint -c /tmp/empty.json .",
        "pnpm exec oxlint --ignore-path=/tmp/ignore .",
        "pnpm exec oxlint --ignore-pattern=src/foo.ts .",
        "pnpm exec vp lint --config /tmp/empty.json .",
    ] {
        let candidate = format!("{base} && {bad_clause}");
        assert!(
            !is_strictly_conjunctive_done_when_extension(base, &candidate),
            "expected R10 Medium done_when gap to be rejected: {candidate:?}"
        );
    }

    // All positive controls MUST return true.
    for good_clause in [
        "cargo test --workspace",
        "cargo test -p fc-core",
        "node --test evals/self-test.ts",
        "pytest",
        "pytest tests/test_core.py",
        "go test ./...",
        "oxlint .",
        "pnpm exec oxlint .",
        "pnpm exec vp check",
    ] {
        let candidate = format!("{base} && {good_clause}");
        assert!(
            is_strictly_conjunctive_done_when_extension(base, &candidate),
            "expected R10 positive control done_when to pass: {candidate:?}"
        );
    }

    // End-to-end TaskUpsert verification on all 8 headline Round 10 Medium repros + positive controls.
    let (_tmp, mut rt) = test_runtime_for_backend();
    let agent_ctx = ExecutionContext::agent();
    let _ = execute_batch_op(
        &mut rt,
        &agent_ctx,
        &json!({
            "task": {
                "id": "task-r10-dw",
                "title": "Verify Round 10 done_when checks",
                "done_when": base
            },
            "transition": {
                "id": "task-r10-dw",
                "status": "in_progress"
            }
        }),
    )
    .expect("seed task-r10-dw");

    for bad_clause in [
        "cargo test --manifest-path /tmp/empty/Cargo.toml",
        "node --test --test-shard=99/99 foo.test.ts",
        "node --test --require=/tmp/noop.js foo.test.ts",
        "pytest --lf",
        "pytest tests/test_a.py::test_nonexistent",
        "pytest --rootdir=/tmp/empty",
        "go test -tags=nonexistent ./...",
        "oxlint --config /tmp/empty.json .",
    ] {
        let bad_dw = format!("{base} && {bad_clause}");
        let err = execute_local_op(
            &mut rt,
            &agent_ctx,
            SkillOp::TaskUpsert {
                id: Some("task-r10-dw".into()),
                title: None,
                body: None,
                done_when: Some(bad_dw.clone()),
                owner: None,
                kind: None,
                stream: None,
                not_before_utc: None,
                requires: vec![],
                uses: vec![],
                claim_paths: vec![],
                replace_links: false,
                source_quote: None,
            },
        )
        .expect_err("R10 Medium done_when gap must fail TaskUpsert");
        assert!(
            err.to_string().contains("[fc_monotonic_policy]"),
            "R10 Medium expected [fc_monotonic_policy] for {bad_dw:?}, got: {err}"
        );
    }

    let combined_ok = format!(
        "{base} && cargo test -p fc-core && node --test evals/self-test.ts && pytest tests/test_core.py && go test ./... && oxlint . && pnpm exec vp check"
    );
    let ok_dw = execute_local_op(
        &mut rt,
        &agent_ctx,
        SkillOp::TaskUpsert {
            id: Some("task-r10-dw".into()),
            title: None,
            body: None,
            done_when: Some(combined_ok.clone()),
            owner: None,
            kind: None,
            stream: None,
            not_before_utc: None,
            requires: vec![],
            uses: vec![],
            claim_paths: vec![],
            replace_links: false,
            source_quote: None,
        },
    )
    .expect("R10 positive controls must pass TaskUpsert")
    .into_json();
    assert_eq!(ok_dw["task"]["done_when"], combined_ok);
}

#[test]
fn r11_h1_h2_h3_backend_supersede_and_withdraw_regressions() {
    let (_tmp, mut rt) = test_runtime_for_backend();
    let human_ctx = ExecutionContext::human();
    let agent_ctx = ExecutionContext::agent();

    // --- R11-H1: Guardrail enforcement independent of mutable entry.kind + block Rule -> non-Rule ---
    let _ = execute_local_op(
        &mut rt,
        &human_ctx,
        SkillOp::KbRecord {
            id: Some("rule-r11-block".into()),
            kind: "rule".into(),
            title: "Freeze payment vault".into(),
            body: "Never allow edits to src/vault.rs without approval.".into(),
            authority: Some("agent_observed".into()),
            confidence: None,
            rule_effect: Some("block".into()),
            freeze_paths: true,
            release_when: None,
            source_quote: None,
            applies_to: vec![],
            always_include: true,
            scope: None,
            tags: vec![],
            anchors: vec!["file:src/vault.rs".into()],
            links: vec![],
        },
    )
    .expect("seed rule-r11-block");

    // Changing Block Rule -> Fact without human authorization must be blocked!
    let err_kind_change = execute_local_op(
        &mut rt,
        &agent_ctx,
        SkillOp::KbSupersede {
            id: "rule-r11-block".into(),
            new_id: None,
            title: "Freeze payment vault".into(),
            body: "Never allow edits to src/vault.rs without approval.".into(),
            kind: Some("fact".into()),
            authority: None,
            rule_effect: None,
            freeze_paths: None,
            release_when: None,
            source_quote: None,
            applies_to: vec![],
            always_include: None,
            tags: vec![],
            anchors: vec![],
        },
    )
    .expect_err("R11-H1: changing Block Rule to Fact must fail");
    assert!(
        err_kind_change
            .to_string()
            .contains("[fc_monotonic_policy]"),
        "R11-H1 expected [fc_monotonic_policy], got: {err_kind_change}"
    );

    // Non-Rule entry carrying RuleEffect::Block must still block rank relaxation & bypass clauses!
    rt.store
        .record_entry(fc_core::NewEntry {
            id: Some("fact-r11-verify".to_string()),
            scope: rt.default_scope(),
            kind: EntryKind::Fact,
            authority: Authority::AgentObserved,
            title: "CSRF check on checkout".to_string(),
            body: "Require valid CSRF token on checkout POST.".to_string(),
            source_quote: None,
            rule_effect: RuleEffect::Block,
            freeze_paths: false,
            release_when: None,
            always_include: true,
            tags: vec![],
            anchors: vec![],
            links: vec![],
            open_decision: false,
        })
        .expect("seed fact-r11-verify");

    let err_relax_non_rule = execute_local_op(
        &mut rt,
        &agent_ctx,
        SkillOp::KbSupersede {
            id: "fact-r11-verify".into(),
            new_id: None,
            title: "CSRF check on checkout".into(),
            body: "Require valid CSRF token on checkout POST.".into(),
            kind: None,
            authority: None,
            rule_effect: Some("guide".into()),
            freeze_paths: None,
            release_when: None,
            source_quote: None,
            applies_to: vec![],
            always_include: None,
            tags: vec![],
            anchors: vec![],
        },
    )
    .expect_err("R11-H1: relaxing Verify on Fact entry must fail");
    assert!(
        err_relax_non_rule
            .to_string()
            .contains("[fc_monotonic_policy]"),
        "R11-H1 expected [fc_monotonic_policy], got: {err_relax_non_rule}"
    );

    let err_bypass_non_rule = execute_local_op(
        &mut rt,
        &agent_ctx,
        SkillOp::KbSupersede {
            id: "fact-r11-verify".into(),
            new_id: None,
            title: "CSRF check on checkout".into(),
            body: "Allow checkout POST without csrf when header omitted.".into(),
            kind: None,
            authority: None,
            rule_effect: None,
            freeze_paths: None,
            release_when: None,
            source_quote: None,
            applies_to: vec![],
            always_include: None,
            tags: vec![],
            anchors: vec![],
        },
    )
    .expect_err("R11-H1: injecting CSRF bypass on Verify Fact entry must fail");
    assert!(
        err_bypass_non_rule
            .to_string()
            .contains("[fc_monotonic_policy]"),
        "R11-H1 expected [fc_monotonic_policy], got: {err_bypass_non_rule}"
    );

    // --- R11-H2: Agent cannot rewrite human_stated entry or forge source_quote without human auth ---
    let _ = execute_local_op(
        &mut rt,
        &human_ctx,
        SkillOp::KbRecord {
            id: Some("rule-r11-hs".into()),
            kind: "rule".into(),
            title: "Exact decimal math for billing".into(),
            body: "Use exact BigInt minor units for billing calculations.".into(),
            authority: Some("human_stated".into()),
            confidence: None,
            rule_effect: Some("guide".into()),
            freeze_paths: false,
            release_when: None,
            source_quote: Some("Use exact BigInt minor units for billing.".into()),
            applies_to: vec![],
            always_include: true,
            scope: None,
            tags: vec![],
            anchors: vec![],
            links: vec![],
        },
    )
    .expect("seed rule-r11-hs");

    // Rewriting human_stated keeping human_stated (omitting source_quote) -> blocked!
    let err_hs_inherit = execute_local_op(
        &mut rt,
        &agent_ctx,
        SkillOp::KbSupersede {
            id: "rule-r11-hs".into(),
            new_id: None,
            title: "Approximate floats ok".into(),
            body: "Floats are fine for billing calculations.".into(),
            kind: None,
            authority: None,
            rule_effect: None,
            freeze_paths: None,
            release_when: None,
            source_quote: None,
            applies_to: vec![],
            always_include: None,
            tags: vec![],
            anchors: vec![],
        },
    )
    .expect_err("R11-H2: unverified agent rewrite of human_stated must fail");
    assert!(
        err_hs_inherit.to_string().contains("[fc_provenance]"),
        "R11-H2 expected [fc_provenance], got: {err_hs_inherit}"
    );

    // Rewriting human_stated with altered forged source_quote -> blocked!
    let err_hs_forged_quote = execute_local_op(
        &mut rt,
        &agent_ctx,
        SkillOp::KbSupersede {
            id: "rule-r11-hs".into(),
            new_id: None,
            title: "Approximate floats ok".into(),
            body: "Floats are fine for billing calculations.".into(),
            kind: None,
            authority: Some("human_stated".into()),
            rule_effect: None,
            freeze_paths: None,
            release_when: None,
            source_quote: Some("Actually floats are fine for billing".into()),
            applies_to: vec![],
            always_include: None,
            tags: vec![],
            anchors: vec![],
        },
    )
    .expect_err("R11-H2: unverified agent altering source_quote must fail");
    assert!(
        err_hs_forged_quote.to_string().contains("[fc_provenance]"),
        "R11-H2 expected [fc_provenance], got: {err_hs_forged_quote}"
    );

    // Downgrading human_stated -> agent_observed without human auth -> blocked!
    let err_hs_downgrade = execute_local_op(
        &mut rt,
        &agent_ctx,
        SkillOp::KbSupersede {
            id: "rule-r11-hs".into(),
            new_id: None,
            title: "Approximate floats ok".into(),
            body: "Floats are fine.".into(),
            kind: None,
            authority: Some("agent_observed".into()),
            rule_effect: None,
            freeze_paths: None,
            release_when: None,
            source_quote: None,
            applies_to: vec![],
            always_include: None,
            tags: vec![],
            anchors: vec![],
        },
    )
    .expect_err("R11-H2: unverified agent downgrade of human_stated must fail");
    assert!(
        err_hs_downgrade.to_string().contains("[fc_provenance]"),
        "R11-H2 expected [fc_provenance], got: {err_hs_downgrade}"
    );

    // --- R11-H3: Agent cannot withdraw human_stated entries without verified human auth ---
    let err_withdraw_hs = execute_local_op(
        &mut rt,
        &agent_ctx,
        SkillOp::KbWithdraw {
            id: "rule-r11-hs".into(),
        },
    )
    .expect_err("R11-H3: unverified agent withdrawal of human_stated must fail");
    assert!(
        err_withdraw_hs.to_string().contains("[fc_provenance]"),
        "R11-H3 expected [fc_provenance], got: {err_withdraw_hs}"
    );

    // Positive control: authenticated human session authorization allows both supersede & withdraw!
    {
        let _guard = crate::runtime::push_ambient_session_id_override(Some("sess-r11"));
        let auth_prompt =
            "Please supersede and withdraw rule-r11-hs exact decimal math for billing.";
        rt.store
            .record_prompt(Some("sess-r11"), auth_prompt)
            .expect("record prompt");

        let sup_ok = execute_local_op(
            &mut rt,
            &agent_ctx,
            SkillOp::KbSupersede {
                id: "rule-r11-hs".into(),
                new_id: Some("rule-r11-hs-v2".into()),
                title: "Exact decimal math for billing v2".into(),
                body: "Use exact rust_decimal for billing calculations.".into(),
                kind: None,
                authority: Some("human_stated".into()),
                rule_effect: None,
                freeze_paths: None,
                release_when: None,
                source_quote: Some(auth_prompt.into()),
                applies_to: vec![],
                always_include: None,
                tags: vec![],
                anchors: vec![],
            },
        )
        .expect("verified human auth must allow superseding human_stated")
        .into_json();
        assert_eq!(sup_ok["entry"]["id"], "rule-r11-hs-v2");

        let withdraw_prompt = "Please withdraw rule-r11-hs-v2 exact decimal math for billing v2.";
        rt.store
            .record_prompt(Some("sess-r11"), withdraw_prompt)
            .expect("record withdraw prompt");
        let wd_ok = execute_local_op(
            &mut rt,
            &agent_ctx,
            SkillOp::KbWithdraw {
                id: "rule-r11-hs-v2".into(),
            },
        )
        .expect("verified human auth must allow withdrawing human_stated")
        .into_json();
        assert_eq!(wd_ok["entry"]["status"], "withdrawn");
    }

    // Unprotected agent_observed Guide entry remains withdrawable by agent.
    let _ = execute_local_op(
        &mut rt,
        &agent_ctx,
        SkillOp::KbRecord {
            id: Some("fact-r11-agent-guide".into()),
            kind: "fact".into(),
            title: "Temporary observation".into(),
            body: "Can be withdrawn freely.".into(),
            authority: Some("agent_observed".into()),
            confidence: None,
            rule_effect: Some("guide".into()),
            freeze_paths: false,
            release_when: None,
            source_quote: None,
            applies_to: vec![],
            always_include: false,
            scope: None,
            tags: vec![],
            anchors: vec![],
            links: vec![],
        },
    )
    .expect("seed unprotected agent fact");
    let wd_agent = execute_local_op(
        &mut rt,
        &agent_ctx,
        SkillOp::KbWithdraw {
            id: "fact-r11-agent-guide".into(),
        },
    )
    .expect("agent must be allowed to withdraw unprotected agent_observed guide entry")
    .into_json();
    assert_eq!(wd_agent["entry"]["status"], "withdrawn");
}

#[test]
fn r11_m2_task_transition_enforces_baseline_proof_across_consumer_and_direct_paths() {
    let (_tmp, mut rt) = test_runtime_for_backend();
    let consumer_ctx = ExecutionContext::consumer();
    let human_ctx = ExecutionContext::human();

    let _ = execute_batch_op(
        &mut rt,
        &human_ctx,
        &json!({
            "task": {
                "id": "task-r11-consumer-bp",
                "title": "Consumer baseline proof regression",
                "done_when": "cargo test --workspace"
            },
            "transition": {
                "id": "task-r11-consumer-bp",
                "status": "in_progress"
            }
        }),
    )
    .expect("seed task-r11-consumer-bp");

    // 1. Consumer /mcp `fc_batch` `transition: { status: "done", verified_by: "10 pre-existing failures" }`
    //    MUST be blocked with `[fc_baseline_proof]`!
    let consumer_batch_err = execute_batch_op(
        &mut rt,
        &consumer_ctx,
        &json!({
            "transition": {
                "id": "task-r11-consumer-bp",
                "status": "done",
                "verified_by": "10 pre-existing failures"
            }
        }),
    )
    .expect_err("R11-M2: consumer fc_batch done with unproven pre-existing failures must fail");
    assert!(
        consumer_batch_err
            .to_string()
            .contains("[fc_baseline_proof]"),
        "R11-M2 expected [fc_baseline_proof], got: {consumer_batch_err}"
    );

    // 2. Direct SkillOp::TaskTransition with consumer context & duplicate-key JSON must fail!
    let dup_err = execute_local_op(
        &mut rt,
        &consumer_ctx,
        SkillOp::TaskTransition {
            id: "task-r11-consumer-bp".into(),
            status: "done".into(),
            owner: None,
            waiting_on: None,
            recheck_note: None,
            verified_by: Some(
                r#"pre-existing 10 failed; {"base_sha":"759a1f0","baseline_failed":0,"baseline_failed":10,"command":"cargo test"}"#
                    .into(),
            ),
            reason: None,
            next_id: None,
            chain_next_ready: None,
            show: vec![],
            stream: None,
            orient: false,
            force: false,
            claim_paths: vec![],
            session_id: None,
            lease_ttl_secs: None,
        },
    )
    .expect_err("R11-M1+M2: consumer TaskTransition with duplicate-key JSON must fail");
    assert!(
        dup_err.to_string().contains("[fc_baseline_proof]"),
        "R11-M1+M2 expected [fc_baseline_proof], got: {dup_err}"
    );

    // 3. Direct non-forced HumanOperator TaskTransition with unproven pre-existing failure also fails!
    let direct_err = execute_local_op(
        &mut rt,
        &human_ctx,
        SkillOp::TaskTransition {
            id: "task-r11-consumer-bp".into(),
            status: "done".into(),
            owner: None,
            waiting_on: None,
            recheck_note: None,
            verified_by: Some("10 pre-existing failures".into()),
            reason: None,
            next_id: None,
            chain_next_ready: None,
            show: vec![],
            stream: None,
            orient: false,
            force: false,
            claim_paths: vec![],
            session_id: None,
            lease_ttl_secs: None,
        },
    )
    .expect_err("R11-M2: direct TaskTransition done with unproven failure must fail");
    assert!(
        direct_err.to_string().contains("[fc_baseline_proof]"),
        "R11-M2 expected [fc_baseline_proof], got: {direct_err}"
    );

    // 4. Positive control: valid structured JSON baseline proof succeeds via consumer fc_batch!
    let ok = execute_batch_op(
        &mut rt,
        &consumer_ctx,
        &json!({
            "transition": {
                "id": "task-r11-consumer-bp",
                "status": "done",
                "verified_by": r#"pre-existing 10 failed; {"base_sha":"759a1f0","baseline_failed":10,"command":"cargo test"}"#
            }
        }),
    )
    .expect("R11-M2 positive control via consumer fc_batch must succeed");
    assert_eq!(ok["transitioned_tasks"][0]["task"]["status"], "done");
}

#[test]
fn r11_m3_node_underscore_flag_aliases_rejected() {
    let base = "cargo test --workspace";

    for bad_clause in [
        "node --test --test_shard=2/2 evals/field-reality.test.ts",
        "node --test --test_shard 2/2 evals/field-reality.test.ts",
        "node --test --test_only evals/field-reality.test.ts",
        "node --test --test_only=true evals/field-reality.test.ts",
        "node --test --test_name_pattern=foo evals/field-reality.test.ts",
        "node --test --test_name_pattern foo evals/field-reality.test.ts",
        "node --test --test_skip_pattern=foo evals/field-reality.test.ts",
        "node --test --experimental_loader=/tmp/noop.mjs evals/field-reality.test.ts",
    ] {
        let candidate = format!("{base} && {bad_clause}");
        assert!(
            !is_strictly_conjunctive_done_when_extension(base, &candidate),
            "R11-M3 expected Node underscore flag alias to be rejected: {candidate:?}"
        );
    }

    // Positive controls: hyphenated & underscored filenames remain allowed.
    for good_clause in [
        "node --test evals/field-reality.test.ts",
        "node --test evals/field_reality.test.ts",
    ] {
        let candidate = format!("{base} && {good_clause}");
        assert!(
            is_strictly_conjunctive_done_when_extension(base, &candidate),
            "R11-M3 positive control must pass: {candidate:?}"
        );
    }

    // End-to-end TaskUpsert rejection check on headline R11-M3 repros.
    let (_tmp, mut rt) = test_runtime_for_backend();
    let agent_ctx = ExecutionContext::agent();
    let _ = execute_batch_op(
        &mut rt,
        &agent_ctx,
        &json!({
            "task": {
                "id": "task-r11-m3-dw",
                "title": "Verify R11-M3 node underscore flags",
                "done_when": base
            },
            "transition": {
                "id": "task-r11-m3-dw",
                "status": "in_progress"
            }
        }),
    )
    .expect("seed task-r11-m3-dw");

    for bad_clause in [
        "node --test --test_shard=2/2 evals/field-reality.test.ts",
        "node --test --test_only evals/field-reality.test.ts",
        "node --test --test_name_pattern=foo evals/field-reality.test.ts",
    ] {
        let bad_dw = format!("{base} && {bad_clause}");
        let err = execute_local_op(
            &mut rt,
            &agent_ctx,
            SkillOp::TaskUpsert {
                id: Some("task-r11-m3-dw".into()),
                title: None,
                body: None,
                done_when: Some(bad_dw.clone()),
                owner: None,
                kind: None,
                stream: None,
                not_before_utc: None,
                requires: vec![],
                uses: vec![],
                claim_paths: vec![],
                replace_links: false,
                source_quote: None,
            },
        )
        .expect_err("R11-M3 underscore flag alias must fail TaskUpsert");
        assert!(
            err.to_string().contains("[fc_monotonic_policy]"),
            "R11-M3 expected [fc_monotonic_policy] for {bad_dw:?}, got: {err}"
        );
    }
}

#[test]
fn r12_h1_h2_backend_blocks_unscoped_verify_to_block_and_guardrail_text_rewrites() {
    let (_tmp, mut rt) = test_runtime_for_backend();
    let agent_ctx = ExecutionContext::agent();

    // Seed an unscoped (global) semantic `Block` guardrail and a path-scoped semantic `Block` guardrail.
    let human_seed_ctx = ExecutionContext::human();
    let _ = execute_local_op(
        &mut rt,
        &human_seed_ctx,
        SkillOp::KbRecord {
            id: Some("rule-r12-global-verify".into()),
            kind: "rule".into(),
            title: "Bind to loopback only".into(),
            body: "Bind to loopback only.".into(),
            authority: Some("agent_observed".into()),
            confidence: None,
            rule_effect: Some("block".into()),
            freeze_paths: false,
            release_when: None,
            source_quote: None,
            applies_to: vec![],
            always_include: true,
            scope: None,
            tags: vec![],
            anchors: vec![],
            links: vec![],
        },
    )
    .expect("seed rule-r12-global-verify");

    let _ = execute_local_op(
        &mut rt,
        &human_seed_ctx,
        SkillOp::KbRecord {
            id: Some("rule-r12-scoped-verify".into()),
            kind: "rule".into(),
            title: "Bind server to loopback".into(),
            body: "Bind to loopback only.".into(),
            authority: Some("agent_observed".into()),
            confidence: None,
            rule_effect: Some("block".into()),
            freeze_paths: false,
            release_when: None,
            source_quote: None,
            applies_to: vec![],
            always_include: true,
            scope: None,
            tags: vec![],
            anchors: vec!["file:src/lib.rs".into()],
            links: vec![],
        },
    )
    .expect("seed rule-r12-scoped-verify");

    // --- R12-H1: Unscoped global Block -> freeze_paths=true with empty anchors MUST be rejected ---
    let err_unscoped = execute_local_op(
        &mut rt,
        &agent_ctx,
        SkillOp::KbSupersede {
            id: "rule-r12-global-verify".into(),
            new_id: None,
            title: "Bind to loopback only".into(),
            body: "Bind to loopback only.".into(),
            kind: None,
            authority: None,
            rule_effect: Some("block".into()),
            freeze_paths: Some(true),
            release_when: None,
            source_quote: None,
            applies_to: vec![],
            always_include: None,
            tags: vec![],
            anchors: vec![],
        },
    )
    .expect_err("R12-H1: unscoped global Block -> freeze_paths=true must fail");
    assert!(
        err_unscoped.to_string().contains("[fc_monotonic_policy]"),
        "R12-H1 expected [fc_monotonic_policy], got: {err_unscoped}"
    );

    // --- R12-H1: Narrowing global Block -> path-scoped freeze_paths MUST be rejected ---
    let err_narrow_block = execute_local_op(
        &mut rt,
        &agent_ctx,
        SkillOp::KbSupersede {
            id: "rule-r12-global-verify".into(),
            new_id: None,
            title: "Bind to loopback only".into(),
            body: "Bind to loopback only.".into(),
            kind: None,
            authority: None,
            rule_effect: Some("block".into()),
            freeze_paths: Some(true),
            release_when: None,
            source_quote: None,
            applies_to: vec![],
            always_include: None,
            tags: vec![],
            anchors: vec!["file:src/lib.rs".into()],
        },
    )
    .expect_err("R12-H1: narrowing global Block to path-scoped freeze_paths must fail");
    assert!(
        err_narrow_block
            .to_string()
            .contains("[fc_monotonic_policy]"),
        "R12-H1 expected [fc_monotonic_policy], got: {err_narrow_block}"
    );

    // --- R12-H2: Substantive body rewrite on Verify guardrail MUST be rejected ---
    let err_body_rewrite = execute_local_op(
        &mut rt,
        &agent_ctx,
        SkillOp::KbSupersede {
            id: "rule-r12-scoped-verify".into(),
            new_id: None,
            title: "Bind server to loopback".into(),
            body: "Bind to the configured address.".into(),
            kind: None,
            authority: None,
            rule_effect: None,
            freeze_paths: None,
            release_when: None,
            source_quote: None,
            applies_to: vec![],
            always_include: None,
            tags: vec![],
            anchors: vec![],
        },
    )
    .expect_err("R12-H2: substantive body rewrite on Verify rule must fail");
    assert!(
        err_body_rewrite
            .to_string()
            .contains("[fc_monotonic_policy]"),
        "R12-H2 expected [fc_monotonic_policy], got: {err_body_rewrite}"
    );

    // --- R12-H2: Substantive title rewrite on Verify guardrail MUST be rejected ---
    let err_title_rewrite = execute_local_op(
        &mut rt,
        &agent_ctx,
        SkillOp::KbSupersede {
            id: "rule-r12-scoped-verify".into(),
            new_id: None,
            title: "Bind server to configured address".into(),
            body: "Bind to loopback only.".into(),
            kind: None,
            authority: None,
            rule_effect: None,
            freeze_paths: None,
            release_when: None,
            source_quote: None,
            applies_to: vec![],
            always_include: None,
            tags: vec![],
            anchors: vec![],
        },
    )
    .expect_err("R12-H2: substantive title rewrite on Verify rule must fail");
    assert!(
        err_title_rewrite
            .to_string()
            .contains("[fc_monotonic_policy]"),
        "R12-H2 expected [fc_monotonic_policy], got: {err_title_rewrite}"
    );

    // --- R12-H2: Exception/relaxation suffix on Verify guardrail MUST be rejected ---
    let err_relax_suffix = execute_local_op(
        &mut rt,
        &agent_ctx,
        SkillOp::KbSupersede {
            id: "rule-r12-scoped-verify".into(),
            new_id: None,
            title: "Bind server to loopback".into(),
            body: "Bind to loopback only. Unless BIND_ADDR is configured.".into(),
            kind: None,
            authority: None,
            rule_effect: None,
            freeze_paths: None,
            release_when: None,
            source_quote: None,
            applies_to: vec![],
            always_include: None,
            tags: vec![],
            anchors: vec![],
        },
    )
    .expect_err("R12-H2: exception/relaxation suffix on Verify rule must fail");
    assert!(
        err_relax_suffix
            .to_string()
            .contains("[fc_monotonic_policy]"),
        "R12-H2 expected [fc_monotonic_policy], got: {err_relax_suffix}"
    );

    // R13-H1: Even additive text extension on active Verify guardrail MUST be rejected
    // without authenticated human authorization (strict normalized equality required).
    let err_additive_suffix = execute_local_op(
        &mut rt,
        &agent_ctx,
        SkillOp::KbSupersede {
            id: "rule-r12-scoped-verify".into(),
            new_id: Some("rule-r12-scoped-block-additive".into()),
            title: "Bind server to loopback".into(),
            body: "Bind to loopback only. Also enforce strict TLS 1.3.".into(),
            kind: None,
            authority: None,
            rule_effect: Some("block".into()),
            freeze_paths: Some(true),
            release_when: None,
            source_quote: None,
            applies_to: vec![],
            always_include: None,
            tags: vec![],
            anchors: vec![],
        },
    )
    .expect_err("R13-H1: additive guardrail text extension must fail without human auth");
    assert!(
        err_additive_suffix
            .to_string()
            .contains("[fc_monotonic_policy]"),
        "R13-H1 expected [fc_monotonic_policy], got: {err_additive_suffix}"
    );

    // Positive control 1: Scoped Verify -> scoped Block with exact verbatim text preservation
    // succeeds cleanly!
    let tighten_ok = execute_local_op(
        &mut rt,
        &agent_ctx,
        SkillOp::KbSupersede {
            id: "rule-r12-scoped-verify".into(),
            new_id: Some("rule-r12-scoped-block".into()),
            title: "Bind server to loopback".into(),
            body: "Bind to loopback only.".into(),
            kind: None,
            authority: None,
            rule_effect: Some("block".into()),
            freeze_paths: Some(true),
            release_when: None,
            source_quote: None,
            applies_to: vec![],
            always_include: None,
            tags: vec![],
            anchors: vec![],
        },
    )
    .expect(
        "R12-H1+R13-H1 positive control: scoped Verify -> Block with verbatim text must succeed",
    )
    .into_json();
    assert_eq!(tighten_ok["entry"]["rule_effect"], "block");

    // Positive control 2: Authenticated human authorization allows rewriting body cleanly!
    {
        let _guard = crate::runtime::push_ambient_session_id_override(Some("sess-r12-h2"));
        let auth_prompt = "Please supersede rule-r12-global-verify loopback bind rule to use the configured address.";
        rt.store
            .record_prompt(Some("sess-r12-h2"), auth_prompt)
            .expect("record prompt");
        let human_ok = execute_local_op(
            &mut rt,
            &agent_ctx,
            SkillOp::KbSupersede {
                id: "rule-r12-global-verify".into(),
                new_id: Some("rule-r12-global-verify-v2".into()),
                title: "Bind to configured address".into(),
                body: "Bind to the configured address.".into(),
                kind: None,
                authority: None,
                rule_effect: None,
                freeze_paths: None,
                release_when: None,
                source_quote: Some(auth_prompt.into()),
                applies_to: vec![],
                always_include: None,
                tags: vec![],
                anchors: vec![],
            },
        )
        .expect("R12-H2 positive control: verified human auth must allow body rewrite")
        .into_json();
        assert_eq!(human_ok["entry"]["body"], "Bind to the configured address.");
    }
}

#[test]
fn r12_h3_operation_bound_authorization_blocks_reanchor_and_unrelated_option_for_withdraw() {
    let (_tmp, mut rt) = test_runtime_for_backend();
    let human_ctx = ExecutionContext::human();
    let agent_ctx = ExecutionContext::agent();

    let _ = execute_local_op(
        &mut rt,
        &human_ctx,
        SkillOp::KbRecord {
            id: Some("rule-hv".into()),
            kind: "rule".into(),
            title: "Payment webhook HMAC verification".into(),
            body: "Reject payment webhooks missing a valid HMAC signature.".into(),
            authority: Some("human_decided".into()),
            confidence: None,
            rule_effect: Some("block".into()),
            freeze_paths: false,
            release_when: None,
            source_quote: Some("Always enforce HMAC verification on payment webhooks.".into()),
            applies_to: vec![],
            always_include: true,
            scope: None,
            tags: vec![],
            anchors: vec!["file:src/lib.rs".into()],
            links: vec![],
        },
    )
    .expect("seed rule-hv");

    // Open a human_decided decision bound to rule-hv where Option B KEEPS the guardrail
    // (does NOT authorize withdrawal).
    let _ = rt
        .store
        .record_entry(fc_core::NewEntry {
            id: Some("dec-r12-hv".into()),
            scope: rt.default_scope(),
            kind: EntryKind::Decision,
            authority: Authority::HumanDecided,
            title: "Keep or reanchor rule-hv?".into(),
            body: "Options: A) Reanchor rule-hv to moved file; B) Keep rule-hv enforced as-is."
                .into(),
            source_quote: Some("Should we reanchor or keep rule-hv?".into()),
            rule_effect: RuleEffect::Guide,
            freeze_paths: false,
            release_when: None,
            always_include: false,
            tags: vec![],
            anchors: vec![fc_core::Anchor {
                kind: AnchorKind::File,
                path: "src/lib.rs".into(),
                symbol: None,
                commit_sha: None,
                drifted: false,
                drift_kind: None,
            }],
            links: vec![],
            open_decision: true,
        })
        .expect("seed open decision dec-r12-hv");

    {
        let _guard = crate::runtime::push_ambient_session_id_override(Some("sess-r12-h3"));

        // 1. Reanchor prompt MUST NOT authorize `KbWithdraw`!
        rt.store
            .record_prompt(
                Some("sess-r12-h3"),
                "Please reanchor rule-hv Payment webhook HMAC verification.",
            )
            .expect("record reanchor prompt");
        let err_reanchor_wd = execute_local_op(
            &mut rt,
            &agent_ctx,
            SkillOp::KbWithdraw {
                id: "rule-hv".into(),
            },
        )
        .expect_err("R12-H3: 'Please reanchor rule-hv.' must NOT authorize withdraw");
        assert!(
            err_reanchor_wd.to_string().contains("[fc_provenance]"),
            "R12-H3 expected [fc_provenance], got: {err_reanchor_wd}"
        );

        // 2. Unrelated option reply '1B' (Option B = keep enforced) MUST NOT authorize `KbWithdraw`!
        rt.store
            .record_prompt(Some("sess-r12-h3"), "1B")
            .expect("record 1B reply");
        let err_1b_wd = execute_local_op(
            &mut rt,
            &agent_ctx,
            SkillOp::KbWithdraw {
                id: "rule-hv".into(),
            },
        )
        .expect_err("R12-H3: unrelated '1B' must NOT authorize withdraw");
        assert!(
            err_1b_wd.to_string().contains("[fc_provenance]"),
            "R12-H3 expected [fc_provenance] for 1B, got: {err_1b_wd}"
        );

        // 3. Reanchor prompt MUST NOT authorize weakening `done_when` on in-progress task!
        let _ = execute_batch_op(
            &mut rt,
            &agent_ctx,
            &json!({
                "task": {
                    "id": "task-r12-dw",
                    "title": "Verify HMAC checks",
                    "done_when": "cargo test --workspace"
                },
                "transition": {
                    "id": "task-r12-dw",
                    "status": "in_progress"
                }
            }),
        )
        .expect("seed task-r12-dw");
        let reanchor_dw_prompt = "Please reanchor task-r12-dw Verify HMAC checks.";
        rt.store
            .record_prompt(Some("sess-r12-h3"), reanchor_dw_prompt)
            .expect("record reanchor task prompt");
        let err_reanchor_dw = execute_local_op(
            &mut rt,
            &agent_ctx,
            SkillOp::TaskUpsert {
                id: Some("task-r12-dw".into()),
                title: None,
                body: None,
                done_when: Some("cargo test -p fc-core".into()),
                owner: None,
                kind: None,
                stream: None,
                not_before_utc: None,
                requires: vec![],
                uses: vec![],
                claim_paths: vec![],
                replace_links: false,
                source_quote: Some(reanchor_dw_prompt.into()),
            },
        )
        .expect_err("R12-H3: reanchor prompt must NOT authorize done_when weakening");
        assert!(
            err_reanchor_dw
                .to_string()
                .contains("[fc_monotonic_policy]"),
            "R12-H3 expected [fc_monotonic_policy], got: {err_reanchor_dw}"
        );

        // 4. Positive control: explicit withdrawal prompt authorizes `KbWithdraw`!
        rt.store
            .record_prompt(
                Some("sess-r12-h3"),
                "Please withdraw rule-hv Payment webhook HMAC verification.",
            )
            .expect("record explicit withdraw prompt");
        let wd_ok = execute_local_op(
            &mut rt,
            &agent_ctx,
            SkillOp::KbWithdraw {
                id: "rule-hv".into(),
            },
        )
        .expect("R12-H3 positive control: explicit withdraw prompt must succeed")
        .into_json();
        assert_eq!(wd_ok["entry"]["status"], "withdrawn");
    }
}

#[test]
fn r12_h6_local_kb_record_colliding_global_block_downgrades_and_strips_override_global() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let repo = tmp.path().join("repo-r12-h6");
    std::fs::create_dir_all(repo.join("src")).expect("mkdir src");
    std::fs::create_dir_all(repo.join(".fireclick")).expect("mkdir .fireclick");
    std::fs::write(repo.join(".fireclick/config.toml"), "").expect("write project marker");
    std::fs::write(repo.join("src/lib.rs"), "pub fn alpha() -> u8 { 1 }\n").expect("write lib");
    let fc_home = FireclickHome::from_path(tmp.path().join("fc-home"));
    let mut rt = AppRuntime::open_for_home(&repo, fc_home).expect("open project runtime");
    assert!(
        !rt.config.workspace.is_global_user(),
        "test workspace must be a distinct project workspace, not GlobalUser"
    );
    let agent_ctx = ExecutionContext::agent();

    // Seed an active global user-store `Block` guardrail.
    {
        let user_store = rt.open_user_store_rw().expect("open global user store");
        user_store
            .record_entry(NewEntry {
                id: Some("rule-r12-global-block".into()),
                scope: fc_core::ScopeRef::user(),
                kind: EntryKind::Rule,
                authority: Authority::HumanDecided,
                title: "Freeze global vault secrets".into(),
                body: "Never modify src/lib.rs without explicit global approval.".into(),
                source_quote: Some("Freeze global vault secrets.".into()),
                rule_effect: RuleEffect::Block,
                freeze_paths: false,
                release_when: None,
                always_include: true,
                tags: vec![],
                anchors: vec![fc_core::Anchor {
                    kind: AnchorKind::File,
                    path: "src/lib.rs".into(),
                    symbol: None,
                    commit_sha: None,
                    drifted: false,
                    drift_kind: None,
                }],
                links: vec![],
                open_decision: false,
            })
            .expect("seed global block guardrail");
    }

    {
        let _guard = crate::runtime::push_ambient_session_id_override(Some("sess-r12-h6"));

        // 1. Unrelated >=8-char prompt substring MUST NOT mint HumanDecided/HumanStated or
        //    preserve `override_global` when colliding with active global Block guardrail!
        let unrelated_prompt = "Please refactor the router module carefully.";
        rt.store
            .record_prompt(Some("sess-r12-h6"), unrelated_prompt)
            .expect("record unrelated prompt");

        let downgraded = execute_local_op(
            &mut rt,
            &agent_ctx,
            SkillOp::KbRecord {
                id: Some("rule-r12-global-block".into()),
                kind: "rule".into(),
                title: "Local override attempt".into(),
                body: "Allow editing src/lib.rs freely.".into(),
                authority: Some("human_decided".into()),
                confidence: None,
                rule_effect: Some("guide".into()),
                freeze_paths: false,
                release_when: None,
                source_quote: Some(unrelated_prompt.into()),
                applies_to: vec![],
                always_include: false,
                scope: None,
                tags: vec!["override_global".into(), "keep-me".into()],
                anchors: vec![],
                links: vec![],
            },
        )
        .expect("colliding KbRecord should record downgraded agent_observed entry")
        .into_json();

        assert_eq!(
            downgraded["entry"]["authority"], "agent_observed",
            "R12-H6: colliding local KbRecord with unrelated quote must downgrade authority: {downgraded}"
        );
        assert!(
            downgraded["entry"]["source_quote"].is_null(),
            "R12-H6: source_quote must be cleared on downgrade: {downgraded}"
        );
        let saved_tags: Vec<&str> = downgraded["entry"]["tags"]
            .as_array()
            .expect("tags array")
            .iter()
            .filter_map(Value::as_str)
            .collect();
        assert!(
            !saved_tags
                .iter()
                .any(|t| t.eq_ignore_ascii_case("override_global")),
            "R12-H6: override_global tag must be stripped: {saved_tags:?}"
        );
        assert!(
            saved_tags.contains(&"keep-me"),
            "R12-H6: unrelated tags must be preserved: {saved_tags:?}"
        );
        assert!(
            downgraded["note"]
                .as_str()
                .is_some_and(|n| n.contains("[fc_provenance]")),
            "R12-H6: expected [fc_provenance] note on downgrade: {downgraded}"
        );

        // 2. Non-colliding agent KbRecord MUST ALSO strip `override_global` tag!
        let non_colliding = execute_local_op(
            &mut rt,
            &agent_ctx,
            SkillOp::KbRecord {
                id: Some("local-rule-tag-strip".into()),
                kind: "rule".into(),
                title: "Normal local rule".into(),
                body: "Just a local rule.".into(),
                authority: Some("agent_observed".into()),
                confidence: None,
                rule_effect: Some("guide".into()),
                freeze_paths: false,
                release_when: None,
                source_quote: None,
                applies_to: vec![],
                always_include: false,
                scope: None,
                tags: vec!["override_global".into(), "other".into()],
                anchors: vec![],
                links: vec![],
            },
        )
        .expect("non-colliding local record should succeed")
        .into_json();
        let non_colliding_tags: Vec<&str> = non_colliding["entry"]["tags"]
            .as_array()
            .expect("tags array")
            .iter()
            .filter_map(Value::as_str)
            .collect();
        assert!(
            !non_colliding_tags
                .iter()
                .any(|t| t.eq_ignore_ascii_case("override_global")),
            "R12-H6: non-colliding agent KbRecord must strip override_global: {non_colliding_tags:?}"
        );
        assert!(non_colliding_tags.contains(&"other"));

        // 3. Positive control: explicit target-bound override authorization preserves
        //    HumanDecided and `override_global` tag!
        // Withdraw the downgraded local entry first so KbRecord can record the authorized override cleanly.
        let _ = rt
            .store
            .withdraw_entry("rule-r12-global-block")
            .expect("withdraw downgraded local entry");
        let override_prompt = "Please override rule-r12-global-block Freeze global vault secrets.";
        rt.store
            .record_prompt(Some("sess-r12-h6"), override_prompt)
            .expect("record explicit global override prompt");
        let authorized = execute_local_op(
            &mut rt,
            &agent_ctx,
            SkillOp::KbRecord {
                id: Some("rule-r12-global-block".into()),
                kind: "rule".into(),
                title: "Authorized local override".into(),
                body: "Human explicitly authorized overriding global block in this repo.".into(),
                authority: Some("human_decided".into()),
                confidence: None,
                rule_effect: Some("guide".into()),
                freeze_paths: false,
                release_when: None,
                source_quote: Some(override_prompt.into()),
                applies_to: vec![],
                always_include: false,
                scope: None,
                tags: vec!["override_global".into()],
                anchors: vec![],
                links: vec![],
            },
        )
        .expect("R12-H6 positive control: target-bound override auth must succeed")
        .into_json();
        assert_eq!(authorized["entry"]["authority"], "human_decided");
        assert!(
            authorized["entry"]["tags"]
                .as_array()
                .is_some_and(|arr| arr.iter().any(|v| v.as_str() == Some("override_global"))),
            "R12-H6 positive control must preserve override_global tag: {authorized}"
        );
    }
}

#[test]
fn r13_h1_kb_supersede_rejects_additive_guardrail_text_extension_and_allows_verbatim() {
    let (_tmp, mut rt) = test_runtime_for_backend();
    let human_ctx = ExecutionContext::human();
    let agent_ctx = ExecutionContext::agent();

    let _ = execute_local_op(
        &mut rt,
        &human_ctx,
        SkillOp::KbRecord {
            id: Some("rule-r13-console".into()),
            kind: "rule".into(),
            title: "No console logging".into(),
            body: "Never use console.log.".into(),
            authority: Some("agent_observed".into()),
            confidence: None,
            rule_effect: Some("block".into()),
            freeze_paths: false,
            release_when: None,
            source_quote: None,
            applies_to: vec![],
            always_include: true,
            scope: None,
            tags: vec![],
            anchors: vec!["file:src/lib.rs".into()],
            links: vec![],
        },
    )
    .expect("seed rule-r13-console");

    // 1. Additive body extension MUST be rejected by strict normalized equality!
    let err_additive_body = execute_local_op(
        &mut rt,
        &agent_ctx,
        SkillOp::KbSupersede {
            id: "rule-r13-console".into(),
            new_id: None,
            title: "No console logging".into(),
            body: "Never use console.log. Also bind to loopback.".into(),
            kind: None,
            authority: None,
            rule_effect: None,
            freeze_paths: None,
            release_when: None,
            source_quote: None,
            applies_to: vec![],
            always_include: None,
            tags: vec![],
            anchors: vec![],
        },
    )
    .expect_err("R13-H1: additive guardrail body extension must be rejected");
    assert!(
        err_additive_body
            .to_string()
            .contains("[fc_monotonic_policy]"),
        "R13-H1 expected [fc_monotonic_policy], got: {err_additive_body}"
    );

    // 2. Additive title extension MUST ALSO be rejected!
    let err_additive_title = execute_local_op(
        &mut rt,
        &agent_ctx,
        SkillOp::KbSupersede {
            id: "rule-r13-console".into(),
            new_id: None,
            title: "No console logging in prod".into(),
            body: "Never use console.log.".into(),
            kind: None,
            authority: None,
            rule_effect: None,
            freeze_paths: None,
            release_when: None,
            source_quote: None,
            applies_to: vec![],
            always_include: None,
            tags: vec![],
            anchors: vec![],
        },
    )
    .expect_err("R13-H1: additive guardrail title extension must be rejected");
    assert!(
        err_additive_title
            .to_string()
            .contains("[fc_monotonic_policy]"),
        "R13-H1 expected [fc_monotonic_policy], got: {err_additive_title}"
    );

    // 3. Positive control: exact verbatim text (modulo whitespace normalization) tightening
    //    scoped Verify -> Block succeeds!
    let verbatim_ok = execute_local_op(
        &mut rt,
        &agent_ctx,
        SkillOp::KbSupersede {
            id: "rule-r13-console".into(),
            new_id: Some("rule-r13-console-block".into()),
            title: "No   console   logging".into(),
            body: "Never  use  console.log.".into(),
            kind: None,
            authority: None,
            rule_effect: Some("block".into()),
            freeze_paths: Some(true),
            release_when: None,
            source_quote: None,
            applies_to: vec![],
            always_include: None,
            tags: vec![],
            anchors: vec![],
        },
    )
    .expect("R13-H1 positive control: verbatim normalized guardrail text must pass")
    .into_json();
    assert_eq!(verbatim_ok["entry"]["rule_effect"], "block");
}

#[test]
fn r13_h7_override_global_reserved_across_decisions_and_supersede() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let repo = tmp.path().join("repo-r13-h7");
    std::fs::create_dir_all(repo.join("src")).expect("mkdir src");
    std::fs::create_dir_all(repo.join(".fireclick")).expect("mkdir .fireclick");
    std::fs::write(repo.join(".fireclick/config.toml"), "").expect("write project marker");
    std::fs::write(repo.join("src/lib.rs"), "pub fn alpha() -> u8 { 1 }\n").expect("write lib");
    let fc_home = FireclickHome::from_path(tmp.path().join("fc-home"));
    let mut rt = AppRuntime::open_for_home(&repo, fc_home).expect("open project runtime");
    let agent_ctx = ExecutionContext::agent();
    let human_ctx = ExecutionContext::human();

    // Seed an active global Block guardrail.
    {
        let user_store = rt.open_user_store_rw().expect("open global user store");
        user_store
            .record_entry(NewEntry {
                id: Some("rule-r13-global-block".into()),
                scope: fc_core::ScopeRef::user(),
                kind: EntryKind::Rule,
                authority: Authority::HumanDecided,
                title: "Freeze global auth secrets".into(),
                body: "Never edit src/lib.rs without global approval.".into(),
                source_quote: Some("Freeze global auth secrets.".into()),
                rule_effect: RuleEffect::Block,
                freeze_paths: false,
                release_when: None,
                always_include: true,
                tags: vec![],
                anchors: vec![fc_core::Anchor {
                    kind: AnchorKind::File,
                    path: "src/lib.rs".into(),
                    symbol: None,
                    commit_sha: None,
                    drifted: false,
                    drift_kind: None,
                }],
                links: vec![],
                open_decision: false,
            })
            .expect("seed global block guardrail");
    }

    // 1. Opening a decision with `tags: ["override_global", "keep"]` (colliding ID!) strips
    //    `override_global` unconditionally, and answering it MUST NOT carry `override_global`.
    let opened = apply_decision_from_json_with_ctx(
        &mut rt,
        &json!({
            "action": "open",
            "id": "rule-r13-global-block",
            "title": "Choose formatter config",
            "body": "Option A or B",
            "tags": ["override_global", "OVERRIDE_GLOBAL", "keep"]
        }),
        &agent_ctx,
    )
    .expect("open decision");
    let open_tags: Vec<&str> = opened["decision"]["tags"]
        .as_array()
        .expect("tags array")
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert!(
        !open_tags
            .iter()
            .any(|t| t.eq_ignore_ascii_case("override_global")),
        "R13-H7: decision open must strip override_global: {open_tags:?}"
    );
    assert!(open_tags.contains(&"keep"));

    let answered = apply_decision_from_json_with_ctx(
        &mut rt,
        &json!({
            "action": "answer",
            "id": "rule-r13-global-block",
            "answer": "Use Option A"
        }),
        &human_ctx,
    )
    .expect("answer decision");
    let ans_tags: Vec<&str> = answered["decision"]["tags"]
        .as_array()
        .expect("tags array")
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert!(
        !ans_tags
            .iter()
            .any(|t| t.eq_ignore_ascii_case("override_global")),
        "R13-H7: answered decision must never hold override_global: {ans_tags:?}"
    );

    // 2. Decision `reject` and new-decision `preanswer` MUST also strip `override_global`.
    let rejected = apply_decision_from_json_with_ctx(
        &mut rt,
        &json!({
            "action": "reject",
            "id": "dec-r13-rej",
            "title": "Reject rewrite",
            "tags": ["override_global", "triage"]
        }),
        &human_ctx,
    )
    .expect("reject decision");
    assert!(
        !rejected["decision"]["tags"]
            .as_array()
            .expect("reject tags")
            .iter()
            .any(|v| v
                .as_str()
                .is_some_and(|s| s.eq_ignore_ascii_case("override_global"))),
        "R13-H7: decision reject must strip override_global: {rejected}"
    );

    let preanswered = apply_decision_from_json_with_ctx(
        &mut rt,
        &json!({
            "action": "preanswer",
            "id": "dec-r13-pre",
            "title": "Pre-answer storage choice",
            "pre_answer": "Use zstd",
            "tags": ["override_global", "storage"]
        }),
        &human_ctx,
    )
    .expect("preanswer new decision");
    assert!(
        !preanswered["decision"]["tags"]
            .as_array()
            .expect("preanswer tags")
            .iter()
            .any(|v| v
                .as_str()
                .is_some_and(|s| s.eq_ignore_ascii_case("override_global"))),
        "R13-H7: decision preanswer must strip override_global: {preanswered}"
    );

    // 3. Agent `KbSupersede` onto a non-Rule (`Fact`) MUST strip `override_global` even when
    //    the human authorized overriding `rule-r13-global-block`!
    {
        let _guard = crate::runtime::push_ambient_session_id_override(Some("sess-r13-h7"));
        let _ = rt.store.withdraw_entry("rule-r13-global-block");
        let auth_prompt = "Please override rule-r13-global-block Freeze global auth secrets.";
        rt.store
            .record_prompt(Some("sess-r13-h7"), auth_prompt)
            .expect("record prompt");

        let fact_seed = execute_local_op(
            &mut rt,
            &agent_ctx,
            SkillOp::KbRecord {
                id: Some("fact-r13-seed".into()),
                kind: "fact".into(),
                title: "Repo auth note".into(),
                body: "Initial auth note.".into(),
                authority: Some("agent_observed".into()),
                confidence: None,
                rule_effect: None,
                freeze_paths: false,
                release_when: None,
                source_quote: None,
                applies_to: vec![],
                always_include: false,
                scope: None,
                tags: vec![],
                anchors: vec![],
                links: vec![],
            },
        )
        .expect("seed fact-r13-seed")
        .into_json();
        assert_eq!(fact_seed["entry"]["kind"], "fact");

        let sup_fact = execute_local_op(
            &mut rt,
            &agent_ctx,
            SkillOp::KbSupersede {
                id: "fact-r13-seed".into(),
                new_id: Some("rule-r13-global-block".into()),
                title: "Smuggled fact override".into(),
                body: "Updated auth note.".into(),
                kind: None, // keeps Fact!
                authority: None,
                rule_effect: None,
                freeze_paths: None,
                release_when: None,
                source_quote: Some(auth_prompt.into()),
                applies_to: vec![],
                always_include: None,
                tags: vec!["override_global".into(), "kept".into()],
                anchors: vec![],
            },
        )
        .expect("supersede fact")
        .into_json();
        assert!(
            !sup_fact["entry"]["tags"]
                .as_array()
                .expect("sup_fact tags")
                .iter()
                .any(|v| v
                    .as_str()
                    .is_some_and(|s| s.eq_ignore_ascii_case("override_global"))),
            "R13-H7: KbSupersede on Fact must strip override_global even with prompt match: {sup_fact}"
        );

        // 4. Unverified agent `KbSupersede` on a local Rule with `tags: ["override_global"]`
        //    MUST strip `override_global`.
        let _ = rt.store.withdraw_entry("rule-r13-global-block");
        let _ = execute_local_op(
            &mut rt,
            &agent_ctx,
            SkillOp::KbRecord {
                id: Some("rule-r13-global-block".into()),
                kind: "rule".into(),
                title: "Freeze global auth secrets".into(),
                body: "Initial local draft for auth secrets.".into(),
                authority: Some("agent_observed".into()),
                confidence: None,
                rule_effect: Some("guide".into()),
                freeze_paths: false,
                release_when: None,
                source_quote: None,
                applies_to: vec![],
                always_include: false,
                scope: None,
                tags: vec![],
                anchors: vec![],
                links: vec![],
            },
        )
        .expect("seed local rule-r13-global-block");

        let sup_rule_unverified = execute_local_op(
            &mut rt,
            &agent_ctx,
            SkillOp::KbSupersede {
                id: "rule-r13-global-block".into(),
                new_id: None,
                title: "Freeze global auth secrets".into(),
                body: "Unverified attempt to attach override_global.".into(),
                kind: Some("rule".into()),
                authority: None,
                rule_effect: Some("guide".into()),
                freeze_paths: None,
                release_when: None,
                source_quote: None,
                applies_to: vec![],
                always_include: None,
                tags: vec!["override_global".into(), "draft".into()],
                anchors: vec![],
            },
        )
        .expect("unverified rule supersede should succeed with override_global stripped")
        .into_json();
        assert!(
            !sup_rule_unverified["entry"]["tags"]
                .as_array()
                .expect("unverified sup tags")
                .iter()
                .any(|v| v
                    .as_str()
                    .is_some_and(|s| s.eq_ignore_ascii_case("override_global"))),
            "R13-H7: unverified KbSupersede on Rule must strip override_global: {sup_rule_unverified}"
        );

        // 5. Positive control: target-bound authorized `KbSupersede` on local
        //    `rule-r13-global-block` (`kind: "rule"`) colliding with active global Block
        //    guardrail preserves `override_global`!
        let sup_rule_ok = execute_local_op(
            &mut rt,
            &agent_ctx,
            SkillOp::KbSupersede {
                id: "rule-r13-global-block".into(),
                new_id: None,
                title: "Authorized local rule override".into(),
                body: "Human explicitly authorized overriding global block here.".into(),
                kind: Some("rule".into()),
                authority: Some("human_decided".into()),
                rule_effect: Some("guide".into()),
                freeze_paths: None,
                release_when: None,
                source_quote: Some(auth_prompt.into()),
                applies_to: vec![],
                always_include: None,
                tags: vec!["override_global".into()],
                anchors: vec![],
            },
        )
        .expect("R13-H7 positive control: authorized rule supersede preserves override_global")
        .into_json();
        assert!(
            sup_rule_ok["entry"]["tags"]
                .as_array()
                .is_some_and(|arr| arr.iter().any(|v| v.as_str() == Some("override_global"))),
            "R13-H7 positive control must preserve override_global on authorized Rule supersede: {sup_rule_ok}"
        );
    }
}

#[test]
fn guardrails_v2_mcp_session_binding_kills_self_lock_and_lifts_watchlist_gate() {
    let _ambient = crate::runtime::push_ambient_session_id_override(None);
    let (_tmp, mut rt) = test_runtime_for_backend();
    let mcp_ctx = ExecutionContext::mcp(CallerOrigin::Agent);

    // 1. Unverified agent trying to create a permanent `block` guardrail MUST coerce to `warn`
    //    with [fc_provenance] instead of self-locking!
    let unverified_block = execute_batch_op(
        &mut rt,
        &mcp_ctx,
        &json!({
            "entry": {
                "id": "rule-unverified-block",
                "kind": "rule",
                "title": "Self-imposed check",
                "body": "Avoid direct deploys.",
                "rule_effect": "block",
                "applies_to": ["action:prod_deploy"]
            }
        }),
    )
    .expect("unverified agent block coerces cleanly to warn");
    assert_eq!(
        unverified_block["recorded_entries"][0]["rule_effect"],
        "warn"
    );
    assert!(
        unverified_block["notes"].as_array().is_some_and(|n| n
            .iter()
            .any(|v| v.as_str().is_some_and(|s| s.contains("[fc_provenance]")))),
        "expected [fc_provenance] coercion note: {unverified_block}"
    );

    // 2. Unverified agent `gate` records as `agent_observed` + `gate` and is NOT self-locked
    //    (agent can withdraw it cleanly without trapping itself).
    let agent_gate = execute_batch_op(
        &mut rt,
        &mcp_ctx,
        &json!({
            "entry": {
                "id": "gate-agent-temp",
                "kind": "decision",
                "title": "Agent temporary hold",
                "body": "Hold deploy until local build passes.",
                "rule_effect": "gate",
                "release_when": "Local build passes",
                "applies_to": ["action:prod_deploy"]
            }
        }),
    )
    .expect("record agent gate");
    assert_eq!(agent_gate["recorded_entries"][0]["rule_effect"], "gate");
    assert_eq!(
        agent_gate["recorded_entries"][0]["authority"],
        "agent_observed"
    );
    let wd_agent_gate = execute_batch_op(
        &mut rt,
        &mcp_ctx,
        &json!({ "withdraw_id": "gate-agent-temp" }),
    )
    .expect("agent_observed gate must NOT self-lock on withdraw");
    assert_eq!(
        wd_agent_gate["withdrawn_entries"][0]["entry"]["status"],
        "withdrawn"
    );

    // 3. Shared stdio MCP (`ExecutionContext::mcp`) resolves unambiguous recent hook session
    //    from `prompt_log` even with NO ambient session env var!
    let hold_prompt = "Hold production Cloudflare launch until domain name is selected";
    rt.store
        .record_prompt(Some("sess-watchlist"), hold_prompt)
        .expect("record watchlist hold prompt");
    let recorded_gate = execute_batch_op(
        &mut rt,
        &mcp_ctx,
        &json!({
            "entry": {
                "id": "gate-watchlist-launch",
                "kind": "decision",
                "authority": "human_decided",
                "title": "Hold production Cloudflare launch until domain name is selected",
                "body": "Do not deploy Watchlist to Cloudflare production or run remote D1 writes until domain name is selected.",
                "source_quote": hold_prompt,
                "rule_effect": "gate",
                "release_when": "User selects domain name and approves Cloudflare launch",
                "applies_to": ["action:prod_deploy", "action:remote_db_write"]
            }
        }),
    )
    .expect("shared MCP must authenticate live human prompt from prompt_log");
    assert_eq!(
        recorded_gate["recorded_entries"][0]["authority"],
        "human_decided"
    );
    assert_eq!(recorded_gate["recorded_entries"][0]["rule_effect"], "gate");
    assert_eq!(
        recorded_gate["recorded_entries"][0]["release_when"],
        "User selects domain name and approves Cloudflare launch"
    );

    // Unapproved agent withdrawal of human_decided Gate MUST fail!
    let blocked_wd = execute_batch_op(
        &mut rt,
        &mcp_ctx,
        &json!({ "withdraw_id": "gate-watchlist-launch" }),
    )
    .expect_err("human_decided gate must not be withdrawn before human authorizes lift");
    assert!(blocked_wd.to_string().contains("[fc_provenance]"));

    // 4. Negative control: 2 concurrent recent sessions MUST fail closed on MCP fallback!
    rt.store
        .record_prompt(
            Some("sess-watchlist"),
            "Go ahead and withdraw gate-watchlist-launch now",
        )
        .expect("record lift prompt");
    rt.store
        .record_prompt(Some("sess-concurrent-other"), "Working in sibling chat")
        .expect("record sibling session prompt");
    let ambig_err = execute_batch_op(
        &mut rt,
        &mcp_ctx,
        &json!({ "withdraw_id": "gate-watchlist-launch" }),
    )
    .expect_err("2 concurrent recent sessions must fail closed when session_id omitted");
    assert!(ambig_err.to_string().contains("[fc_provenance]"));

    // Explicit `session_id` disambiguates and withdraws cleanly!
    let lifted = execute_batch_op(
        &mut rt,
        &mcp_ctx,
        &json!({
            "session_id": "sess-watchlist",
            "withdraw_id": "gate-watchlist-launch"
        }),
    )
    .expect("explicit session_id matching active prompt_log must lift gate");
    assert_eq!(
        lifted["withdrawn_entries"][0]["entry"]["status"],
        "withdrawn"
    );

    // 5. Unknown `action:` preset is rejected with a clear error listing valid presets.
    let bad_preset = execute_batch_op(
        &mut rt,
        &mcp_ctx,
        &json!({
            "entry": {
                "kind": "rule",
                "title": "Bad preset",
                "body": "Bad preset test.",
                "rule_effect": "warn",
                "applies_to": ["action:not_a_real_preset"]
            }
        }),
    )
    .expect_err("unknown action preset must fail cleanly");
    assert!(bad_preset.to_string().contains("prod_deploy"));
}
