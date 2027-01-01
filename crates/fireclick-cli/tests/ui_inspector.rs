use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde_json::{Value, json};
use tempfile::TempDir;

type TestResult = Result<(), Box<dyn std::error::Error>>;

fn bin_path() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_fireclick"))
}

struct CmdOut {
    code: i32,
    stdout: String,
    stderr: String,
}

fn run_cli(
    cwd: &Path,
    fc_home: &Path,
    args: &[&str],
) -> Result<CmdOut, Box<dyn std::error::Error>> {
    let output = Command::new(bin_path())
        .current_dir(cwd)
        .args(args)
        .env("FIRECLICK_HOME", fc_home)
        .env("HOME", fc_home)
        .env("FIRECLICK_DETERMINISTIC_AI", "1")
        .env("FIRECLICK_OFFLINE", "1")
        .env_remove("FIRECLICK_SUBPROCESS")
        .env_remove("FABRIKIT_KB_SUBPROCESS")
        .env_remove("FABRIKIT_PI_KB_SUBPROCESS")
        .env_remove("FIRECLICK_HARNESS")
        .env_remove("CLAUDECODE")
        .env_remove("CLAUDE_CODE_SESSION_ID")
        .env_remove("CODEX_CI")
        .env_remove("CODEX_SANDBOX")
        .env_remove("CODEX_THREAD_ID")
        .env_remove("GROK_SESSION_ID")
        .env_remove("PI_SESSION_ID")
        .env_remove("ANTIGRAVITY_CLI_ALIAS")
        .env_remove("ANTIGRAVITY_CONVERSATION_ID")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()?;

    Ok(CmdOut {
        code: output.status.code().unwrap_or(-1),
        stdout: String::from_utf8_lossy(&output.stdout).to_string(),
        stderr: String::from_utf8_lossy(&output.stderr).to_string(),
    })
}

fn init_git_repo(dir: &Path) -> TestResult {
    fs::create_dir_all(dir)?;
    for args in [
        &["init", "-q", "-b", "master"][..],
        &["config", "user.name", "test-user"][..],
        &["config", "user.email", "test@example.test"][..],
    ] {
        let status = Command::new("git").current_dir(dir).args(args).status()?;
        assert!(status.success());
    }
    Ok(())
}

fn git_commit_all(dir: &Path, msg: &str) -> TestResult {
    let s1 = Command::new("git")
        .current_dir(dir)
        .args(["add", "-A"])
        .status()?;
    assert!(s1.success());
    let s2 = Command::new("git")
        .current_dir(dir)
        .args(["commit", "-q", "--allow-empty", "-m", msg])
        .status()?;
    assert!(s2.success());
    Ok(())
}

