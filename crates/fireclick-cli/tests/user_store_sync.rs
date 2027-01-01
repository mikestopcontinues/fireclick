use std::fs;
use std::path::Path;
use std::process::Command;

use serde_json::Value;

fn fc_bin() -> &'static str {
    env!("CARGO_BIN_EXE_fireclick")
}

fn run_fc(home: &Path, fc_home: &Path, cwd: &Path, args: &[&str]) -> (bool, String, String) {
    let out = Command::new(fc_bin())
        .args(args)
        .current_dir(cwd)
        .env("HOME", home)
        .env("FIRECLICK_HOME", fc_home)
        .env("FIRECLICK_DETERMINISTIC_AI", "1")
        .env_remove("FIRECLICK_SUBPROCESS")
        .env_remove("FIRECLICK_HARNESS")
        .env_remove("CLAUDECODE")
        .env_remove("CLAUDE_CODE_SESSION_ID")
        .env_remove("CODEX_SANDBOX")
        .env_remove("CODEX_THREAD_ID")
        .env_remove("GROK_SESSION_ID")
        .env_remove("PI_SESSION_ID")
        .env_remove("ANTIGRAVITY_CONVERSATION_ID")
        .output()
        .expect("spawn fireclick");
    (
        out.status.success(),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

#[test]
fn cli_sync_scope_user_roundtrips_across_two_hosts_and_write_through_exports() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let shared_dir = tmp.path().join("shared");
    fs::create_dir_all(&shared_dir).expect("mkdir shared");
    let shared_jsonl = shared_dir.join("fireclick-user.jsonl");

    // Host A (with `user_projection_path` configured in user config)
    let home_a = tmp.path().join("home-a");
    let fc_home_a = home_a.join(".agents/fireclick");
    let repo_a = tmp.path().join("repo-a");
    fs::create_dir_all(&fc_home_a).expect("mkdir fc_home_a");
    fs::create_dir_all(repo_a.join(".git")).expect("mkdir repo_a");
    fs::write(
        fc_home_a.join("config.toml"),
        format!(
            "user_projection_path = \"{}\"\n[embeddings]\nprovider = \"off\"\n[llm]\nmode = \"off\"\n",
            shared_jsonl.display()
        ),
    )
    .expect("write host-a config");

    // Host B (clean second machine without user_projection_path initially)
    let home_b = tmp.path().join("home-b");
    let fc_home_b = home_b.join(".agents/fireclick");
    let repo_b = tmp.path().join("repo-b");
    fs::create_dir_all(&fc_home_b).expect("mkdir fc_home_b");
    fs::create_dir_all(repo_b.join(".git")).expect("mkdir repo_b");
    fs::write(
        fc_home_b.join("config.toml"),
        "[embeddings]\nprovider = \"off\"\n[llm]\nmode = \"off\"\n",
    )
    .expect("write host-b config");

    // 1. Host B without `--file` or `user_projection_path` fails cleanly with actionable usage error.
    let (ok_missing, _, err_missing) = run_fc(
        &home_b,
        &fc_home_b,
        &repo_b,
        &["sync", "--scope", "user", "--json"],
    );
    assert!(!ok_missing);
    assert!(
        err_missing.contains("user_projection_path") || err_missing.contains("--file"),
        "stderr: {err_missing}"
    );

    // 2. Host A records a user-scoped rule from inside a Git repo -> automatic write-through exports JSONL!
    let (ok_rec, out_rec, err_rec) = run_fc(
        &home_a,
        &fc_home_a,
        &repo_a,
        &[
            "kb",
            "record",
            "--scope",
            "user",
            "--kind",
            "rule",
            "--title",
            "Always run clippy before pushing",
            "--body",
            "Run cargo clippy --workspace --all-targets -- -D warnings before pushing.",
            "--always-include",
            "--json",
        ],
    );
    assert!(ok_rec, "kb record failed: {err_rec}");
    let rec_json: Value = serde_json::from_str(&out_rec).expect("parse record json");
    let rule_id = rec_json["entry"]["id"]
        .as_str()
        .expect("entry id")
        .to_string();
    assert!(
        shared_jsonl.is_file(),
        "write-through must materialize user_projection_path"
    );
    let exported_text = fs::read_to_string(&shared_jsonl).expect("read shared jsonl");
    assert!(exported_text.contains(&rule_id));

    // 3. Host B syncs explicitly via `--scope user --file <shared_jsonl> --json` -> imports Host A's rule!
    let shared_str = shared_jsonl.to_string_lossy().into_owned();
    let (ok_b_sync, out_b_sync, err_b_sync) = run_fc(
        &home_b,
        &fc_home_b,
        &repo_b,
        &["sync", "--scope", "user", "--file", &shared_str, "--json"],
    );
    assert!(ok_b_sync, "host-b sync failed: {err_b_sync}");
    let b_sync_json: Value = serde_json::from_str(&out_b_sync).expect("parse b sync json");
    assert_eq!(b_sync_json["scope"], "user");
    assert_eq!(b_sync_json["imported"]["entries_upserted"], 1);
    assert_eq!(b_sync_json["exported"]["entries_written"], 1);
    assert_eq!(b_sync_json["file_changed"], false);

    // Verify Host B can fetch the synced user entry directly from its local GlobalUser store.
    let (ok_b_get, out_b_get, err_b_get) = run_fc(
        &home_b,
        &fc_home_b,
        &repo_b,
        &["kb", "get", &rule_id, "--json"],
    );
    assert!(ok_b_get, "host-b kb get failed: {err_b_get}");
    assert!(out_b_get.contains("Always run clippy before pushing"));

    // 4. `config set user_projection_path --repo` is refused as user-only.
    let (ok_repo_set, _, err_repo_set) = run_fc(
        &home_b,
        &fc_home_b,
        &repo_b,
        &[
            "config",
            "set",
            "user_projection_path",
            &shared_str,
            "--repo",
        ],
    );
    assert!(!ok_repo_set);
    assert!(
        err_repo_set.contains("user-only"),
        "expected user-only refusal: {err_repo_set}"
    );

    // 5. `config set user_projection_path` into user config succeeds, and Host B syncs without `--file`.
    let (ok_user_set, _, err_user_set) = run_fc(
        &home_b,
        &fc_home_b,
        &repo_b,
        &["config", "set", "user_projection_path", &shared_str],
    );
    assert!(ok_user_set, "config set failed: {err_user_set}");

    let (ok_b_rec, _, err_b_rec) = run_fc(
        &home_b,
        &fc_home_b,
        &repo_b,
        &[
            "kb",
            "record",
            "--scope",
            "user",
            "--kind",
            "decision",
            "--title",
            "Prefer SI metric units",
            "--body",
            "Use SI metric units for engineering metrics.",
            "--json",
        ],
    );
    assert!(ok_b_rec, "host-b kb record failed: {err_b_rec}");

    // Host A syncs with zero flags beyond `--scope user --json` -> picks up Host B's decision!
    let (ok_a_sync, out_a_sync, err_a_sync) = run_fc(
        &home_a,
        &fc_home_a,
        &repo_a,
        &["sync", "--scope", "user", "--json"],
    );
    assert!(ok_a_sync, "host-a sync failed: {err_a_sync}");
    let a_sync_json: Value = serde_json::from_str(&out_a_sync).expect("parse a sync json");
    assert_eq!(a_sync_json["imported"]["entries_upserted"], 1);
    assert_eq!(a_sync_json["exported"]["entries_written"], 2);
}
