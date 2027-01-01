use std::collections::VecDeque;

use fc_core::{
    Authority, Entry, EntryKind, EntryStatus, KnowledgeStore, LeaseFenceToken, Link, LinkRelation,
    NewEntry, NewTask, RuleEffect, ScopeRef, ScoredEntry, SupersedeEntry, TargetKind, TaskStatus,
    glob_matches, merge_scoped_hits, normalize_rel_path, redact_secrets, same_owner_tree,
};
use proptest::prelude::*;

fn synthetic_secret_strategy() -> impl Strategy<Value = String> {
    prop_oneof![
        "[A-Za-z0-9]{24,36}".prop_map(|s| format!("sk-ant-api03-{s}")),
        "[A-Za-z0-9]{24,36}".prop_map(|s| format!("sk-proj-{s}")),
        "[a-f0-9]{32,48}".prop_map(|s| format!("sk-or-v1-{s}")),
        "[A-Za-z0-9]{36}".prop_map(|s| format!("ghp_{s}")),
        "[A-Z0-9]{16}".prop_map(|s| format!("AKIA{s}")),
    ]
}

fn kebab_slug_strategy() -> impl Strategy<Value = String> {
    (
        prop_oneof![Just("task"), Just("fact"), Just("rule"), Just("dec")],
        "[a-z]{3,8}",
        "[a-z]{3,8}",
        "[a-z0-9]{3,6}",
    )
        .prop_map(|(prefix, a, b, c)| format!("{prefix}-{a}-{b}-{c}"))
}

fn owner_segment_strategy() -> impl Strategy<Value = String> {
    "[a-z][a-z0-9_-]{1,10}".prop_filter("exclude reserved unassigned label", |s| s != "unassigned")
}

proptest! {
    #![proptest_config(ProptestConfig {
        failure_persistence: None,
        ..ProptestConfig::default()
    })]

    #[test]
    fn redact_secrets_is_idempotent_and_never_panics(input in "\\PC{0,200}") {
        let once = redact_secrets(&input);
        let twice = redact_secrets(&once);
        prop_assert_eq!(once, twice);
    }

    #[test]
    fn redact_secrets_scrubs_provider_tokens_and_preserves_kebab_slugs(
        prefix in "[a-zA-Z0-9 ,.:;]{0,30}",
        secret in synthetic_secret_strategy(),
        slug in kebab_slug_strategy(),
        suffix in "[a-zA-Z0-9 ,.:;]{0,30}",
    ) {
        let combined = format!("{prefix} {secret} ref={slug} {suffix}");
        let redacted = redact_secrets(&combined);

        prop_assert!(
            !redacted.contains(&secret),
            "secret leaked into redacted output: {redacted}"
        );
        prop_assert!(
            redacted.contains(&slug),
            "benign kebab slug was falsely mangled: {slug} not in {redacted}"
        );
        prop_assert_eq!(&redacted, &redact_secrets(&redacted));
    }

    #[test]
    fn normalize_rel_path_and_glob_matches_preserve_invariants(
        raw_path in "[a-zA-Z0-9_./\\\\-]{0,64}",
        raw_glob in "[a-zA-Z0-9_.*?/\\[\\](){}+^$\\\\-]{0,40}",
    ) {
        let norm = normalize_rel_path(&raw_path);
        prop_assert!(!norm.contains('\\'), "backslash survived normalization: {norm}");
        prop_assert!(!norm.starts_with("./"), "leading ./ survived normalization: {norm}");
        prop_assert_eq!(&norm, &normalize_rel_path(&norm), "normalize_rel_path must be idempotent");

        // Arbitrary patterns with regex metacharacters must never panic.
        let _ = glob_matches(&raw_glob, &raw_path);
        if !norm.is_empty() {
            prop_assert!(
                glob_matches("**", &norm),
                "`**` wildcard should match normalized non-empty path {norm}"
            );
        }
    }

    #[test]
    fn same_owner_tree_is_symmetric_and_isolates_siblings(
        root in owner_segment_strategy(),
        child_a in owner_segment_strategy(),
        child_b in owner_segment_strategy(),
    ) {
        let parent_child_a = format!("{root}/{child_a}");
        let parent_child_b = format!("{root}/{child_b}");

        prop_assert!(same_owner_tree(&root, &root));
        prop_assert!(same_owner_tree(&root, &parent_child_a));
        prop_assert_eq!(
            same_owner_tree(&root, &parent_child_a),
            same_owner_tree(&parent_child_a, &root)
        );
        prop_assert_eq!(
            same_owner_tree(&parent_child_a, &parent_child_b),
            child_a == child_b
        );
    }
}