#[test]
fn ui_once_and_json_render_entries_stale_blocked_dag_edges_and_redacted_l2_sessions() -> TestResult
{
    let tmp = TempDir::new()?;
    let repo = tmp.path().join("repo");
    let fc_home = tmp.path().join("as-home");
    init_git_repo(&repo)?;

    fs::create_dir_all(repo.join("src"))?;
    fs::write(
        repo.join("src/listener.rs"),
        "pub fn bind_metrics_listener() -> &'static str {\n    \"127.0.0.1:9090\"\n}\n",
    )?;
    git_commit_all(&repo, "seed listener.rs")?;

    // 1. Record anchored L1 rule + active fact.
    let rec_rule = run_cli(
        &repo,
        &fc_home,
        &[
            "kb",
            "record",
            "--id",
            "rule-metrics-loopback",
            "--kind",
            "rule",
            "--title",
            "Metrics listener binds loopback",
            "--body",
            "Always bind metrics HTTP endpoints to 127.0.0.1 and never 0.0.0.0.",
            "--authority",
            "human_decided",
            "--source-quote",
            "Keep metrics strictly on 127.0.0.1.",
            "--rule-effect",
            "block",
            "--tag",
            "networking",
            "--anchor",
            "symbol:src/listener.rs#bind_metrics_listener",
        ],
    )?;
    assert_eq!(rec_rule.code, 0, "stderr: {}", rec_rule.stderr);

    let rec_fact = run_cli(
        &repo,
        &fc_home,
        &[
            "kb",
            "record",
            "--id",
            "fact-wal-sharing",
            "--kind",
            "fact",
            "--title",
            "Worktrees share central SQLite WAL store",
            "--body",
            "Store paths are keyed by git-common-dir for zero binary merge conflicts.",
            "--tag",
            "storage",
        ],
    )?;
    assert_eq!(rec_fact.code, 0, "stderr: {}", rec_fact.stderr);

    // 2. Open an unanswered human decision blocking a release task.
    let open_dec = run_cli(
        &repo,
        &fc_home,
        &[
            "decide",
            "open",
            "--id",
            "dec-signing-format",
            "--title",
            "Select release binary attestation format",
            "--recommended",
            "SHA-256 + GitHub artifact attestation",
            "--option",
            "SHA-256 + GitHub artifact attestation",
            "--option",
            "Minisign offline key",
        ],
    )?;
    assert_eq!(open_dec.code, 0, "stderr: {}", open_dec.stderr);

    // 3. Create tasks exercising stale `uses`, open-decision `requires`, task-to-task `requires`, and ready states.
    let add_stale_candidate = run_cli(
        &repo,
        &fc_home,
        &[
            "task",
            "add",
            "--id",
            "task-audit-listener",
            "--title",
            "Audit metrics listener bind address",
            "--body",
            "Confirm listener obeys loopback rule.",
            "--done-when",
            "Listener test passes",
            "--uses",
            "rule-metrics-loopback",
        ],
    )?;
    assert_eq!(
        add_stale_candidate.code, 0,
        "stderr: {}",
        add_stale_candidate.stderr
    );

    let add_blocked_dec = run_cli(
        &repo,
        &fc_home,
        &[
            "task",
            "add",
            "--id",
            "task-cut-release",
            "--title",
            "Publish attested release tarballs",
            "--body",
            "Build and attest release artifacts.",
            "--done-when",
            "Release workflow succeeds",
            "--requires",
            "dec-signing-format",
        ],
    )?;
    assert_eq!(
        add_blocked_dec.code, 0,
        "stderr: {}",
        add_blocked_dec.stderr
    );

    let add_downstream = run_cli(
        &repo,
        &fc_home,
        &[
            "task",
            "add",
            "--id",
            "task-ship-dashboard",
            "--title",
            "Expose metrics dashboard",
            "--done-when",
            "Dashboard reads audited listener",
            "--requires",
            "task-audit-listener",
        ],
    )?;
    assert_eq!(add_downstream.code, 0, "stderr: {}", add_downstream.stderr);

    let add_ready = run_cli(
        &repo,
        &fc_home,
        &[
            "task",
            "add",
            "--id",
            "task-write-guide",
            "--title",
            "Write TUI keyboard reference",
            "--done-when",
            "Docs committed",
        ],
    )?;
    assert_eq!(add_ready.code, 0, "stderr: {}", add_ready.stderr);

    // 4. Mutate & commit anchored `src/listener.rs` so `rule-metrics-loopback` drifts -> `task-audit-listener` becomes stale!
    fs::write(
        repo.join("src/listener.rs"),
        "pub fn bind_metrics_listener() -> &'static str {\n    \"0.0.0.0:9090\"\n}\n",
    )?;
    git_commit_all(&repo, "mutate anchored listener.rs")?;

    // 5. Ingest a JSONL session transcript containing live-shaped fake secrets + known marker phrase.
    let raw_openai_suffix = "AbCdEfGhIjKlMnOpQrStUvWxYz123456";
    let raw_gh_suffix = "1234567890abcdefghijklmnopqrstuvwxyzABCD";
    let fake_openai_secret = format!("sk-proj-{raw_openai_suffix}");
    let fake_gh_secret = format!("ghp_{raw_gh_suffix}");
    let marker_phrase = "sentinel_quasar_transcript_77";

    let transcript_path = tmp.path().join("session-demo.jsonl");
    let transcript_jsonl = [
        json!({
            "role": "user",
            "content": format!("Investigate {marker_phrase} using {fake_openai_secret} and token {fake_gh_secret}")
        })
        .to_string(),
        json!({
            "role": "assistant",
            "content": format!("Confirmed {marker_phrase}: loopback anchor drifted after listener edit.")
        })
        .to_string(),
    ]
    .join("\n");
    fs::write(&transcript_path, transcript_jsonl)?;

    let transcript_str = transcript_path.to_string_lossy().into_owned();
    let ingest = run_cli(
        &repo,
        &fc_home,
        &[
            "sessions",
            "ingest",
            &transcript_str,
            "--session-id",
            "sess-audit-01",
            "--harness",
            "antigravity",
            "--title",
            "Audit listener drift session",
        ],
    )?;
    assert_eq!(ingest.code, 0, "stderr: {}", ingest.stderr);

    // --- Verify A: Non-TTY invocation without `--once` or `--json` fails cleanly with actionable message ---
    let non_tty = run_cli(&repo, &fc_home, &["ui"])?;
    assert_eq!(non_tty.code, 2, "expected usage exit code 2");
    assert!(
        non_tty
            .stderr
            .contains("interactive TUI requires a TTY (pass `--once`"),
        "unexpected stderr: {}",
        non_tty.stderr
    );
    assert!(non_tty.stderr.contains("--json"));

    // --- Verify B: `fireclick ui --once --tab entries` and `--filter` ---
    let entries_all = run_cli(
        &repo,
        &fc_home,
        &[
            "ui", "--once", "--tab", "entries", "--width", "140", "--height", "40",
        ],
    )?;
    assert_eq!(entries_all.code, 0, "stderr: {}", entries_all.stderr);
    assert!(entries_all.stdout.contains("L1 Entries"));
    assert!(entries_all.stdout.contains("rule-metrics-loopback"));
    assert!(entries_all.stdout.contains("fact-wal-sharing"));
    assert!(entries_all.stdout.contains("dec-signing-format"));
    assert!(entries_all.stdout.contains("[DRIFTED]"));
    assert!(entries_all.stdout.contains("[OPEN DECISION]"));

    let entries_filtered = run_cli(
        &repo,
        &fc_home,
        &[
            "ui", "--once", "--tab", "entries", "--filter", "storage", "--width", "140",
            "--height", "36",
        ],
    )?;
    assert_eq!(
        entries_filtered.code, 0,
        "stderr: {}",
        entries_filtered.stderr
    );
    assert!(entries_filtered.stdout.contains("fact-wal-sharing"));
    assert!(!entries_filtered.stdout.contains("rule-metrics-loopback"));

    // --- Verify C: `fireclick ui --once --tab tasks` renders stale & blocked DAG edges ---
    let tasks_all = run_cli(
        &repo,
        &fc_home,
        &[
            "ui", "--once", "--tab", "tasks", "--width", "140", "--height", "40",
        ],
    )?;
    assert_eq!(tasks_all.code, 0, "stderr: {}", tasks_all.stderr);
    assert!(tasks_all.stdout.contains("[NEEDS YOU / BLOCKED]"));
    assert!(tasks_all.stdout.contains("[STALE]"));
    assert!(tasks_all.stdout.contains("[BLOCKED]"));
    assert!(tasks_all.stdout.contains("[READY]"));
    // First selected task is `task-cut-release` (NeedsYou bucket), showing open-decision blocker edge:
    assert!(
        tasks_all
            .stdout
            .contains("[BLOCKING: open decision] [BLOCKED]")
    );
    assert!(tasks_all.stdout.contains("dec-signing-format"));

    // Filter to `task-audit-listener` to inspect its stale `uses` edge and downstream dependent edge:
    let tasks_stale = run_cli(
        &repo,
        &fc_home,
        &[
            "ui",
            "--once",
            "--tab",
            "tasks",
            "--filter",
            "task-audit-listener",
            "--width",
            "140",
            "--height",
            "42",
        ],
    )?;
    assert_eq!(tasks_stale.code, 0, "stderr: {}", tasks_stale.stderr);
    assert!(
        tasks_stale
            .stdout
            .contains("[STALE: anchor drifted] [DRIFTED]"),
        "expected drifted stale edge in:\n{}",
        tasks_stale.stdout
    );
    assert!(tasks_stale.stdout.contains("rule-metrics-loopback"));
    assert!(
        tasks_stale
            .stdout
            .contains("symbol:src/listener.rs#bind_metrics_listener")
    );
    assert!(tasks_stale.stdout.contains("task-ship-dashboard"));

    // --- Verify D: `fireclick ui --once --tab sessions` & FTS5 `--filter` render redacted turns ---
    let sessions_view = run_cli(
        &repo,
        &fc_home,
        &[
            "ui", "--once", "--tab", "sessions", "--width", "140", "--height", "40",
        ],
    )?;
    assert_eq!(sessions_view.code, 0, "stderr: {}", sessions_view.stderr);
    assert!(sessions_view.stdout.contains("sess-audit-01"));
    assert!(sessions_view.stdout.contains("antigravity"));
    assert!(sessions_view.stdout.contains("#0"));
    assert!(sessions_view.stdout.contains("[USER]"));
    assert!(sessions_view.stdout.contains("#1"));
    assert!(sessions_view.stdout.contains("[ASSISTANT]"));
    assert!(sessions_view.stdout.contains(marker_phrase));
    // Positive control: redaction markers ARE present, and raw secret substrings NEVER appear!
    assert!(
        sessions_view.stdout.contains("[REDACTED:API_KEY]"),
        "expected [REDACTED:API_KEY] in:\n{}",
        sessions_view.stdout
    );
    assert!(
        sessions_view.stdout.contains("[REDACTED:GITHUB_TOKEN]"),
        "expected [REDACTED:GITHUB_TOKEN] in:\n{}",
        sessions_view.stdout
    );
    assert!(!sessions_view.stdout.contains(raw_openai_suffix));
    assert!(!sessions_view.stdout.contains(raw_gh_suffix));
    assert!(!sessions_view.stdout.contains(&fake_openai_secret));
    assert!(!sessions_view.stdout.contains(&fake_gh_secret));

    let sessions_fts = run_cli(
        &repo,
        &fc_home,
        &[
            "ui",
            "--once",
            "--tab",
            "sessions",
            "--filter",
            marker_phrase,
            "--width",
            "140",
            "--height",
            "40",
        ],
    )?;
    assert_eq!(sessions_fts.code, 0, "stderr: {}", sessions_fts.stderr);
    assert!(sessions_fts.stdout.contains("L2 Session Search"));
    assert!(sessions_fts.stdout.contains("[MATCH]"));
    assert!(sessions_fts.stdout.contains(marker_phrase));
    assert!(!sessions_fts.stdout.contains(raw_openai_suffix));
    assert!(!sessions_fts.stdout.contains(raw_gh_suffix));

    // --- Verify E: `fireclick ui --json` structured snapshot ---
    let ui_json_out = run_cli(&repo, &fc_home, &["ui", "--tab", "sessions", "--json"])?;
    assert_eq!(ui_json_out.code, 0, "stderr: {}", ui_json_out.stderr);
    assert!(!ui_json_out.stdout.contains(raw_openai_suffix));
    assert!(!ui_json_out.stdout.contains(raw_gh_suffix));

    let snap: Value = serde_json::from_str(&ui_json_out.stdout)?;
    assert_eq!(snap["active_tab"], "sessions");
    assert_eq!(snap["counts"]["entries"], 3);
    assert_eq!(snap["counts"]["drifted_entries"], 1);
    assert_eq!(snap["counts"]["needs_you"], 1);
    assert_eq!(snap["counts"]["stale"], 1);
    assert_eq!(snap["counts"]["ready"], 1);
    assert_eq!(snap["counts"]["blocked"], 2);
    assert_eq!(snap["counts"]["sessions"], 1);

    let turn0_text = snap["selected_session"]["turns"][0]["content"]
        .as_str()
        .unwrap_or("");
    assert!(turn0_text.contains(marker_phrase));
    assert!(turn0_text.contains("[REDACTED:API_KEY]"));
    assert!(turn0_text.contains("[REDACTED:GITHUB_TOKEN]"));

    // --- Verify F: Default tab falls back to `entries` when `tasks` layer is disabled ---
    let cfg_set = run_cli(
        &repo,
        &fc_home,
        &["config", "set", "layers", "knowledge", "--repo"],
    )?;
    assert_eq!(cfg_set.code, 0, "stderr: {}", cfg_set.stderr);
    let knowledge_only = run_cli(&repo, &fc_home, &["ui", "--json"])?;
    assert_eq!(knowledge_only.code, 0, "stderr: {}", knowledge_only.stderr);
    let ko_snap: Value = serde_json::from_str(&knowledge_only.stdout)?;
    assert_eq!(ko_snap["active_tab"], "entries");

    Ok(())
}

