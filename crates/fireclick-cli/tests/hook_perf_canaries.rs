use std::alloc::{GlobalAlloc, Layout, System};
use std::fs;
use std::io::Write;
use std::path::Path;
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;

use fc_core::{
    Anchor, Authority, EntryKind, FireclickHome, NewEntry, NewTask, RuleEffect, ScopeRef,
    SqlCounter, SqlSnapshot, TargetKind,
};
use fireclick_cli::hooks::{HookTarget, handle_hook_with_runtime};
use fireclick_cli::runtime::AppRuntime;
use serde_json::json;
use tempfile::TempDir;

struct CountingAlloc;

static ALLOC_COUNT: AtomicUsize = AtomicUsize::new(0);
static ALLOC_BYTES: AtomicUsize = AtomicUsize::new(0);

#[global_allocator]
static GLOBAL_ALLOC: CountingAlloc = CountingAlloc;

unsafe impl GlobalAlloc for CountingAlloc {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        ALLOC_COUNT.fetch_add(1, Ordering::Relaxed);
        ALLOC_BYTES.fetch_add(layout.size(), Ordering::Relaxed);
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) }
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        ALLOC_COUNT.fetch_add(1, Ordering::Relaxed);
        ALLOC_BYTES.fetch_add(layout.size(), Ordering::Relaxed);
        unsafe { System.alloc_zeroed(layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        ALLOC_COUNT.fetch_add(1, Ordering::Relaxed);
        ALLOC_BYTES.fetch_add(new_size, Ordering::Relaxed);
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}

#[derive(Debug, Clone, Copy)]
struct CanaryMetrics {
    allocs: usize,
    alloc_bytes: usize,
    sql: SqlSnapshot,
    elapsed_us: u128,
}

fn measure_with_canaries<F, R>(sql_counter: &SqlCounter, f: F) -> (R, CanaryMetrics)
where
    F: FnOnce() -> R,
{
    sql_counter.reset();
    let start_allocs = ALLOC_COUNT.load(Ordering::SeqCst);
    let start_bytes = ALLOC_BYTES.load(Ordering::SeqCst);
    let t0 = Instant::now();
    let result = f();
    let elapsed_us = t0.elapsed().as_micros();
    let end_allocs = ALLOC_COUNT.load(Ordering::SeqCst);
    let end_bytes = ALLOC_BYTES.load(Ordering::SeqCst);
    let sql = sql_counter.snapshot();
    (
        result,
        CanaryMetrics {
            allocs: end_allocs.saturating_sub(start_allocs),
            alloc_bytes: end_bytes.saturating_sub(start_bytes),
            sql,
            elapsed_us,
        },
    )
}

fn init_git_repo(dir: &Path) -> Result<(), Box<dyn std::error::Error>> {
    fs::create_dir_all(dir)?;
    for args in [
        &["init", "-q", "-b", "master"][..],
        &["config", "user.name", "canary-user"][..],
        &["config", "user.email", "canary@example.test"][..],
    ] {
        let status = Command::new("git").current_dir(dir).args(args).status()?;
        assert!(status.success());
    }
    Ok(())
}

fn git_commit_all(dir: &Path, msg: &str) -> Result<(), Box<dyn std::error::Error>> {
    let s1 = Command::new("git")
        .current_dir(dir)
        .args(["add", "-A"])
        .status()?;
    assert!(s1.success());
    let s2 = Command::new("git")
        .current_dir(dir)
        .args(["commit", "-q", "-m", msg])
        .status()?;
    assert!(s2.success());
    Ok(())
}

fn build_transcript_line(turn_idx: usize) -> String {
    let role = if turn_idx.is_multiple_of(2) {
        "user"
    } else {
        "assistant"
    };
    format!(
        "{{\"role\":\"{role}\",\"content\":\"Turn {turn_idx:04} realistic conversation message covering module boundaries, error handling, and test verification details.\",\"ts\":\"2026-12-19T12:{:02}:{:02}Z\"}}\n",
        (turn_idx / 60) % 60,
        turn_idx % 60
    )
}

/// Single cohesive sequential test so `CountingAlloc` measures exact per-hook allocations
/// with zero cross-thread interference while enforcing deterministic allocation and SQLite-read
/// regression ceilings on `SessionStart`, `PreToolUse`, and 100-turn `O(1)` incremental `Stop`.
#[test]
fn hook_o1_tail_and_alloc_sql_canary_gates() -> Result<(), Box<dyn std::error::Error>> {
    let tmp = TempDir::new()?;
    let fc_home_dir = tmp.path().join("fc-home");
    let repo = tmp.path().join("canary-repo");
    init_git_repo(&repo)?;

    fs::create_dir_all(repo.join("src"))?;
    fs::write(
        repo.join("src/server.rs"),
        "pub fn bind_addr() -> &'static str { \"127.0.0.1:8080\" }\n",
    )?;
    fs::create_dir_all(&fc_home_dir)?;
    // Disable background LLM extraction in trusted user config so Stop/PreToolUse measure pure
    // local SQLite + deterministic guardrail paths.
    fs::write(fc_home_dir.join("config.toml"), "[llm]\nmode = \"off\"\n")?;
    fs::create_dir_all(repo.join(".fireclick"))?;
    fs::write(
        repo.join(".fireclick/config.toml"),
        "layers = [\"knowledge\", \"tasks\", \"workflow\"]\n[projection]\nformat = \"none\"\n\n[embeddings]\nprovider = \"deterministic\"\n",
    )?;
    git_commit_all(&repo, "init canary repo")?;

    let home = FireclickHome::from_path(&fc_home_dir);
    let mut runtime = AppRuntime::open_for_home(&repo, home)?;
    let scope = ScopeRef::project(runtime.config.workspace.project_id.clone());

    // Seed realistic workspace state (rules, facts, and open tasks).
    let mut rule = NewEntry::new(
        scope.clone(),
        EntryKind::Rule,
        Authority::HumanDecided,
        "Bind HTTP listeners exclusively to loopback 127.0.0.1",
        "Never bind to 0.0.0.0 wildcard interfaces in local services.",
    );
    rule.id = Some("rule-loopback-only".to_string());
    rule.source_quote = Some("Always bind to 127.0.0.1 only".to_string());
    rule.rule_effect = RuleEffect::Verify;
    if let Some(a) = Anchor::parse_spec("file:src/server.rs", None) {
        rule.anchors.push(a);
    }
    runtime.store.record_entry(rule)?;

    for i in 0..8usize {
        let mut fact = NewEntry::new(
            scope.clone(),
            EntryKind::Fact,
            Authority::AgentObserved,
            format!("Canary fact {i}"),
            format!("Verified invariant number {i} for server startup and request routing."),
        );
        fact.id = Some(format!("fact-canary-{i}"));
        runtime.store.record_entry(fact)?;
    }

    let mut task = NewTask::new(
        scope,
        "Add healthcheck endpoint to src/server.rs",
        "Expose /healthz on loopback listener.",
        "GET /healthz returns 200 OK",
    );
    task.id = Some("task-canary-health".to_string());
    task.links.push(fc_core::Link {
        relation: fc_core::LinkRelation::Uses,
        target_kind: TargetKind::Entry,
        target_ref: "rule-loopback-only".to_string(),
    });
    runtime.store.create_task(task)?;

    let sql_counter = SqlCounter::global();
    runtime.store.enable_sql_tracing();
    runtime.sessions.enable_sql_tracing();

    let session_id = "canary-sess-01";

    // 1. SessionStart canary gate (full L0 brief render on seeded workspace).
    let session_start_payload = json!({
        "hook_event_name": "SessionStart",
        "cwd": repo,
        "session_id": session_id,
    });
    let (ss_out, ss_m) = measure_with_canaries(sql_counter, || {
        handle_hook_with_runtime(&mut runtime, HookTarget::ClaudeCode, &session_start_payload)
    });
    let ss_text = ss_out?.unwrap_or_default();
    assert!(
        ss_text.contains("rule-loopback-only"),
        "SessionStart must render seeded brief: {ss_text}"
    );
    eprintln!(
        "[canary] SessionStart: allocs={}, alloc_bytes={}, sql={:?}, elapsed_us={}",
        ss_m.allocs, ss_m.alloc_bytes, ss_m.sql, ss_m.elapsed_us
    );
    assert!(
        ss_m.sql.reads <= 30,
        "SessionStart SQL reads exceeded CI ceiling (<= 30): {ss_m:?}"
    );
    // sqlx-sqlite uses a background worker thread + owned SqliteRow buffers (~4.9k allocs at 2.1ms).
    assert!(
        ss_m.allocs <= 6_000,
        "SessionStart heap allocs exceeded CI ceiling (<= 6000): {ss_m:?}"
    );
    assert!(
        ss_m.alloc_bytes <= 512_000,
        "SessionStart heap bytes exceeded CI ceiling (<= 512KB): {ss_m:?}"
    );

    // 2. PreToolUse canary gate (compliant edit on guarded path with deterministic AI).
    let pre_tool_payload = json!({
        "hook_event_name": "PreToolUse",
        "cwd": repo,
        "session_id": session_id,
        "tool_name": "Edit",
        "tool_input": {
            "file_path": "src/server.rs",
            "old_string": "127.0.0.1:8080",
            "new_string": "127.0.0.1:8081"
        }
    });
    let (pre_out, pre_m) = measure_with_canaries(sql_counter, || {
        handle_hook_with_runtime(&mut runtime, HookTarget::ClaudeCode, &pre_tool_payload)
    });
    assert!(pre_out.is_ok());
    eprintln!(
        "[canary] PreToolUse: allocs={}, alloc_bytes={}, sql={:?}, elapsed_us={}",
        pre_m.allocs, pre_m.alloc_bytes, pre_m.sql, pre_m.elapsed_us
    );
    assert!(
        pre_m.sql.reads <= 10,
        "PreToolUse SQL reads exceeded CI ceiling (<= 10): {pre_m:?}"
    );
    assert!(
        pre_m.allocs <= 600,
        "PreToolUse heap allocs exceeded CI ceiling (<= 600): {pre_m:?}"
    );
    assert!(
        pre_m.alloc_bytes <= 64_000,
        "PreToolUse heap bytes exceeded CI ceiling (<= 64KB): {pre_m:?}"
    );

    // 3. Stop O(1) incremental tail canary gate: compare 1-turn delta at N=10 vs N=100+ turns!
    let stop_session_id = "canary-stop-sess-01";
    let transcript_path = tmp.path().join("canary-transcript.jsonl");
    let mut seed_10 = String::new();
    for i in 0..10usize {
        seed_10.push_str(&build_transcript_line(i));
    }
    fs::write(&transcript_path, &seed_10)?;

    let stop_payload = json!({
        "hook_event_name": "Stop",
        "cwd": repo,
        "session_id": stop_session_id,
        "transcript_path": transcript_path,
    });
    // Initial ingestion of first 10 turns to prime cursor.
    let _ = handle_hook_with_runtime(&mut runtime, HookTarget::ClaudeCode, &stop_payload)?;
    assert_eq!(runtime.sessions.session_turn_count(stop_session_id)?, 10);

    // Append turn 10 (1 new line) and measure baseline delta cost at N=10.
    let delta_at_10 = build_transcript_line(10);
    {
        let mut f = fs::OpenOptions::new().append(true).open(&transcript_path)?;
        f.write_all(delta_at_10.as_bytes())?;
    }
    let (stop10_out, stop10_m) = measure_with_canaries(sql_counter, || {
        handle_hook_with_runtime(&mut runtime, HookTarget::ClaudeCode, &stop_payload)
    });
    assert!(stop10_out.is_ok());
    assert_eq!(runtime.sessions.session_turn_count(stop_session_id)?, 11);

    // Append 90 more turns (101 turns total) and advance cursor once.
    {
        let mut f = fs::OpenOptions::new().append(true).open(&transcript_path)?;
        for i in 11..101usize {
            f.write_all(build_transcript_line(i).as_bytes())?;
        }
    }
    let _ = handle_hook_with_runtime(&mut runtime, HookTarget::ClaudeCode, &stop_payload)?;
    assert_eq!(runtime.sessions.session_turn_count(stop_session_id)?, 101);
    let cursor_before_101 = runtime
        .sessions
        .get_tail_cursor(stop_session_id, &transcript_path)?
        .ok_or("missing persisted tail cursor at turn 101")?;

    // Append turn 101 (1 new line) on the 100+-turn transcript and measure O(1) incremental Stop!
    let delta_at_101 = build_transcript_line(101);
    {
        let mut f = fs::OpenOptions::new().append(true).open(&transcript_path)?;
        f.write_all(delta_at_101.as_bytes())?;
    }
    let (stop101_out, stop101_m) = measure_with_canaries(sql_counter, || {
        handle_hook_with_runtime(&mut runtime, HookTarget::ClaudeCode, &stop_payload)
    });
    assert!(stop101_out.is_ok());
    assert_eq!(runtime.sessions.session_turn_count(stop_session_id)?, 102);

    let cursor_after_101 = runtime
        .sessions
        .get_tail_cursor(stop_session_id, &transcript_path)?
        .ok_or("missing persisted tail cursor at turn 102")?;
    assert_eq!(
        cursor_after_101.byte_offset - cursor_before_101.byte_offset,
        delta_at_101.len() as u64,
        "Byte cursor must advance by exact delta line length"
    );

    // Unchanged-file Stop fast-path canary.
    let (noop_out, noop_m) = measure_with_canaries(sql_counter, || {
        handle_hook_with_runtime(&mut runtime, HookTarget::ClaudeCode, &stop_payload)
    });
    assert!(noop_out.is_ok());

    eprintln!(
        "[canary] Stop@10+1:  allocs={}, alloc_bytes={}, sql={:?}, elapsed_us={}",
        stop10_m.allocs, stop10_m.alloc_bytes, stop10_m.sql, stop10_m.elapsed_us
    );
    eprintln!(
        "[canary] Stop@101+1: allocs={}, alloc_bytes={}, sql={:?}, elapsed_us={}",
        stop101_m.allocs, stop101_m.alloc_bytes, stop101_m.sql, stop101_m.elapsed_us
    );
    eprintln!(
        "[canary] Stop@noop:  allocs={}, alloc_bytes={}, sql={:?}, elapsed_us={}",
        noop_m.allocs, noop_m.alloc_bytes, noop_m.sql, noop_m.elapsed_us
    );

    // Prove strict O(1) scaling independent of transcript length (N=10 vs N=101):
    assert_eq!(
        stop101_m.sql.reads, stop10_m.sql.reads,
        "Stop SQLite reads must be strictly O(1) constant between 10-turn and 101-turn transcripts"
    );
    assert_eq!(
        stop101_m.sql.writes, stop10_m.sql.writes,
        "Stop SQLite writes must be strictly O(1) constant between 10-turn and 101-turn transcripts"
    );
    assert!(
        stop101_m.allocs <= stop10_m.allocs + 32,
        "Stop heap allocations must remain flat O(1) between 10-turn ({}) and 101-turn ({}) transcripts",
        stop10_m.allocs,
        stop101_m.allocs
    );
    assert!(
        stop101_m.alloc_bytes <= stop10_m.alloc_bytes + 4_096,
        "Stop heap bytes must remain flat O(1) between 10-turn ({}) and 101-turn ({}) transcripts",
        stop10_m.alloc_bytes,
        stop101_m.alloc_bytes
    );

    // Tight deterministic CI ceilings for 100+-turn incremental Stop:
    assert!(
        stop101_m.sql.reads <= 12,
        "Stop SQL reads exceeded CI ceiling (<= 12): {stop101_m:?}"
    );
    assert!(
        stop101_m.sql.writes <= 8,
        "Stop SQL writes exceeded CI ceiling (<= 8): {stop101_m:?}"
    );
    // sqlx-sqlite baseline on Stop@101+1 is ~392 allocs / ~35KB at ~0.41ms (<3ms ceiling unchanged).
    assert!(
        stop101_m.allocs <= 500,
        "Stop heap allocs exceeded CI ceiling (<= 500): {stop101_m:?}"
    );
    assert!(
        stop101_m.alloc_bytes <= 48_000,
        "Stop heap bytes exceeded CI ceiling (<= 48KB): {stop101_m:?}"
    );
    assert!(
        noop_m.sql.reads <= 6
            && noop_m.sql.writes == 0
            && noop_m.allocs <= 180
            && noop_m.alloc_bytes <= 12_288,
        "Unchanged transcript Stop fast-path exceeded tight CI ceiling: {noop_m:?}"
    );

    // Under optimized release builds, enforce the <3ms flat O(1) latency ceiling directly.
    #[cfg(not(debug_assertions))]
    assert!(
        stop101_m.elapsed_us < 3_000,
        "Release 100-turn incremental Stop exceeded <3ms flat O(1) ceiling: {} us",
        stop101_m.elapsed_us
    );

    // 4. Populated global user store canary: verify SessionStart brief merge + PreToolUse global
    //    guardrail check stay fast and well-bounded when `stores/user/store.db` is active.
    {
        let user_store = runtime.open_user_store_rw()?;
        let mut g_rule = NewEntry::new(
            ScopeRef::user(),
            EntryKind::Rule,
            Authority::HumanDecided,
            "Never hardcode production secrets in source files",
            "Always read API credentials from keychain or env rather than literal strings.",
        );
        g_rule.id = Some("rule-global-no-secrets".to_string());
        g_rule.source_quote = Some("Never hardcode secrets in source files".to_string());
        g_rule.rule_effect = RuleEffect::Verify;
        g_rule.always_include = true;
        user_store.record_entry(g_rule)?;
        for i in 0..8usize {
            let mut gf = NewEntry::new(
                ScopeRef::user(),
                EntryKind::Fact,
                Authority::HumanStated,
                format!("Global engineering preference {i}"),
                format!("Use strict typing and explicit error handling across workspace {i}."),
            );
            gf.id = Some(format!("fact-global-{i}"));
            gf.source_quote = Some(format!("Global preference quote {i}"));
            user_store.record_entry(gf)?;
        }
    }

    let ss_global_payload = json!({
        "hook_event_name": "SessionStart",
        "cwd": repo,
        "session_id": "canary-sess-global-01",
    });
    let (ss_g_out, ss_g_m) = measure_with_canaries(sql_counter, || {
        handle_hook_with_runtime(&mut runtime, HookTarget::ClaudeCode, &ss_global_payload)
    });
    let ss_g_text = ss_g_out?.unwrap_or_default();
    assert!(
        ss_g_text.contains("## Global Memory") && ss_g_text.contains("rule-global-no-secrets"),
        "SessionStart must include ## Global Memory when user store is populated: {ss_g_text}"
    );
    eprintln!(
        "[canary] SessionStart+Global: allocs={}, alloc_bytes={}, sql={:?}, elapsed_us={}",
        ss_g_m.allocs, ss_g_m.alloc_bytes, ss_g_m.sql, ss_g_m.elapsed_us
    );
    assert!(
        ss_g_m.sql.reads <= 36,
        "SessionStart+Global SQL reads exceeded CI ceiling (<= 36): {ss_g_m:?}"
    );

    let (pre_g_out, pre_g_m) = measure_with_canaries(sql_counter, || {
        handle_hook_with_runtime(&mut runtime, HookTarget::ClaudeCode, &pre_tool_payload)
    });
    assert!(pre_g_out.is_ok());
    eprintln!(
        "[canary] PreToolUse+Global: allocs={}, alloc_bytes={}, sql={:?}, elapsed_us={}",
        pre_g_m.allocs, pre_g_m.alloc_bytes, pre_g_m.sql, pre_g_m.elapsed_us
    );
    assert!(
        pre_g_m.sql.reads <= 10,
        "PreToolUse+Global SQL reads exceeded CI ceiling (<= 10): {pre_g_m:?}"
    );

    Ok(())
}