proptest! {
    #![proptest_config(ProptestConfig {
        cases: 32,
        failure_persistence: None,
        ..ProptestConfig::default()
    })]

    #[test]
    fn task_dag_rejects_cycles_and_matches_bfs_staleness_oracle(
        node_count in 3usize..=7usize,
        edge_bits in prop::collection::vec(0u8..3u8, 21..=21),
    ) {
        let store = match KnowledgeStore::open_in_memory() {
            Ok(s) => s,
            Err(e) => {
                prop_assert!(false, "failed to open in-memory store: {e}");
                unreachable!();
            }
        };
        let scope = ScopeRef::project("prop-dag");

        let mut seed_input = NewEntry::new(
            scope.clone(),
            EntryKind::Fact,
            Authority::HumanDecided,
            "Root architecture contract",
            "Version 1 contract text",
        );
        seed_input.source_quote = Some("Root architecture contract quote".to_string());
        let seed_entry = match store.record_entry(seed_input) {
            Ok(e) => e,
            Err(e) => {
                prop_assert!(false, "failed to record seed entry: {e}");
                unreachable!();
            }
        };

        // Build a random acyclic DAG where higher indices may depend on lower indices.
        // Edge codes: 0 = no edge, 1 = Requires, 2 = Uses.
        let mut req_downstream: Vec<Vec<usize>> = vec![Vec::new(); node_count];
        let mut uses_downstream: Vec<Vec<usize>> = vec![Vec::new(); node_count];
        let mut task_ids: Vec<String> = Vec::with_capacity(node_count);
        let mut bit_idx = 0usize;

        for idx in 0..node_count {
            let mut nt = NewTask::new(
                scope.clone(),
                format!("Task {idx}"),
                format!("Spec for task {idx}"),
                format!("Done criteria for task {idx}"),
            );
            nt.id = Some(format!("task-prop-{idx}"));

            if idx == 0 {
                nt.links.push(Link {
                    relation: LinkRelation::Uses,
                    target_kind: TargetKind::Entry,
                    target_ref: seed_entry.id.clone(),
                });
            } else {
                for dep in 0..idx {
                    let code = edge_bits[bit_idx % edge_bits.len()];
                    bit_idx += 1;
                    let rel = match code {
                        1 => {
                            req_downstream[dep].push(idx);
                            Some(LinkRelation::Requires)
                        }
                        2 => {
                            uses_downstream[dep].push(idx);
                            Some(LinkRelation::Uses)
                        }
                        _ => None,
                    };
                    if let Some(relation) = rel {
                        nt.links.push(Link {
                            relation,
                            target_kind: TargetKind::Task,
                            target_ref: task_ids[dep].clone(),
                        });
                    }
                }
            }

            let saved = match store.create_task(nt) {
                Ok(t) => t,
                Err(e) => {
                    prop_assert!(false, "acyclic task creation unexpectedly failed: {}", e);
                    unreachable!();
                }
            };
            task_ids.push(saved.id);
        }

        // Independent BFS oracle over `Requires` edges (cycle detection).
        let mut req_reachable = vec![false; node_count];
        let mut queue = VecDeque::new();
        req_reachable[0] = true;
        queue.push_back(0usize);
        while let Some(cur) = queue.pop_front() {
            for &next in &req_downstream[cur] {
                if !req_reachable[next] {
                    req_reachable[next] = true;
                    queue.push_back(next);
                }
            }
        }

        // Independent BFS oracle over `Uses` edges (transitive evidence staleness).
        let mut uses_reachable = vec![false; node_count];
        uses_reachable[0] = true;
        queue.push_back(0usize);
        while let Some(cur) = queue.pop_front() {
            for &next in &uses_downstream[cur] {
                if !uses_reachable[next] {
                    uses_reachable[next] = true;
                    queue.push_back(next);
                }
            }
        }

        // Every descendant reachable via `Requires` must reject a `Requires` back-edge on node 0.
        for (desc_idx, &is_desc) in req_reachable.iter().enumerate().skip(1) {
            if is_desc {
                let cyclic_links = vec![
                    Link {
                        relation: LinkRelation::Uses,
                        target_kind: TargetKind::Entry,
                        target_ref: seed_entry.id.clone(),
                    },
                    Link {
                        relation: LinkRelation::Requires,
                        target_kind: TargetKind::Task,
                        target_ref: task_ids[desc_idx].clone(),
                    },
                ];
                let err = store.update_task_links(&task_ids[0], cyclic_links);
                prop_assert!(
                    err.is_err(),
                    "cycle-forming requires back-edge task-prop-0 -> task-prop-{} was accepted",
                    desc_idx
                );
                break;
            }
        }

        // Supersede the root entry and verify effective_task_status matches the `Uses`-only BFS oracle.
        let sup_res = store.supersede_entry(
            &seed_entry.id,
            SupersedeEntry {
                title: "Root architecture contract v2".to_string(),
                body: "Version 2 contract text".to_string(),
                ..SupersedeEntry::default()
            },
        );
        prop_assert!(sup_res.is_ok(), "supersede failed: {:?}", sup_res);

        for (idx, tid) in task_ids.iter().enumerate() {
            let task = match store.get_task(tid) {
                Ok(Some(t)) => t,
                other => {
                    prop_assert!(false, "failed to load task {}: {:?}", tid, other);
                    unreachable!();
                }
            };
            let effective = match store.effective_task_status(&task) {
                Ok(st) => st,
                Err(e) => {
                    prop_assert!(false, "effective_task_status failed for {}: {}", tid, e);
                    unreachable!();
                }
            };
            if uses_reachable[idx] {
                prop_assert_eq!(
                    effective,
                    TaskStatus::Stale,
                    "uses-reachable task {} must become Stale after root entry supersession",
                    tid
                );
            } else {
                prop_assert_ne!(
                    effective,
                    TaskStatus::Stale,
                    "uses-unreachable task {} must not become Stale",
                    tid
                );
            }
        }
    }

    #[test]
    fn lease_fence_cas_enforces_strict_monotonic_op_seq_and_epoch_isolation(
        seq_attempts in prop::collection::vec(0u64..12u64, 4..=16),
    ) {
        let store = match KnowledgeStore::open_in_memory() {
            Ok(s) => s,
            Err(e) => {
                prop_assert!(false, "failed to open store: {}", e);
                unreachable!();
            }
        };
        let lease1 = match store.acquire_workstream_lease(
            Some("lease:prop-cas"),
            Some("task-prop-cas"),
            "worker-alpha",
            Some("sess-a"),
            &["src/lib.rs".to_string()],
            600,
        ) {
            Ok(l) => l,
            Err(e) => {
                prop_assert!(false, "acquire failed: {}", e);
                unreachable!();
            }
        };
        prop_assert_eq!(lease1.lease_epoch(), 1);
        prop_assert_eq!(lease1.last_op_seq, 0);

        let mut high_water = 0u64;
        for op_seq in seq_attempts {
            let res = store.verify_and_advance_lease_fence(&LeaseFenceToken {
                lease_id: lease1.lease_id.clone(),
                writer: "worker-alpha".to_string(),
                lease_epoch: lease1.lease_epoch(),
                op_seq,
            });
            if op_seq > high_water {
                prop_assert!(
                    res.is_ok(),
                    "strictly increasing op_seq {} > {} must succeed: {:?}",
                    op_seq,
                    high_water,
                    res
                );
                high_water = op_seq;
            } else {
                prop_assert!(
                    res.is_err(),
                    "non-monotonic op_seq {} <= {} must be rejected",
                    op_seq,
                    high_water
                );
            }
        }

        // Takeover by worker-beta must increment epoch and permanently fence out epoch 1.
        let lease2 = match store.acquire_workstream_lease(
            Some("lease:prop-cas"),
            Some("task-prop-cas"),
            "worker-beta",
            Some("sess-b"),
            &["src/lib.rs".to_string()],
            600,
        ) {
            Ok(l) => l,
            Err(e) => {
                prop_assert!(false, "takeover acquire failed: {}", e);
                unreachable!();
            }
        };
        prop_assert_eq!(lease2.lease_epoch(), 2);
        prop_assert_eq!(lease2.last_op_seq, 0);

        let stale = store.verify_and_advance_lease_fence(&LeaseFenceToken {
            lease_id: lease1.lease_id.clone(),
            writer: "worker-alpha".to_string(),
            lease_epoch: 1,
            op_seq: high_water + 1,
        });
        prop_assert!(stale.is_err(), "stale epoch 1 writer must be rejected after takeover");

        let fresh = store.verify_and_advance_lease_fence(&LeaseFenceToken {
            lease_id: lease2.lease_id,
            writer: "worker-beta".to_string(),
            lease_epoch: 2,
            op_seq: 1,
        });
        prop_assert!(fresh.is_ok(), "fresh epoch 2 writer op_seq=1 must succeed: {:?}", fresh);
    }

    #[test]
    fn merge_scoped_hits_preserves_precedence_shadowing_and_limit(
        base_score in 0.05f64..1.0f64,
        global_damping in 0.2f64..0.9f64,
        sibling_damping in 0.2f64..0.85f64,
        limit in 1usize..8usize,
        shadow_by_tag in any::<bool>(),
    ) {
        let mk_entry = |id: &str, scope: ScopeRef, title: &str, tags: Vec<String>| Entry {
            id: id.to_string(),
            scope,
            kind: EntryKind::Rule,
            status: EntryStatus::Active,
            authority: Authority::HumanDecided,
            title: title.to_string(),
            body: format!("body-{id}"),
            source_quote: None,
            rule_effect: RuleEffect::Guide,
            freeze_paths: false,
            release_when: None,
            always_include: false,
            tags,
            anchors: Vec::new(),
            links: Vec::new(),
            supersedes_id: None,
            open_decision: false,
            created_at: "2026-12-21T00:00:00Z".to_string(),
            updated_at: "2026-12-21T00:00:00Z".to_string(),
        };
        let mk_hit = |entry: Entry, score: f64| ScoredEntry {
            entry,
            score,
            fts_rank: Some(0),
            vector_similarity: Some(0.9),
            lens_boost: 0.0,
        };

        let local_tags = if shadow_by_tag {
            vec!["overrides:global-shadowed".to_string()]
        } else {
            Vec::new()
        };
        let local_override_title = if shadow_by_tag {
            "Local custom override"
        } else {
            "Shared Title Rule"
        };
        let local_e = mk_entry("local-1", ScopeRef::project("proj-a"), local_override_title, local_tags);
        let global_shadowed = mk_entry("global-shadowed", ScopeRef::user(), "Shared Title Rule", Vec::new());
        let global_live = mk_entry("global-live", ScopeRef::user(), "Distinct Global Rule", Vec::new());
        let sib_e = mk_entry("sib-1", ScopeRef::project("proj-b"), "Sibling Contract", Vec::new());

        let merged = merge_scoped_hits(
            vec![mk_hit(local_e.clone(), base_score)],
            &[local_e],
            vec![mk_hit(global_shadowed, base_score), mk_hit(global_live, base_score)],
            global_damping,
            vec![mk_hit(sib_e, base_score)],
            sibling_damping,
            limit,
        );

        prop_assert!(merged.len() <= limit);
        prop_assert!(
            !merged.iter().any(|h| h.entry.id == "global-shadowed"),
            "shadowed global entry must never appear in merged hits"
        );
        prop_assert_eq!(merged[0].entry.id.as_str(), "local-1", "equal-score local hit must rank #1");
        for w in merged.windows(2) {
            prop_assert!(w[0].score >= w[1].score, "merged hits must be strictly descending by score");
        }
    }
}