#[test]
fn ui_handles_empty_workspace_superseded_premise_edges_and_invalid_dimensions() -> TestResult {
    let tmp = TempDir::new()?;
    let folder = tmp.path().join("plain-workspace");
    let fc_home = tmp.path().join("as-home");
    fs::create_dir_all(&folder)?;

    // 1. Empty workspace renders cleanly across all tabs without panicking.
    for tab in ["entries", "tasks", "sessions"] {
        let empty_out = run_cli(&folder, &fc_home, &["ui", "--once", "--tab", tab])?;
        assert_eq!(empty_out.code, 0, "stderr: {}", empty_out.stderr);
        assert!(empty_out.stdout.contains("fireclick ui"));
    }

    // 2. Invalid zero dimension exits with usage code 2.
    let zero_width = run_cli(&folder, &fc_home, &["ui", "--once", "--width", "0"])?;
    assert_eq!(zero_width.code, 2);
    assert!(zero_width.stderr.contains("greater than 0"));

    // 3. Superseding an entry marks dependent `uses` task edge `[STALE: superseded]`.
    assert_eq!(
        run_cli(
            &folder,
            &fc_home,
            &[
                "kb",
                "record",
                "--id",
                "fact-api-v1",
                "--kind",
                "fact",
                "--title",
                "API base path v1",
                "--body",
                "All endpoints live under /api/v1.",
            ],
        )?
        .code,
        0
    );
    assert_eq!(
        run_cli(
            &folder,
            &fc_home,
            &[
                "task",
                "add",
                "--id",
                "task-client-sdk",
                "--title",
                "Generate client SDK",
                "--done-when",
                "SDK tests pass",
                "--uses",
                "fact-api-v1",
            ],
        )?
        .code,
        0
    );
    assert_eq!(
        run_cli(
            &folder,
            &fc_home,
            &[
                "kb",
                "supersede",
                "fact-api-v1",
                "--new-id",
                "fact-api-v2",
                "--title",
                "API base path v2",
                "--body",
                "All endpoints moved under /api/v2.",
            ],
        )?
        .code,
        0
    );

    let sup_tasks = run_cli(
        &folder,
        &fc_home,
        &[
            "ui", "--once", "--tab", "tasks", "--width", "130", "--height", "36",
        ],
    )?;
    assert_eq!(sup_tasks.code, 0, "stderr: {}", sup_tasks.stderr);
    assert!(sup_tasks.stdout.contains("[STALE]"));
    assert!(sup_tasks.stdout.contains("[STALE: superseded]"));
    assert!(sup_tasks.stdout.contains("fact-api-v1"));

    Ok(())
}
