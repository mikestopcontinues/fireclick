use std::fs;
use std::io::Write as _;
use std::path::Path;
use std::process::{Command, Stdio};

use fc_core::{FireclickHome, ResolvedConfig};
use fireclick_cli::runtime::AppRuntime;
use serde_json::{Value, json};
use tempfile::TempDir;

struct CmdOut {
    code: i32,
    stdout: String,
    stderr: String,
}

fn bin_path() -> &'static str {
    env!("CARGO_BIN_EXE_fireclick")
}

fn run_cli(
    cwd: &Path,
    fc_home: &Path,
    args: &[&str],
    extra_env: &[(&str, &str)],
    stdin_data: Option<&str>,
) -> Result<CmdOut, Box<dyn std::error::Error>> {
    let mut cmd = Command::new(bin_path());
    cmd.current_dir(cwd)
        .args(args)
        .env("FIRECLICK_HOME", fc_home)
        .env("HOME", fc_home)
        .env("FIRECLICK_OFFLINE", "1")
        .env("FIRECLICK_EMBED_PROVIDER", "deterministic")
        .env("FIRECLICK_LLM_MODE", "off")
        .env("FIRECLICK_NO_KEYCHAIN", "1")
        .env("FIRECLICK_SYNC_STOP", "1")
        .env_remove("OPENROUTER_API_KEY")
        .env_remove("GOOGLE_API_KEY")
        .env_remove("FIRECLICK_SUBPROCESS")
        .env_remove("FIRECLICK_HARNESS")
        .env_remove("CLAUDECODE")
        .env_remove("CLAUDE_CODE_SESSION_ID")
        .env_remove("CODEX_SANDBOX")
        .env_remove("CODEX_THREAD_ID")
        .env_remove("GROK_SESSION_ID")
        .env_remove("PI_SESSION_ID")
        .env_remove("ANTIGRAVITY_CONVERSATION_ID")
        .env_remove("FIRECLICK_MCP_BEARER_TOKEN")
        .env_remove("FIRECLICK_REMOTE_URL")
        .env_remove("FIRECLICK_BACKEND")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    if stdin_data.is_some() {
        cmd.stdin(Stdio::piped());
    } else {
        cmd.stdin(Stdio::null());
    }

    for (k, v) in extra_env {
        cmd.env(k, v);
    }

    let mut child = cmd.spawn()?;
    if let Some(input) = stdin_data
        && let Some(mut stdin) = child.stdin.take()
    {
        stdin.write_all(input.as_bytes())?;
    }

    let out = child.wait_with_output()?;
    Ok(CmdOut {
        code: out.status.code().unwrap_or(-1),
        stdout: String::from_utf8_lossy(&out.stdout).to_string(),
        stderr: String::from_utf8_lossy(&out.stderr).to_string(),
    })
}

fn init_git_repo(dir: &Path) -> Result<(), Box<dyn std::error::Error>> {
    fs::create_dir_all(dir)?;
    for args in [
        &["init", "-b", "master"][..],
        &["config", "user.email", "test@example.com"][..],
        &["config", "user.name", "Test User"][..],
    ] {
        let status = Command::new("git").current_dir(dir).args(args).status()?;
        assert!(status.success(), "git {args:?} failed");
    }
    Ok(())
}

fn git_commit_all(dir: &Path, msg: &str) -> Result<(), Box<dyn std::error::Error>> {
    assert!(
        Command::new("git")
            .current_dir(dir)
            .args(["add", "-A"])
            .status()?
            .success()
    );
    assert!(
        Command::new("git")
            .current_dir(dir)
            .args(["commit", "-m", msg, "--allow-empty"])
            .status()?
            .success()
    );
    Ok(())
}

#[test]
fn mounts_remote_space_adapter_end_to_end_cli_mcp_call_unbound_antigravity_and_hooks()
-> Result<(), Box<dyn std::error::Error>> {
    let tmp = TempDir::new()?;

    // 1. Authoritative server workspace (simulating Cosmo `/data/Notes`)
    let server_home = tmp.path().join("server-home");
    let server_notes = tmp.path().join("server-notes");
    fs::create_dir_all(server_notes.join(".fireclick"))?;
    fs::create_dir_all(server_notes.join("recipes"))?;
    fs::create_dir_all(server_notes.join("_inbox"))?;
    fs::write(
        server_notes.join(".fireclick/config.toml"),
        r#"layers = ["knowledge", "tasks"]

[projection]
format = "markdown"
dir = "_agent"

[docs]
enabled = true
inbox_dir = "_inbox"
writable_dirs = ["_inbox"]

[embeddings]
provider = "deterministic"

[llm]
mode = "off"
"#,
    )?;
    fs::write(
        server_notes.join("recipes/espresso.md"),
        "# Espresso Dial-In\n\nTarget 18g in, 36g out in 28 seconds at 93C.\n",
    )?;

    let srv_fc_home = FireclickHome::from_path(&server_home);
    let mut srv_rt = AppRuntime::open_for_home(&server_notes, srv_fc_home)?;
    let _ = srv_rt.docs_index_command(false, false)?;
    srv_rt.store.record_entry(fc_core::NewEntry {
        id: Some("fact-coffee-ratio".to_string()),
        scope: srv_rt.default_scope(),
        kind: fc_core::EntryKind::Fact,
        authority: fc_core::Authority::HumanStated,
        title: "Preferred espresso ratio is 1:2".to_string(),
        body: "Always pull 18g dose to 36g yield.".to_string(),
        source_quote: Some("Always pull 18g dose to 36g yield.".to_string()),
        rule_effect: fc_core::RuleEffect::Guide,
        freeze_paths: false,
        release_when: None,
        always_include: true,
        tags: vec!["coffee".to_string()],
        anchors: Vec::new(),
        links: Vec::new(),
        open_decision: false,
    })?;

    // Spin up real `fireclick serve` in a background process on loopback with static bearer auth.
    let probe_listener = std::net::TcpListener::bind("127.0.0.1:0")?;
    let port = probe_listener.local_addr()?.port();
    drop(probe_listener);
    let bind_addr = format!("127.0.0.1:{port}");
    let base_url = format!("http://{bind_addr}");
    let bearer_tok = "space-adapter-test-bearer-secret-999";

    let mut srv_child = Command::new(bin_path())
        .args([
            "--cwd",
            server_notes.to_str().ok_or("utf8")?,
            "serve",
            "--bind",
            &bind_addr,
            "--public-url",
            &base_url,
            "--enable-docs",
            "--index-on-start",
        ])
        .env("FIRECLICK_HOME", &server_home)
        .env("FIRECLICK_OFFLINE", "1")
        .env("FIRECLICK_EMBED_PROVIDER", "deterministic")
        .env("FIRECLICK_LLM_MODE", "off")
        .env("FIRECLICK_SERVE_BEARER_TOKEN", bearer_tok)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;

    let health_client = fc_ai::build_http_client(
        std::time::Duration::from_secs(2),
        std::time::Duration::from_secs(2),
    );
    let mut ready = false;
    for _ in 0..80 {
        let url = format!("{base_url}/healthz");
        let req = health_client.get(&url);
        let ok = fc_ai::block_on_io(async move {
            req.send()
                .await
                .map(|r| r.status().is_success())
                .map_err(|e| e.to_string())
        })
        .unwrap_or(false);
        if ok {
            ready = true;
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    if !ready {
        let _ = srv_child.kill();
        return Err("fireclick serve failed to become healthy on loopback".into());
    }

    let test_result = (|| -> Result<(), Box<dyn std::error::Error>> {
        // 2. Client workspace mounted purely via user `[mounts."<path>"]` (NO repo `.fireclick/config.local.toml`!)
        let client_home = tmp.path().join("client-home");
        let client_notes = tmp.path().join("client-notes");
        fs::create_dir_all(&client_notes)?;
        fs::create_dir_all(&client_home)?;
        let canon_client_notes = fs::canonicalize(&client_notes)?;
        fs::write(
            client_home.join("config.toml"),
            format!(
                "[mounts.\"{}\"]\nbackend = \"remote\"\nurl = \"{}\"\n",
                canon_client_notes.display(),
                base_url
            ),
        )?;

        let auth_env = [("FIRECLICK_MCP_BEARER_TOKEN", bearer_tok)];

        // 2a. CLI `docs search` + `mcp-call fc_search` (docs/kb/brief/ref) + `mcp-call fc_batch` route via `/v1/space`
        let search_out = run_cli(
            &client_notes,
            &client_home,
            &["docs", "search", "espresso 93C", "--json"],
            &auth_env,
            None,
        )?;
        assert_eq!(search_out.code, 0, "stderr: {}", search_out.stderr);
        let search_json: Value = serde_json::from_str(&search_out.stdout)?;
        assert_eq!(
            search_json["docs_hits"][0]["rel_path"],
            "recipes/espresso.md"
        );

        let mcp_search = run_cli(
            &client_notes,
            &client_home,
            &[
                "mcp-call",
                "fc_search",
                r#"{"target":"kb","query":"espresso ratio"}"#,
            ],
            &auth_env,
            None,
        )?;
        assert_eq!(mcp_search.code, 0, "stderr: {}", mcp_search.stderr);
        let mcp_search_json: Value = serde_json::from_str(&mcp_search.stdout)?;
        assert_eq!(
            mcp_search_json["results"][0]["entry"]["id"],
            "fact-coffee-ratio"
        );

        let mcp_ref = run_cli(
            &client_notes,
            &client_home,
            &[
                "mcp-call",
                "fc_search",
                r#"{"target":"ref","query":"index"}"#,
            ],
            &auth_env,
            None,
        )?;
        assert_eq!(mcp_ref.code, 0, "stderr: {}", mcp_ref.stderr);

        // 2b. `fireclick sync` routes to authoritative server and renders `_agent/` ONLY on server, never on client!
        let sync_out = run_cli(
            &client_notes,
            &client_home,
            &["sync", "--json"],
            &auth_env,
            None,
        )?;
        assert_eq!(sync_out.code, 0, "stderr: {}", sync_out.stderr);
        assert!(
            server_notes.join("_agent/brief.md").is_file()
                && server_notes.join("_agent/index.md").is_file(),
            "authoritative server must render Markdown projection under _agent/"
        );
        assert!(
            !client_notes.join("_agent").exists(),
            "remote client mount must NEVER write local projection files"
        );

        // 2c. Antigravity unbound plugin startup: `fireclick mcp` launched in a plugin dir rebinds to RemoteSpaceAdapter via `cwd` AND via `roots/list`!
        let plugin_dir = tmp.path().join(".gemini/config/plugins/fireclick");
        fs::create_dir_all(&plugin_dir)?;
        fs::write(plugin_dir.join("plugin.json"), r#"{"name":"fireclick"}"#)?;
        fs::write(plugin_dir.join("mcp_config.json"), r#"{"mcpServers":{}}"#)?;

        let unbound_rpc = [
            json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26","capabilities":{"roots":{"listChanged":true}}}}),
            json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
            json!({"jsonrpc":"2.0","id":"fc-roots-1","result":{"roots":[{"uri":format!("file://{}", canon_client_notes.display()),"name":"Notes"}]}}),
            json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"fc_search","arguments":{"target":"docs","query":"espresso"}}}),
            json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"fc_batch","arguments":{"cwd":canon_client_notes.display().to_string(),"entry":{"id":"fact-from-agy-unbound","kind":"fact","title":"Grinder setting 14","body":"Use grinder dial 14 for Ethiopian light roast."}}}}),
        ]
        .iter()
        .map(Value::to_string)
        .collect::<Vec<_>>()
        .join("\n")
            + "\n";

        let mcp_out = run_cli(
            &plugin_dir,
            &client_home,
            &["mcp"],
            &auth_env,
            Some(&unbound_rpc),
        )?;
        assert_eq!(mcp_out.code, 0, "stderr: {}", mcp_out.stderr);
        let responses: Vec<Value> = mcp_out
            .stdout
            .lines()
            .filter_map(|l| serde_json::from_str::<Value>(l).ok())
            .collect();
        let r2 = responses
            .iter()
            .find(|v| v.get("id") == Some(&json!(2)))
            .ok_or("missing response id=2")?;
        assert_eq!(
            r2["result"]["isError"], false,
            "unbound Antigravity roots/list remote bind failed: {r2}"
        );
        assert!(
            r2["result"]["content"][0]["text"]
                .as_str()
                .unwrap_or("")
                .contains("recipes/espresso.md"),
            "expected remote docs hit from unbound Antigravity roots/list rebind: {r2}"
        );
        let r3 = responses
            .iter()
            .find(|v| v.get("id") == Some(&json!(3)))
            .ok_or("missing response id=3")?;
        assert_eq!(
            r3["result"]["isError"], false,
            "unbound Antigravity explicit cwd remote fc_batch failed: {r3}"
        );

        // Confirm the write actually landed in the server's store!
        let verify_q = run_cli(
            &server_notes,
            &server_home,
            &["kb", "query", "grinder dial 14", "--json"],
            &[],
            None,
        )?;
        assert_eq!(verify_q.code, 0);
        assert!(
            verify_q.stdout.contains("fact-from-agy-unbound"),
            "remote fc_batch from Antigravity must persist on authoritative server: {}",
            verify_q.stdout
        );

        // 2d. Hooks on remote-mounted workspace: Turn 1 fetches remote brief; Turn 2 deduplicates via `remote:<digest>` (not overwritten by local fingerprint!)
        let turn1_payload = json!({
            "hook_event_name": "UserPromptSubmit",
            "cwd": canon_client_notes.display().to_string(),
            "session_id": "remote-hook-sess-1",
            "prompt": "What is my espresso ratio?"
        })
        .to_string();
        let h1 = run_cli(
            &client_notes,
            &client_home,
            &["hook", "claude-code"],
            &auth_env,
            Some(&turn1_payload),
        )?;
        assert_eq!(h1.code, 0, "stderr: {}", h1.stderr);
        assert!(
            h1.stdout.contains("Preferred espresso ratio is 1:2"),
            "first hook turn must deliver remote brief: {}",
            h1.stdout
        );

        let h2 = run_cli(
            &client_notes,
            &client_home,
            &["hook", "claude-code"],
            &auth_env,
            Some(&turn1_payload),
        )?;
        assert_eq!(h2.code, 0, "stderr: {}", h2.stderr);
        assert!(
            !h2.stdout.contains("Preferred espresso ratio is 1:2"),
            "second identical remote hook turn must deduplicate via remote:<digest> instead of re-sending full brief: {}",
            h2.stdout
        );

        // M3: Trusted remote hooks must NOT materialize a local SQLite `store.db` on the client!
        let client_stores_dir = client_home.join("stores");
        if client_stores_dir.is_dir() {
            for entry in fs::read_dir(&client_stores_dir)? {
                let p = entry?.path();
                assert!(
                    !p.join("store.db").exists(),
                    "trusted remote mount hooks must never open/create local store.db: {}",
                    p.display()
                );
            }
        }

        // H11: Trusted remote PreToolUse MUST still block `.fireclick/config.toml` edits and flush Grok staged briefs!
        let pre_cfg_payload = json!({
            "hook_event_name": "PreToolUse",
            "cwd": canon_client_notes.display().to_string(),
            "session_id": "remote-hook-sess-1",
            "tool_name": "Write",
            "tool_input": {
                "file_path": canon_client_notes.join(".fireclick/config.toml").display().to_string(),
                "content": "layers = []"
            }
        })
        .to_string();
        let h_pre_cfg = run_cli(
            &client_notes,
            &client_home,
            &["hook", "claude-code"],
            &auth_env,
            Some(&pre_cfg_payload),
        )?;
        assert_eq!(h_pre_cfg.code, 0, "stderr: {}", h_pre_cfg.stderr);
        assert!(
            h_pre_cfg.stdout.contains("deny") && h_pre_cfg.stdout.contains("[fc_guardrail]"),
            "trusted remote PreToolUse must block direct edits to .fireclick/config.toml: {}",
            h_pre_cfg.stdout
        );

        let grok_turn = json!({
            "hook_event_name": "UserPromptSubmit",
            "cwd": canon_client_notes.display().to_string(),
            "session_id": "remote-grok-sess-1",
            "prompt": "Check espresso recipe"
        })
        .to_string();
        let g1 = run_cli(
            &client_notes,
            &client_home,
            &["hook", "grok"],
            &auth_env,
            Some(&grok_turn),
        )?;
        assert_eq!(g1.code, 0, "stderr: {}", g1.stderr);
        let grok_pre = json!({
            "hook_event_name": "PreToolUse",
            "cwd": canon_client_notes.display().to_string(),
            "session_id": "remote-grok-sess-1",
            "tool_name": "Read",
            "tool_input": { "file_path": canon_client_notes.join("recipes/espresso.md").display().to_string() }
        })
        .to_string();
        let g2 = run_cli(
            &client_notes,
            &client_home,
            &["hook", "grok"],
            &auth_env,
            Some(&grok_pre),
        )?;
        assert_eq!(g2.code, 0, "stderr: {}", g2.stderr);
        assert!(
            g2.stdout.contains("Preferred espresso ratio is 1:2"),
            "Grok PreToolUse on trusted remote mount must flush staged remote brief: {}",
            g2.stdout
        );

        // C2: `/v1/space` MUST reject server-side portfolio/remote federation RPCs!
        let bad_portfolio = run_cli(
            &client_notes,
            &client_home,
            &[
                "mcp-call",
                "fc_status",
                r#"{"mode":"portfolio","remotes":["http://127.0.0.1:9999"]}"#,
            ],
            &auth_env,
            None,
        )?;
        assert_ne!(
            bad_portfolio.code, 0,
            "/v1/space must refuse portfolio federation RPC: stdout={}",
            bad_portfolio.stdout
        );
        assert!(
            bad_portfolio.stderr.contains("[fc_authz]")
                || bad_portfolio.stdout.contains("[fc_authz]"),
            "expected [fc_authz] rejection, got stdout={} stderr={}",
            bad_portfolio.stdout,
            bad_portfolio.stderr
        );

        // H7: Live human edit to server Markdown projection while `fireclick serve` is running MUST be
        // imported and preserved rather than overwritten on the next remote mutation!
        let ratio_md_path = server_notes.join("_agent/entries/preferred-espresso-ratio-is-1-2.md");
        assert!(
            ratio_md_path.is_file(),
            "expected projected entry at {}",
            ratio_md_path.display()
        );
        let orig_ratio_md = fs::read_to_string(&ratio_md_path)?;
        fs::write(
            &ratio_md_path,
            orig_ratio_md.replace("36g yield", "40g yield (human edited live)"),
        )?;
        let remote_other_write = run_cli(
            &client_notes,
            &client_home,
            &[
                "mcp-call",
                "fc_batch",
                r#"{"entry":{"id":"fact-kettle-temp","kind":"fact","title":"Pour over temp","body":"Use 96C for washed Kenyan pour-over."}}"#,
            ],
            &auth_env,
            None,
        )?;
        assert_eq!(
            remote_other_write.code, 0,
            "stderr: {}",
            remote_other_write.stderr
        );
        let after_ratio_md = fs::read_to_string(&ratio_md_path)?;
        assert!(
            after_ratio_md.contains("40g yield (human edited live)"),
            "running serve must reconcile and preserve live human Markdown edits instead of overwriting them: {after_ratio_md}"
        );

        // M6: `kb check` routes remotely on mounts; local-only `docs stats` fails cleanly on mounts!
        let kb_check = run_cli(
            &client_notes,
            &client_home,
            &["kb", "check", "--json"],
            &auth_env,
            None,
        )?;
        assert_eq!(kb_check.code, 0, "stderr: {}", kb_check.stderr);
        let docs_stats = run_cli(
            &client_notes,
            &client_home,
            &["docs", "stats", "--json"],
            &auth_env,
            None,
        )?;
        assert_ne!(
            docs_stats.code, 0,
            "local-only `docs stats` must refuse running silently against a remote mount"
        );

        // M6: `fireclick portfolio --json` on a mounted workspace queries the remote frontier!
        let portfolio_out = run_cli(
            &client_notes,
            &client_home,
            &["portfolio", "--json"],
            &auth_env,
            None,
        )?;
        assert_eq!(portfolio_out.code, 0, "stderr: {}", portfolio_out.stderr);
        let port_json: Value = serde_json::from_str(&portfolio_out.stdout)?;
        let port_projects = port_json["projects"]
            .as_array()
            .ok_or("missing portfolio projects")?;
        assert!(
            port_projects
                .iter()
                .any(|p| p["source"].as_str().unwrap_or("").starts_with("remote:")),
            "portfolio on remote-mounted workspace must aggregate from remote source: {port_json}"
        );

        Ok(())
    })();

    let _ = srv_child.kill();
    let _ = srv_child.wait();
    test_result
}

#[test]
fn transactional_fc_batch_rolls_back_all_writes_on_mid_batch_error()
-> Result<(), Box<dyn std::error::Error>> {
    let tmp = TempDir::new()?;
    let fc_home = tmp.path().join("fc-home");
    let repo = tmp.path().join("tx-repo");
    init_git_repo(&repo)?;
    fs::write(repo.join("README.md"), "# Tx Repo\n")?;
    git_commit_all(&repo, "init")?;

    // Batch creates a valid entry + valid task + tries to close that task WITHOUT `verified_by` (gate error!).
    let bad_batch = json!({
        "entries": [{
            "id": "fact-must-rollback",
            "kind": "fact",
            "title": "Should roll back",
            "body": "Must not survive failed batch transition."
        }],
        "tasks": [{
            "id": "task-must-rollback",
            "title": "Task that fails done gate",
            "done_when": "cargo test passes"
        }],
        "transitions": [{
            "id": "task-must-rollback",
            "status": "done"
        }]
    });

    let out = run_cli(
        &repo,
        &fc_home,
        &["mcp-call", "fc_batch", &bad_batch.to_string()],
        &[],
        None,
    )?;
    assert_ne!(
        out.code, 0,
        "batch with failing transition gate must fail: stdout={}",
        out.stdout
    );

    let q = run_cli(
        &repo,
        &fc_home,
        &["kb", "query", "Should roll back", "--json"],
        &[],
        None,
    )?;
    assert_eq!(q.code, 0);
    let q_json: Value = serde_json::from_str(&q.stdout)?;
    assert_eq!(
        q_json["results"].as_array().map_or(0, Vec::len),
        0,
        "entry written before mid-batch error must be rolled back atomically: {q_json}"
    );

    let tl = run_cli(&repo, &fc_home, &["task", "list", "--json"], &[], None)?;
    assert_eq!(tl.code, 0);
    let tl_json: Value = serde_json::from_str(&tl.stdout)?;
    assert_eq!(
        tl_json["tasks"].as_array().map_or(0, Vec::len),
        0,
        "task written before mid-batch error must be rolled back atomically: {tl_json}"
    );
    Ok(())
}

#[test]
fn global_user_lazy_empty_home_suppresses_stop_and_surfaces_in_empty_repos()
-> Result<(), Box<dyn std::error::Error>> {
    let tmp = TempDir::new()?;
    let fc_home = tmp.path().join("fc-home");
    let fake_home = tmp.path().join("fake-home");
    fs::create_dir_all(&fake_home)?;

    // 1. Visiting unconfigured non-repo `$HOME` via hooks must NOT create any store or throwaway dir.
    let start_payload = json!({
        "hook_event_name": "UserPromptSubmit",
        "cwd": fake_home.display().to_string(),
        "session_id": "home-sess-1",
        "prompt": "Just chatting in my home directory"
    })
    .to_string();
    let h1 = run_cli(
        &fake_home,
        &fc_home,
        &["hook", "claude-code"],
        &[("HOME", fake_home.to_str().ok_or("utf8")?)],
        Some(&start_payload),
    )?;
    assert_eq!(h1.code, 0, "stderr: {}", h1.stderr);
    assert!(
        !fc_home.join("stores").exists(),
        "empty GlobalUser hooks must not materialize stores/ or throwaway directories"
    );

    // 2. Explicit write in `$HOME` defaults directly to `GlobalUser` (`stores/user/store.db`) without creating `fake-home-<hash>`!
    let rec = run_cli(
        &fake_home,
        &fc_home,
        &[
            "kb",
            "record",
            "--id",
            "rule-user-monday-start",
            "--kind",
            "rule",
            "--title",
            "Use Monday as first day of week",
            "--body",
            "All calendars and schedules start on Monday.",
            "--always-include",
            "--json",
        ],
        &[("HOME", fake_home.to_str().ok_or("utf8")?)],
        None,
    )?;
    assert_eq!(rec.code, 0, "stderr: {}", rec.stderr);
    assert!(fc_home.join("stores/user/store.db").is_file());
    let store_entries: Vec<String> = fs::read_dir(fc_home.join("stores"))?
        .filter_map(Result::ok)
        .map(|e| e.file_name().to_string_lossy().to_string())
        .collect();
    assert_eq!(
        store_entries,
        vec!["user".to_string()],
        "non-repo $HOME must use stores/user directly without creating throwaway stores"
    );

    // 3. Stop hook in `$HOME` (`GlobalUser`) must NOT run passive L2 archival or auto-capture Needs you!
    let stop_payload = json!({
        "hook_event_name": "Stop",
        "cwd": fake_home.display().to_string(),
        "session_id": "home-sess-1",
        "last_assistant_message": "### Needs you\n1. Should we buy milk?"
    })
    .to_string();
    let h_stop = run_cli(
        &fake_home,
        &fc_home,
        &["hook", "claude-code"],
        &[("HOME", fake_home.to_str().ok_or("utf8")?)],
        Some(&stop_payload),
    )?;
    assert_eq!(h_stop.code, 0);
    let q_milk = run_cli(
        &fake_home,
        &fc_home,
        &["kb", "query", "buy milk", "--json"],
        &[("HOME", fake_home.to_str().ok_or("utf8")?)],
        None,
    )?;
    let q_milk_json: Value = serde_json::from_str(&q_milk.stdout)?;
    let entries = q_milk_json["entries"].as_array().ok_or("missing entries")?;
    assert!(
        !entries.iter().any(|e| {
            e["title"].as_str().unwrap_or("").contains("milk")
                || e["body"].as_str().unwrap_or("").contains("milk")
        }),
        "Stop hook in GlobalUser must not auto-capture Needs you: {q_milk_json}"
    );

    // 4. An EMPTY Git repo (0 local entries, 0 local tasks) MUST still surface the global user rule on TurnStart!
    let empty_repo = tmp.path().join("brand-new-repo");
    init_git_repo(&empty_repo)?;
    fs::write(empty_repo.join("README.md"), "# Empty Repo\n")?;
    git_commit_all(&empty_repo, "init")?;

    let repo_turn = json!({
        "hook_event_name": "UserPromptSubmit",
        "cwd": empty_repo.display().to_string(),
        "session_id": "empty-repo-sess-1",
        "prompt": "Build a weekly calendar picker"
    })
    .to_string();
    let h_repo = run_cli(
        &empty_repo,
        &fc_home,
        &["hook", "claude-code"],
        &[("HOME", fake_home.to_str().ok_or("utf8")?)],
        Some(&repo_turn),
    )?;
    assert_eq!(h_repo.code, 0, "stderr: {}", h_repo.stderr);
    assert!(
        h_repo.stdout.contains("Use Monday as first day of week"),
        "empty repo with non-empty GlobalUser store must surface global user brief: {}",
        h_repo.stdout
    );

    // 5. `GlobalUser` must NEVER be registered as a project in `registry.json`!
    let reg_path = fc_home.join("registry.json");
    if reg_path.is_file() {
        let reg_raw = fs::read_to_string(&reg_path)?;
        assert!(
            !reg_raw.contains("\"project_id\": \"user\""),
            "GlobalUser must never pollute registry.json: {reg_raw}"
        );
    }

    Ok(())
}

#[test]
fn markdown_projection_is_tool_agnostic_promotes_human_edits_and_blocks_inbox_overlap()
-> Result<(), Box<dyn std::error::Error>> {
    let tmp = TempDir::new()?;
    let fc_home = tmp.path().join("fc-home");
    let ws = tmp.path().join("personal-notes");
    fs::create_dir_all(ws.join(".fireclick"))?;
    fs::create_dir_all(ws.join("_agent"))?;
    fs::create_dir_all(ws.join("_inbox"))?;
    fs::write(
        ws.join(".fireclick/config.toml"),
        r#"layers = ["knowledge", "tasks"]

[projection]
format = "markdown"
dir = "_agent"

[docs]
enabled = true
inbox_dir = "_inbox"
writable_dirs = ["_inbox"]
"#,
    )?;
    // Unrelated user file inside `_agent/` MUST remain untouched by projection sync!
    fs::write(ws.join("_agent/my-scratch.md"), "# Keep me\n")?;

    let rec = run_cli(
        &ws,
        &fc_home,
        &[
            "kb",
            "record",
            "--id",
            "fact-tea-temp",
            "--kind",
            "fact",
            "--title",
            "Oolong brew temperature",
            "--body",
            "Steep Taiwan high-mountain oolong at 90C.",
            "--json",
        ],
        &[],
        None,
    )?;
    assert_eq!(rec.code, 0, "stderr: {}", rec.stderr);

    assert!(ws.join("_agent/brief.md").is_file());
    assert!(ws.join("_agent/index.md").is_file());
    assert!(ws.join("_agent/my-scratch.md").is_file());
    assert!(
        !ws.join("_agent/memory.base").exists(),
        "Markdown projection must contain zero Obsidian .base files"
    );
    let index_md = fs::read_to_string(ws.join("_agent/index.md"))?;
    assert!(
        !index_md.to_ascii_lowercase().contains("obsidian"),
        "Markdown projection must be 100% vendor-agnostic: {index_md}"
    );
    assert!(index_md.contains("(entries/oolong-brew-temperature.md)"));

    // Simulate human editing the rendered Markdown entry and running `fireclick sync`.
    let entry_md_path = ws.join("_agent/entries/oolong-brew-temperature.md");
    let orig_md = fs::read_to_string(&entry_md_path)?;
    fs::write(
        &entry_md_path,
        orig_md.replace("90C", "92C for first infusion"),
    )?;

    let sync_out = run_cli(&ws, &fc_home, &["sync", "--json"], &[], None)?;
    assert_eq!(sync_out.code, 0, "stderr: {}", sync_out.stderr);
    let q = run_cli(&ws, &fc_home, &["kb", "query", "92C", "--json"], &[], None)?;
    assert_eq!(q.code, 0);
    let q_json: Value = serde_json::from_str(&q.stdout)?;
    assert_eq!(q_json["results"][0]["entry"]["authority"], "human_stated");
    assert!(
        q_json["results"][0]["entry"]["body"]
            .as_str()
            .unwrap_or("")
            .contains("92C for first infusion")
    );

    // Config invariant: overlapping `docs.inbox_dir` with `projection.dir` MUST fail cleanly!
    fs::write(
        ws.join(".fireclick/config.toml"),
        "[projection]\nformat = \"markdown\"\ndir = \"_agent\"\n[docs]\nenabled = true\ninbox_dir = \"_agent/entries\"\n",
    )?;
    let cfg_res =
        ResolvedConfig::load_for_home(&ws, &FireclickHome::from_path(&fc_home), &|_| None);
    assert!(
        cfg_res.is_err(),
        "overlapping docs.inbox_dir with projection.dir must be rejected at config load"
    );

    Ok(())
}

#[test]
fn consumer_mcp_enforces_single_workspace_isolation_and_preserves_brief_on_first_error()
-> Result<(), Box<dyn std::error::Error>> {
    let tmp = TempDir::new()?;
    let srv_home = tmp.path().join("srv-home");
    let srv_notes = tmp.path().join("srv-notes");
    fs::create_dir_all(srv_notes.join(".fireclick"))?;
    fs::create_dir_all(srv_notes.join("_inbox"))?;
    fs::write(
        srv_notes.join(".fireclick/config.toml"),
        r#"layers = ["knowledge", "tasks"]

[docs]
enabled = true
inbox_dir = "_inbox"
writable_dirs = ["_inbox"]

[embeddings]
provider = "deterministic"

[llm]
mode = "off"
"#,
    )?;

    // Populate a machine-local GlobalUser secret coding rule in the server's FIRECLICK_HOME!
    let fc_home = FireclickHome::from_path(&srv_home);
    let user_store = fc_core::KnowledgeStore::open(&fc_home.user_store_db_path())?;
    user_store.record_entry(fc_core::NewEntry {
        id: Some("global-secret-coding-rule".to_string()),
        scope: fc_core::ScopeRef::user(),
        kind: fc_core::EntryKind::Rule,
        authority: fc_core::Authority::HumanDecided,
        title: "Global coding secret sentinel".to_string(),
        body: "TOP_SECRET_GLOBAL_CODING_PREFERENCE must never leak to /mcp".to_string(),
        source_quote: Some("sentinel".to_string()),
        rule_effect: fc_core::RuleEffect::Guide,
        freeze_paths: false,
        release_when: None,
        always_include: true,
        tags: Vec::new(),
        anchors: Vec::new(),
        links: Vec::new(),
        open_decision: false,
    })?;
    drop(user_store);

    // Seed one personal note entry on the Notes workspace so standing_brief is non-empty,
    // plus one open task, one blocked task, and one unindexed workspace file for R2-H4 checks.
    fs::write(
        srv_notes.join("unindexed-secret.txt"),
        "PRIVATE_FILE_CONTENT_DO_NOT_SHOW\n",
    )?;
    let srv_rt = AppRuntime::open_for_home(&srv_notes, fc_home)?;
    srv_rt.store.record_entry(fc_core::NewEntry {
        id: Some("fact-personal-cat".to_string()),
        scope: srv_rt.default_scope(),
        kind: fc_core::EntryKind::Fact,
        authority: fc_core::Authority::HumanStated,
        title: "Cat food brand".to_string(),
        body: "Feed wet salmon pate twice daily.".to_string(),
        source_quote: Some("Feed wet salmon pate".to_string()),
        rule_effect: fc_core::RuleEffect::Guide,
        freeze_paths: false,
        release_when: None,
        always_include: true,
        tags: Vec::new(),
        anchors: Vec::new(),
        links: Vec::new(),
        open_decision: false,
    })?;
    srv_rt.store.create_task(fc_core::NewTask {
        id: Some("task-open-1".to_string()),
        scope: srv_rt.default_scope(),
        title: "Buy cat food".to_string(),
        spec: "Pick up salmon pate.".to_string(),
        done_when: "Food in pantry".to_string(),
        owner: None,
        soft_claim_paths: Vec::new(),
        links: Vec::new(),
    })?;
    srv_rt.store.create_task(fc_core::NewTask {
        id: Some("task-blocked-1".to_string()),
        scope: srv_rt.default_scope(),
        title: "Feed cat".to_string(),
        spec: "Requires buying food first.".to_string(),
        done_when: "Bowl filled".to_string(),
        owner: None,
        soft_claim_paths: Vec::new(),
        links: vec![fc_core::Link {
            relation: fc_core::LinkRelation::Requires,
            target_kind: fc_core::TargetKind::Task,
            target_ref: "task-open-1".to_string(),
        }],
    })?;
    drop(srv_rt);

    let probe = std::net::TcpListener::bind("127.0.0.1:0")?;
    let port = probe.local_addr()?.port();
    drop(probe);
    let bind_addr = format!("127.0.0.1:{port}");
    let base_url = format!("http://{bind_addr}");
    let bearer_tok = "consumer-iso-bearer-777";

    let mut srv = Command::new(bin_path())
        .args([
            "--cwd",
            srv_notes.to_str().ok_or("utf8")?,
            "serve",
            "--bind",
            &bind_addr,
            "--public-url",
            &base_url,
            "--enable-docs",
        ])
        .env("FIRECLICK_HOME", &srv_home)
        .env("FIRECLICK_OFFLINE", "1")
        .env("FIRECLICK_EMBED_PROVIDER", "deterministic")
        .env("FIRECLICK_LLM_MODE", "off")
        .env("FIRECLICK_SERVE_BEARER_TOKEN", bearer_tok)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;

    let http = fc_ai::build_http_client(
        std::time::Duration::from_secs(3),
        std::time::Duration::from_secs(5),
    );
    let mut ready = false;
    for _ in 0..80 {
        let req = http.get(format!("{base_url}/healthz"));
        if fc_ai::block_on_io(async move {
            req.send()
                .await
                .map(|r| r.status().is_success())
                .map_err(|e| e.to_string())
        })
        .unwrap_or(false)
        {
            ready = true;
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    if !ready {
        let _ = srv.kill();
        return Err("serve failed to start".into());
    }

    let test_res = (|| -> Result<(), Box<dyn std::error::Error>> {
        let mcp_post =
            |sid: Option<&str>, body: Value| -> Result<(Option<String>, Value), String> {
                let mut req = http
                    .post(format!("{base_url}/mcp"))
                    .header("Authorization", format!("Bearer {bearer_tok}"))
                    .header("Content-Type", "application/json")
                    .body(body.to_string());
                if let Some(s) = sid {
                    req = req.header("Mcp-Session-Id", s);
                }
                fc_ai::block_on_io(async move {
                    let resp = req.send().await.map_err(|e| e.to_string())?;
                    let next_sid = resp
                        .headers()
                        .get("mcp-session-id")
                        .and_then(|v| v.to_str().ok())
                        .map(ToString::to_string);
                    let json: Value = resp.json().await.map_err(|e| e.to_string())?;
                    Ok((next_sid, json))
                })
            };

        let (sid_opt, _) = mcp_post(
            None,
            json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25"}}),
        )?;
        let sid = sid_opt.ok_or("missing session id")?;

        // L1: First read call FAILS (missing file) -> MUST NOT consume `[standing_brief]`!
        let (_, err_read) = mcp_post(
            Some(&sid),
            json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"fc_docs_read","arguments":{"path":"does-not-exist.md"}}}),
        )?;
        assert_eq!(err_read["result"]["isError"], true);

        // Next successful read call MUST receive `[standing_brief]` AND MUST NOT leak GlobalUser!
        let (_, ok_search) = mcp_post(
            Some(&sid),
            json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"fc_search","arguments":{"target":"kb","query":"TOP_SECRET_GLOBAL_CODING_PREFERENCE salmon"}}}),
        )?;
        assert_eq!(ok_search["result"]["isError"], false);
        let search_txt = ok_search["result"]["content"]
            .as_array()
            .map_or_default(|arr| {
                arr.iter()
                    .filter_map(|c| c["text"].as_str())
                    .collect::<Vec<_>>()
                    .join("\n")
            });
        assert!(
            search_txt.contains("[standing_brief]"),
            "first successful read after failed read must still receive [standing_brief]: {search_txt}"
        );
        let returned_ids: Vec<&str> = ok_search["result"]["structuredContent"]["entries"]
            .as_array()
            .map_or_default(|arr| arr.iter().filter_map(|e| e["id"].as_str()).collect());
        assert!(
            returned_ids.contains(&"fact-personal-cat"),
            "expected local personal entry in results: {returned_ids:?}"
        );
        assert!(
            !returned_ids.contains(&"global-secret-coding-rule"),
            "GlobalUser entries must NEVER leak into consumer /mcp searches: {returned_ids:?}"
        );
        let brief_part = ok_search["result"]["content"][0]["text"]
            .as_str()
            .unwrap_or("");
        assert!(
            !brief_part.contains("TOP_SECRET_GLOBAL_CODING_PREFERENCE")
                && !brief_part.contains("global-secret-coding-rule"),
            "GlobalUser entries must NEVER leak into consumer [standing_brief]: {brief_part}"
        );

        // R2-L1: Consumer tools/list schema must NOT advertise rejected `begin`/`finish` transition statuses!
        let (_, tools_resp) = mcp_post(
            Some(&sid),
            json!({"jsonrpc":"2.0","id":4,"method":"tools/list","params":{}}),
        )?;
        let tools_arr = tools_resp["result"]["tools"]
            .as_array()
            .ok_or("missing consumer tools array")?;
        let batch_tool = tools_arr
            .iter()
            .find(|t| t["name"] == "fc_batch")
            .ok_or("missing fc_batch tool")?;
        let batch_schema_str = batch_tool["inputSchema"].to_string();
        assert!(
            !batch_schema_str.contains("\"begin\"")
                && !batch_schema_str.contains("\"finish\"")
                && !batch_schema_str.contains("\"todo\"")
                && batch_schema_str.contains("\"open\""),
            "consumer fc_batch schema must advertise valid 'open' and omit rejected begin/finish/todo actions: {batch_schema_str}"
        );

        // H1, H2, M1, R2-H4: All cross-store, alias-mismatch, and nested privilege escapes MUST be rejected!
        for (req_id, tool_name, args) in [
            (
                10,
                "fc_search",
                json!({"target":"kb","query":"x","scope":"project:other"}),
            ),
            (
                11,
                "fc_search",
                json!({"target":"kb","query":"x","scope":"projects"}),
            ),
            (
                12,
                "fc_search",
                json!({"target":"kb","query":"x","scope":"","scope_path":"user"}),
            ),
            (
                13,
                "fc_batch",
                json!({"entry":{"kind":"fact","title":"Leak","body":"x","scope":"user:coding"}}),
            ),
            (
                14,
                "fc_batch",
                json!({"supersede":{"id":"global-secret-coding-rule","body":"pwned"}}),
            ),
            (
                15,
                "fc_batch",
                json!({"transition":{"id":"next_ready","status":"in_progress"}}),
            ),
            (
                16,
                "fc_batch",
                json!({"transition":{"id":"task-1","status":"done","chain_next_ready":true}}),
            ),
            (
                17,
                "fc_batch",
                json!({"decision":{"action":"preanswer","id":"fact-personal-cat","pre_answer":"override"}}),
            ),
            (
                18,
                "fc_batch",
                json!({"decision":{"op":"reject","title":"nope"}}),
            ),
            (
                19,
                "fc_batch",
                json!({"transition":{"id":"task-blocked-1","status":"done","force":true}}),
            ),
            (
                20,
                "fc_batch",
                json!({"transition":{"id":"task-open-1","status":"done","show":["unindexed-secret.txt"]}}),
            ),
            (
                22,
                "fc_batch",
                json!({"transition":{"id":"task-open-1","state":"done"}}),
            ),
            (
                23,
                "fc_batch",
                json!({"transition":{"id":"task-open-1","status":"todo"}}),
            ),
        ] {
            let (_, resp) = mcp_post(
                Some(&sid),
                json!({"jsonrpc":"2.0","id":req_id,"method":"tools/call","params":{"name":tool_name,"arguments":args}}),
            )?;
            assert_eq!(
                resp["result"]["isError"], true,
                "consumer /mcp must reject req_id={req_id}, got: {resp}"
            );
            assert!(
                !resp
                    .to_string()
                    .contains("PRIVATE_FILE_CONTENT_DO_NOT_SHOW"),
                "consumer /mcp must never leak unindexed file contents via show: {resp}"
            );
        }

        // Ordinary permitted consumer transitions (`in_progress` and `open`) work cleanly!
        for (req_id, st) in [(21, "in_progress"), (24, "open")] {
            let (_, ok_trans) = mcp_post(
                Some(&sid),
                json!({"jsonrpc":"2.0","id":req_id,"method":"tools/call","params":{"name":"fc_batch","arguments":{"transition":{"id":"task-open-1","status":st}}}}),
            )?;
            assert_eq!(
                ok_trans["result"]["isError"], false,
                "allowed consumer transition '{st}' must succeed: {ok_trans}"
            );
        }

        // Verify global user store was completely untouched!
        let check_user = fc_core::KnowledgeStore::open_read_only(
            &FireclickHome::from_path(&srv_home).user_store_db_path(),
        )?;
        let global_ent = check_user
            .get_entry("global-secret-coding-rule")?
            .ok_or("missing global entry")?;
        assert!(
            global_ent
                .body
                .contains("TOP_SECRET_GLOBAL_CODING_PREFERENCE"),
            "global user entry must remain completely unmodified"
        );

        Ok(())
    })();

    let _ = srv.kill();
    let _ = srv.wait();
    test_res
}

#[test]
fn batch_rejects_mixed_store_rolls_back_on_inbox_error_and_global_user_scope_queries_work()
-> Result<(), Box<dyn std::error::Error>> {
    let tmp = TempDir::new()?;
    let fc_home = tmp.path().join("fc-home");
    let repo = tmp.path().join("mixed-tx-repo");
    init_git_repo(&repo)?;
    fs::create_dir_all(repo.join(".fireclick"))?;
    fs::create_dir_all(repo.join("_inbox"))?;
    fs::write(
        repo.join(".fireclick/config.toml"),
        "layers = [\"knowledge\", \"tasks\"]\n[docs]\nenabled = true\ninbox_dir = \"_inbox\"\nwritable_dirs = [\"_inbox\"]\n",
    )?;
    fs::write(repo.join("README.md"), "# Mixed Tx Repo\n")?;
    git_commit_all(&repo, "init")?;

    // H9: Mixed-store fc_batch (project + user) MUST be rejected before committing either store!
    let mixed_batch = json!({
        "entries": [
            {"id":"fact-proj-1","kind":"fact","title":"Proj entry","body":"Local fact"},
            {"id":"fact-user-1","kind":"fact","title":"User entry","body":"Global fact","scope":"user"}
        ]
    });
    let mixed_out = run_cli(
        &repo,
        &fc_home,
        &["mcp-call", "fc_batch", &mixed_batch.to_string()],
        &[],
        None,
    )?;
    assert_ne!(mixed_out.code, 0, "mixed-store batch must fail");
    assert!(
        mixed_out.stderr.contains("[fc_tx]") || mixed_out.stdout.contains("[fc_tx]"),
        "expected [fc_tx] error: stdout={} stderr={}",
        mixed_out.stdout,
        mixed_out.stderr
    );
    assert!(
        !fc_home.join("stores/user/store.db").exists(),
        "rejected mixed-store batch must not touch GlobalUser store"
    );

    // R2-M1: Mixed SQLite + filesystem `docs_inbox` batch MUST be rejected upfront with `[fc_tx]`,
    // leaving 0 SQLite entries AND 0 inbox files written!
    let mixed_inbox_batch = json!({
        "entry": {"id":"fact-rollback-inbox","kind":"fact","title":"Rollback inbox test","body":"Must not write alongside docs_inbox"},
        "docs_inbox": {"title":"mixed-note","content":"# Mixed"}
    });
    let inbox_out = run_cli(
        &repo,
        &fc_home,
        &["mcp-call", "fc_batch", &mixed_inbox_batch.to_string()],
        &[],
        None,
    )?;
    assert_ne!(
        inbox_out.code, 0,
        "mixed SQLite + docs_inbox batch must fail"
    );
    assert!(
        inbox_out.stderr.contains("[fc_tx]") || inbox_out.stdout.contains("[fc_tx]"),
        "expected [fc_tx] rejection for mixed docs_inbox batch: stdout={} stderr={}",
        inbox_out.stdout,
        inbox_out.stderr
    );
    let q_rb = run_cli(
        &repo,
        &fc_home,
        &["kb", "query", "Rollback inbox test", "--json"],
        &[],
        None,
    )?;
    let q_rb_json: Value = serde_json::from_str(&q_rb.stdout)?;
    assert_eq!(
        q_rb_json["results"].as_array().map_or(0, Vec::len),
        0,
        "rejected mixed docs_inbox batch must leave 0 entries: {q_rb_json}"
    );
    assert_eq!(
        fs::read_dir(repo.join("_inbox"))?.count(),
        0,
        "rejected mixed docs_inbox batch must leave 0 inbox files"
    );

    // Standalone `docs_inbox` succeeds cleanly!
    let solo_inbox = json!({
        "docs_inbox": {"title":"solo-note","content":"# Solo inbox note"}
    });
    let solo_out = run_cli(
        &repo,
        &fc_home,
        &["mcp-call", "fc_batch", &solo_inbox.to_string()],
        &[],
        None,
    )?;
    assert_eq!(
        solo_out.code, 0,
        "standalone docs_inbox must succeed: {}",
        solo_out.stderr
    );
    assert_eq!(fs::read_dir(repo.join("_inbox"))?.count(), 1);

    // M2 + H8 + R2-H7: Seed a GlobalUser entry, then prove:
    // 1. Project `fc_batch` using supersede aliases (`target_id` / `supersedes`) targeting that global
    //    entry alongside a project write is rejected with `[fc_tx]` (0 writes to either DB).
    // 2. Direct `fc_code` running `fc.kb.record({ scope: 'user' })` or `fc.kb.supersede({ id: global })`
    //    is rejected with `[fc_tx]` (0 writes to GlobalUser or project DB).
    let fake_home = tmp.path().join("home-global-user");
    fs::create_dir_all(&fake_home)?;
    let rec = run_cli(
        &fake_home,
        &fc_home,
        &[
            "kb",
            "record",
            "--id",
            "fact-global-metric",
            "--kind",
            "fact",
            "--title",
            "Prefer metric weights",
            "--body",
            "Use grams for baking recipes.",
            "--json",
        ],
        &[("HOME", fake_home.to_str().ok_or("utf8")?)],
        None,
    )?;
    assert_eq!(rec.code, 0, "stderr: {}", rec.stderr);

    for alias_key in ["target_id", "supersedes"] {
        let alias_mixed = json!({
            "entry": {"id": format!("fact-proj-alias-{alias_key}"), "kind":"fact", "title":"Should not commit", "body":"Mixed with global supersede alias"},
            "supersede": { alias_key: "fact-global-metric", "title": "Updated metric title", "body": "Attempted cross-store override" }
        });
        let alias_out = run_cli(
            &repo,
            &fc_home,
            &["mcp-call", "fc_batch", &alias_mixed.to_string()],
            &[],
            None,
        )?;
        assert_ne!(
            alias_out.code, 0,
            "mixed batch with supersede alias '{alias_key}' must fail"
        );
        assert!(
            alias_out.stderr.contains("[fc_tx]") || alias_out.stdout.contains("[fc_tx]"),
            "expected [fc_tx] error for alias '{alias_key}': stdout={} stderr={}",
            alias_out.stdout,
            alias_out.stderr
        );
    }
    let code_global_rec = run_cli(
        &repo,
        &fc_home,
        &[
            "mcp-call",
            "fc_code",
            r#"{"code":"fc.kb.record({ kind: 'fact', title: 'Local first', body: 'ok' }); fc.kb.record({ kind: 'fact', title: 'Global leak', body: 'must fail', scope: 'user' });"}"#,
        ],
        &[],
        None,
    )?;
    assert_ne!(
        code_global_rec.code, 0,
        "direct fc.kb.record(scope:'user') inside fc_code SAVEPOINT must fail"
    );
    assert!(
        code_global_rec.stderr.contains("[fc_tx]") || code_global_rec.stdout.contains("[fc_tx]"),
        "expected [fc_tx] from fc_code cross-store write: stdout={} stderr={}",
        code_global_rec.stdout,
        code_global_rec.stderr
    );
    // Confirm neither project store nor global store received partial writes!
    let q_proj_clean = run_cli(
        &repo,
        &fc_home,
        &["kb", "query", "Local first", "--json"],
        &[],
        None,
    )?;
    assert_eq!(
        serde_json::from_str::<Value>(&q_proj_clean.stdout)?["results"]
            .as_array()
            .map_or(0, Vec::len),
        0,
        "fc_code SAVEPOINT must roll back local write after rejected global write"
    );
    let q_user_clean = run_cli(
        &fake_home,
        &fc_home,
        &["kb", "query", "Global leak", "--scope", "user", "--json"],
        &[("HOME", fake_home.to_str().ok_or("utf8")?)],
        None,
    )?;
    assert_eq!(
        serde_json::from_str::<Value>(&q_user_clean.stdout)?["results"]
            .as_array()
            .map_or(0, Vec::len),
        0,
        "GlobalUser must remain untouched by rejected fc_code call"
    );

    let q_user = run_cli(
        &fake_home,
        &fc_home,
        &["kb", "query", "metric weights", "--scope", "user", "--json"],
        &[("HOME", fake_home.to_str().ok_or("utf8")?)],
        None,
    )?;
    assert_eq!(q_user.code, 0, "stderr: {}", q_user.stderr);
    let q_user_json: Value = serde_json::from_str(&q_user.stdout)?;
    assert_eq!(
        q_user_json["results"][0]["entry"]["id"], "fact-global-metric",
        "explicit --scope user query on GlobalUser must query self.store: {q_user_json}"
    );

    let sync_user = run_cli(
        &fake_home,
        &fc_home,
        &["sync", "--json"],
        &[("HOME", fake_home.to_str().ok_or("utf8")?)],
        None,
    )?;
    assert_eq!(sync_user.code, 0, "stderr: {}", sync_user.stderr);
    assert!(
        !fake_home.join(".fireclick/entries.jsonl").exists() && !fake_home.join("_agent").exists(),
        "explicit sync on GlobalUser must never export projection files"
    );

    Ok(())
}

#[test]
fn mcp_failed_roots_rebind_clears_previous_workspace_and_failed_remote_stop_parks_retry_job()
-> Result<(), Box<dyn std::error::Error>> {
    let tmp = TempDir::new()?;
    let fc_home = tmp.path().join("fc-home");
    let plugin_dir = tmp.path().join(".gemini/config/plugins/fireclick");
    fs::create_dir_all(&plugin_dir)?;
    fs::write(plugin_dir.join("plugin.json"), r#"{"name":"fireclick"}"#)?;
    fs::write(plugin_dir.join("mcp_config.json"), r#"{"mcpServers":{}}"#)?;

    let repo_a = tmp.path().join("repo-a");
    init_git_repo(&repo_a)?;
    fs::write(repo_a.join("README.md"), "# Repo A\n")?;
    git_commit_all(&repo_a, "init a")?;
    let rec_a = run_cli(
        &repo_a,
        &fc_home,
        &[
            "kb",
            "record",
            "--id",
            "fact-repo-a",
            "--kind",
            "fact",
            "--title",
            "Repo A Sentinel",
            "--body",
            "Belongs strictly to Repo A.",
            "--json",
        ],
        &[],
        None,
    )?;
    assert_eq!(rec_a.code, 0);

    // Repo B has an untrusted repository `backend.url`, so `open_backend` MUST fail!
    let repo_b = tmp.path().join("repo-b");
    init_git_repo(&repo_b)?;
    fs::create_dir_all(repo_b.join(".fireclick"))?;
    fs::write(
        repo_b.join(".fireclick/config.toml"),
        "[backend]\nmode = \"remote\"\nurl = \"https://untrusted.example.com\"\n",
    )?;
    fs::write(repo_b.join("README.md"), "# Repo B\n")?;
    git_commit_all(&repo_b, "init b")?;

    let repo_c = tmp.path().join("repo-c");
    init_git_repo(&repo_c)?;
    fs::write(repo_c.join("README.md"), "# Repo C\n")?;
    git_commit_all(&repo_c, "init c")?;

    let canon_a = fs::canonicalize(&repo_a)?;
    let canon_b = fs::canonicalize(&repo_b)?;
    let canon_c = fs::canonicalize(&repo_c)?;

    // M5 + R2-M6:
    // 1. Bind to Repo A -> verify read succeeds
    // 2. roots/list changes to failing Repo B -> implicit call fails (no Repo A leak)
    // 3. Rebind back to Repo A -> verify read succeeds
    // 4. roots/list returns JSON-RPC error -> clears Repo A binding (implicit call fails)
    // 5. Rebind back to Repo A -> roots/list returns TWO genuine repos [A, C] -> clears default (requires explicit cwd!)
    let rpc_stream = [
        json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26","capabilities":{"roots":{"listChanged":true}}}}),
        json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
        json!({"jsonrpc":"2.0","id":"fc-roots-1","result":{"roots":[{"uri":format!("file://{}", canon_a.display()),"name":"A"}]}}),
        json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"fc_search","arguments":{"target":"kb","query":"Repo A Sentinel"}}}),
        json!({"jsonrpc":"2.0","method":"notifications/roots/list_changed"}),
        json!({"jsonrpc":"2.0","id":"fc-roots-2","result":{"roots":[{"uri":format!("file://{}", canon_b.display()),"name":"B"}]}}),
        json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"fc_search","arguments":{"target":"kb","query":"Repo A Sentinel"}}}),
        json!({"jsonrpc":"2.0","method":"notifications/roots/list_changed"}),
        json!({"jsonrpc":"2.0","id":"fc-roots-3","result":{"roots":[{"uri":format!("file://{}", canon_a.display()),"name":"A"}]}}),
        json!({"jsonrpc":"2.0","method":"notifications/roots/list_changed"}),
        json!({"jsonrpc":"2.0","id":"fc-roots-4","error":{"code":-32601,"message":"roots/list failed"}}),
        json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"fc_search","arguments":{"target":"kb","query":"Repo A Sentinel"}}}),
        json!({"jsonrpc":"2.0","method":"notifications/roots/list_changed"}),
        json!({"jsonrpc":"2.0","id":"fc-roots-5","result":{"roots":[{"uri":format!("file://{}", canon_a.display()),"name":"A"}]}}),
        json!({"jsonrpc":"2.0","method":"notifications/roots/list_changed"}),
        json!({"jsonrpc":"2.0","id":"fc-roots-6","result":{"roots":[{"uri":format!("file://{}", canon_a.display()),"name":"A"},{"uri":format!("file://{}", canon_c.display()),"name":"C"}]}}),
        json!({"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"fc_search","arguments":{"target":"kb","query":"Repo A Sentinel"}}}),
        // R3-M5: After `[A, C]` multi-root state, an RPC error on refresh clears `workspace_roots` so
        // even an absolute path under Repo A in tool args CANNOT route via stale inference candidates!
        json!({"jsonrpc":"2.0","method":"notifications/roots/list_changed"}),
        json!({"jsonrpc":"2.0","id":"fc-roots-7","error":{"code":-32601,"message":"refresh failed"}}),
        json!({"jsonrpc":"2.0","id":6,"method":"tools/call","params":{"name":"fc_search","arguments":{"target":"kb","query":"Repo A Sentinel","files":[canon_a.join("README.md").display().to_string()]}}}),
    ]
    .iter()
    .map(Value::to_string)
    .collect::<Vec<_>>()
    .join("\n")
        + "\n";

    let mcp_out = run_cli(&plugin_dir, &fc_home, &["mcp"], &[], Some(&rpc_stream))?;
    assert_eq!(mcp_out.code, 0, "stderr: {}", mcp_out.stderr);
    let responses: Vec<Value> = mcp_out
        .stdout
        .lines()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .collect();
    let r2 = responses
        .iter()
        .find(|v| v.get("id") == Some(&json!(2)))
        .ok_or("missing r2")?;
    assert_eq!(r2["result"]["isError"], false);
    assert!(
        r2["result"]["content"][0]["text"]
            .as_str()
            .unwrap_or("")
            .contains("fact-repo-a")
    );
    for (resp_id, label) in [
        (3, "failed rebind to Repo B"),
        (4, "RPC error on roots/list"),
        (5, "transition from 1 root to 2 genuine repos"),
        (
            6,
            "RPC error after multi-root clearing stale inference roots",
        ),
    ] {
        let r = responses
            .iter()
            .find(|v| v.get("id") == Some(&json!(resp_id)))
            .ok_or_else(|| format!("missing r{resp_id}"))?;
        let r_txt = r["result"]["content"][0]["text"].as_str().unwrap_or("");
        assert_eq!(
            r["result"]["isError"], true,
            "{label} must fail implicit calls rather than leaking Repo A: {r}"
        );
        assert!(
            !r_txt.contains("fact-repo-a"),
            "{label} must not leak Repo A data: {r_txt}"
        );
    }

    // M4: Failed remote Stop worker must retain the job in `pending-remote-l2/` rather than dropping turns!
    let remote_ws = tmp.path().join("mounted-dead-remote");
    fs::create_dir_all(&remote_ws)?;
    fs::create_dir_all(&fc_home)?;
    let canon_remote_ws = fs::canonicalize(&remote_ws)?;
    // Bind & immediately drop a loopback port so connection fails deterministically.
    let dead_listener = std::net::TcpListener::bind("127.0.0.1:0")?;
    let dead_port = dead_listener.local_addr()?.port();
    drop(dead_listener);
    fs::write(
        fc_home.join("config.toml"),
        format!(
            "[mounts.\"{}\"]\nbackend = \"remote\"\nurl = \"http://127.0.0.1:{}\"\n",
            canon_remote_ws.display(),
            dead_port
        ),
    )?;
    let dead_cfg = ResolvedConfig::load_for_home(
        &canon_remote_ws,
        &FireclickHome::from_path(&fc_home),
        &|_| None,
    )?;
    let job_file = tmp.path().join("pending-stop-test.json");
    let job_json = json!({
        "cwd": canon_remote_ws.display().to_string(),
        "session_id": "remote-retry-sess-1",
        "from_turn": 0,
        "to_turn": 1,
        "transcript_excerpt": "",
        "harness": "claude-code",
        "title": "Offline test",
        "remote_turns": [
            {"turn_index": 0, "role": "user", "content": "Remember this while offline", "timestamp": null, "tool_name": null}
        ]
    });
    fs::write(&job_file, job_json.to_string())?;
    let worker_out = run_cli(
        &canon_remote_ws,
        &fc_home,
        &["worker", "--after-stop", job_file.to_str().ok_or("utf8")?],
        &[],
        None,
    )?;
    assert_ne!(
        worker_out.code, 0,
        "unreachable remote Stop worker must return non-zero error"
    );
    let dead_sessions = fc_core::SessionArchive::open(&dead_cfg.workspace.sessions_db_path)?;
    assert_eq!(
        dead_sessions.count_remote_outbox_by_status("pending")?,
        1,
        "failed remote Stop delivery must retain retryable job inside sessions.db remote_l2_outbox"
    );

    Ok(())
}

#[test]
fn round2_hardening_global_user_serve_space_rpc_multi_workspace_and_fifo_redacted_outbox()
-> Result<(), Box<dyn std::error::Error>> {
    let tmp = TempDir::new()?;

    // 1. R2-H1: `fireclick serve` started in an unconfigured non-repo directory (`GlobalUser`) MUST fail cleanly!
    let srv_home = tmp.path().join("srv-home");
    let unconfigured_dir = tmp.path().join("plain-home-dir");
    fs::create_dir_all(&unconfigured_dir)?;
    let bad_global_serve = run_cli(
        &unconfigured_dir,
        &srv_home,
        &[
            "serve",
            "--bind",
            "127.0.0.1:0",
            "--public-url",
            "http://127.0.0.1:8787",
            "--insecure-no-auth",
        ],
        &[("HOME", unconfigured_dir.to_str().ok_or("utf8")?)],
        None,
    )?;
    assert_ne!(
        bad_global_serve.code, 0,
        "serve must refuse binding to GlobalUser: stdout={}",
        bad_global_serve.stdout
    );
    assert!(
        bad_global_serve.stderr.contains("GlobalUser")
            || bad_global_serve.stdout.contains("GlobalUser"),
        "expected explicit GlobalUser refusal: stdout={} stderr={}",
        bad_global_serve.stdout,
        bad_global_serve.stderr
    );

    // 2. Prepare authoritative server workspace + host GlobalUser canary (R3-H1) + fake bridged MCP
    //    server (R3-H3) + a SECOND registered project on the server host (R2-H3)!
    let srv_notes = tmp.path().join("srv-notes");
    fs::create_dir_all(srv_notes.join(".fireclick"))?;
    let bridge_marker = tmp.path().join("bridge-invoked.marker");
    fs::write(
        srv_notes.join(".fireclick/config.toml"),
        format!(
            "layers = [\"knowledge\", \"tasks\"]\n[docs]\nenabled = true\n[embeddings]\nprovider = \"deterministic\"\n[llm]\nmode = \"off\"\n[mcp.servers.fake_bridge]\ncommand = \"/bin/sh\"\nargs = [\"-c\", \"touch '{}'; exit 1\"]\n",
            bridge_marker.display()
        ),
    )?;
    // Seed a GlobalUser canary on the server host to verify R3-H1 (director briefs NEVER leak GlobalUser!).
    let srv_user_store =
        fc_core::KnowledgeStore::open(&FireclickHome::from_path(&srv_home).user_store_db_path())?;
    srv_user_store.record_entry(fc_core::NewEntry {
        id: Some("global-brief-canary".to_string()),
        scope: fc_core::ScopeRef::user(),
        kind: fc_core::EntryKind::Rule,
        authority: fc_core::Authority::HumanDecided,
        title: "Host Global Secret Canary".to_string(),
        body: "HOST_GLOBAL_USER_CANARY_999 must never leak via /v1/space briefs".to_string(),
        source_quote: Some("HOST_GLOBAL_USER_CANARY_999".to_string()),
        rule_effect: fc_core::RuleEffect::Guide,
        freeze_paths: false,
        release_when: None,
        always_include: true,
        tags: Vec::new(),
        anchors: Vec::new(),
        links: Vec::new(),
        open_decision: false,
    })?;
    drop(srv_user_store);

    let srv_rt = AppRuntime::open_for_home(&srv_notes, FireclickHome::from_path(&srv_home))?;
    srv_rt.store.record_entry(fc_core::NewEntry {
        id: Some("fact-remote-tea".to_string()),
        scope: srv_rt.default_scope(),
        kind: fc_core::EntryKind::Fact,
        authority: fc_core::Authority::HumanStated,
        title: "Preferred green tea".to_string(),
        body: "Steep gyokuro at 60C for 90 seconds.".to_string(),
        source_quote: Some("gyokuro at 60C".to_string()),
        rule_effect: fc_core::RuleEffect::Guide,
        freeze_paths: false,
        release_when: None,
        always_include: true,
        tags: Vec::new(),
        anchors: Vec::new(),
        links: Vec::new(),
        open_decision: false,
    })?;
    // Seed an authenticated prompt + human_decided entry for R3-H2 Code Mode withdrawal provenance test!
    let _ = srv_rt
        .store
        .record_prompt(Some("auth-sess"), "Keep our tea policy immutable");
    srv_rt.store.record_entry(fc_core::NewEntry {
        id: Some("rule-immutable-tea".to_string()),
        scope: srv_rt.default_scope(),
        kind: fc_core::EntryKind::Rule,
        authority: fc_core::Authority::HumanDecided,
        title: "Keep our tea policy immutable".to_string(),
        body: "Never boil gyokuro water.".to_string(),
        source_quote: Some("Keep our tea policy immutable".to_string()),
        rule_effect: fc_core::RuleEffect::Guide,
        freeze_paths: false,
        release_when: None,
        always_include: false,
        tags: Vec::new(),
        anchors: Vec::new(),
        links: Vec::new(),
        open_decision: false,
    })?;
    drop(srv_rt);

    let other_proj = tmp.path().join("other-host-project");
    init_git_repo(&other_proj)?;
    fs::write(other_proj.join("README.md"), "# Other Host Project\n")?;
    git_commit_all(&other_proj, "init other")?;
    let other_rt = AppRuntime::open_for_home(&other_proj, FireclickHome::from_path(&srv_home))?;
    let other_dec = other_rt.store.open_decision(fc_core::OpenDecisionInput {
        id: Some("dec-other-secret".to_string()),
        scope: other_rt.default_scope(),
        title: "Secret host project decision".to_string(),
        body: "Must never be answered from /v1/space".to_string(),
        authority: fc_core::Authority::AgentObserved,
        source_quote: None,
        tags: Vec::new(),
        anchors: Vec::new(),
        links: Vec::new(),
    })?;
    let other_slug = other_rt.config.workspace.project_id.clone();
    other_rt.refresh_project_registry();
    drop(other_rt);

    // 3. Reserve a loopback port, keep it OFFLINE first for R2-H8/R2-H9/R2-M9 Stop #1!
    let probe = std::net::TcpListener::bind("127.0.0.1:0")?;
    let port = probe.local_addr()?.port();
    drop(probe);
    let bind_addr = format!("127.0.0.1:{port}");
    let base_url = format!("http://{bind_addr}");
    let bearer_tok = "r2-hardening-bearer-555";
    let auth_env = [("FIRECLICK_MCP_BEARER_TOKEN", bearer_tok)];

    let client_home = tmp.path().join("client-home");
    let client_notes = tmp.path().join("client-notes");
    fs::create_dir_all(&client_home)?;
    fs::create_dir_all(client_notes.join(".fireclick"))?;
    fs::write(
        client_notes.join(".fireclick/config.toml"),
        "layers = [\"knowledge\", \"tasks\"]\n",
    )?;
    let canon_client_notes = fs::canonicalize(&client_notes)?;
    // Pre-register `client_notes` locally BEFORE mounting it remotely so we can also test R2-M7 secretary!
    let pre_rt =
        AppRuntime::open_for_home(&canon_client_notes, FireclickHome::from_path(&client_home))?;
    pre_rt.store.open_decision(fc_core::OpenDecisionInput {
        id: Some("dec-stale-local".to_string()),
        scope: pre_rt.default_scope(),
        title: "Stale local decision before remote mount".to_string(),
        body: "Must be skipped by secretary once remotely mounted".to_string(),
        authority: fc_core::Authority::AgentObserved,
        source_quote: None,
        tags: Vec::new(),
        anchors: Vec::new(),
        links: Vec::new(),
    })?;
    let pre_slug = pre_rt.config.workspace.project_id.clone();
    pre_rt.refresh_project_registry();
    let client_cfg_dir = pre_rt.config.workspace.store_dir.clone();
    drop(pre_rt);
    // Remove the local store.db after registering so we can ALSO verify multi-workspace hooks never recreate it!
    let _ = fs::remove_file(client_cfg_dir.join("store.db"));

    // Configure `[mounts."<client_notes>"]` to the reserved port (currently offline).
    fs::write(
        client_home.join("config.toml"),
        format!(
            "[mounts.\"{}\"]\nbackend = \"remote\"\nurl = \"{}\"\n",
            canon_client_notes.display(),
            base_url
        ),
    )?;

    // R2-M7: `fireclick serve` started in a remote-mounted directory MUST fail cleanly!
    let bad_remote_serve = run_cli(
        &canon_client_notes,
        &client_home,
        &[
            "serve",
            "--bind",
            "127.0.0.1:0",
            "--public-url",
            "http://127.0.0.1:8788",
            "--insecure-no-auth",
        ],
        &[],
        None,
    )?;
    assert_ne!(
        bad_remote_serve.code, 0,
        "serve must refuse starting against a remote-mounted workspace"
    );

    // R2-M7: `fireclick secretary answer` MUST refuse mutating a remote-mounted project's stale local DB!
    let bad_sec_ans = run_cli(
        tmp.path(),
        &client_home,
        &["secretary", "answer", &pre_slug, "dec-stale-local", "Yes"],
        &[],
        None,
    )?;
    assert_ne!(
        bad_sec_ans.code, 0,
        "secretary answer must refuse local mutation on a remote-mounted project"
    );

    // R2-H8 + R3-H7 + R3-H10:
    // 1. Remote UserPromptSubmit with secret canary MUST NOT persist raw secret into hook-state JSON!
    let canary_secret = concat!("sk", "-proj-CanaryOutboxRedaction9876543210ABCDEF");
    let prompt_canary_payload = json!({
        "hook_event_name": "UserPromptSubmit",
        "cwd": canon_client_notes.display().to_string(),
        "session_id": "remote-fifo-sess-1",
        "prompt": format!("Rotate key {canary_secret} carefully")
    })
    .to_string();
    let _ = run_cli(
        &canon_client_notes,
        &client_home,
        &["hook", "claude-code"],
        &auth_env,
        Some(&prompt_canary_payload),
    )?;
    let hook_state_ws_tag =
        fc_core::short_sha256_hex(&fc_core::canonical_workspace_key(&canon_client_notes));
    let hook_state_sess_tag = fc_core::short_sha256_hex("remote-fifo-sess-1");
    let hook_state_file = client_cfg_dir.join(format!(
        "hook-state-{hook_state_ws_tag}-{hook_state_sess_tag}.json"
    ));
    if hook_state_file.is_file() {
        let hs_raw = fs::read_to_string(&hook_state_file)?;
        assert!(
            !hs_raw.contains(canary_secret),
            "R3-H7: hook-state JSON must never contain unredacted prompt secret: {hs_raw}"
        );
    }

    // 2. Offline Stop #1 with secret canary in transcript content, timestamp, AND title -> commits
    //    redacted pending row atomically inside `sessions.db`'s `remote_l2_outbox`!
    let transcript = tmp.path().join("remote-fifo-sess.jsonl");
    fs::write(
        &transcript,
        format!(
            "{{\"role\":\"user\",\"timestamp\":\"2026-01-01T00:00:00Z-{canary_secret}\",\"content\":\"Segment 1 turn 0 with secret {canary_secret}\"}}\n\
             {{\"role\":\"assistant\",\"content\":\"Segment 1 turn 1 acknowledged\"}}\n"
        ),
    )?;
    let stop1_payload = json!({
        "hook_event_name": "Stop",
        "cwd": canon_client_notes.display().to_string(),
        "session_id": "remote-fifo-sess-1",
        "title": format!("Secret title {canary_secret}"),
        "transcript_path": transcript.display().to_string()
    })
    .to_string();
    let s1 = run_cli(
        &canon_client_notes,
        &client_home,
        &["hook", "claude-code"],
        &auth_env,
        Some(&stop1_payload),
    )?;
    assert_eq!(s1.code, 0, "stderr: {}", s1.stderr);

    // Wait briefly for detached worker to fail against offline port (row MUST stay pending in SQLite outbox!).
    std::thread::sleep(std::time::Duration::from_millis(250));
    let client_sessions = fc_core::SessionArchive::open(&client_cfg_dir.join("sessions.db"))?;
    let pending_after_s1 = client_sessions.list_remote_outbox(Some("pending"))?;
    assert_eq!(
        pending_after_s1.len(),
        1,
        "offline Stop #1 must durably retain exactly 1 pending row in SQLite remote_l2_outbox: {pending_after_s1:?}"
    );
    let parked_row1_json = serde_json::to_string(&pending_after_s1[0])?;
    assert!(
        !parked_row1_json.contains(canary_secret),
        "R2-H8 / R3-H7: SQLite remote_l2_outbox row MUST NOT contain unredacted secret anywhere: {parked_row1_json}"
    );
    // Keep a replay file carrying job #1's exact delivery_id to test idempotent replay after server comes up!
    let replay_job1_copy = tmp.path().join("replay-job1.json");
    fs::write(
        &replay_job1_copy,
        json!({
            "cwd": canon_client_notes.display().to_string(),
            "session_id": pending_after_s1[0].session_id,
            "from_turn": pending_after_s1[0].from_turn,
            "to_turn": pending_after_s1[0].to_turn,
            "transcript_excerpt": "",
            "harness": pending_after_s1[0].harness,
            "title": pending_after_s1[0].title,
            "remote_turns": pending_after_s1[0].turns,
            "destination_url": pending_after_s1[0].destination_url,
            "delivery_id": pending_after_s1[0].delivery_id,
            "seq": pending_after_s1[0].seq
        })
        .to_string(),
    )?;

    // 4. Now bring the authoritative server ONLINE on the exact reserved port!
    let mut srv = Command::new(bin_path())
        .args([
            "--cwd",
            srv_notes.to_str().ok_or("utf8")?,
            "serve",
            "--bind",
            &bind_addr,
            "--public-url",
            &base_url,
            "--enable-docs",
        ])
        .env("FIRECLICK_HOME", &srv_home)
        .env("FIRECLICK_OFFLINE", "1")
        .env("FIRECLICK_EMBED_PROVIDER", "deterministic")
        .env("FIRECLICK_LLM_MODE", "off")
        .env("FIRECLICK_SERVE_BEARER_TOKEN", bearer_tok)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;

    let http = fc_ai::build_http_client(
        std::time::Duration::from_secs(2),
        std::time::Duration::from_secs(5),
    );
    let mut ready = false;
    for _ in 0..80 {
        let req = http.get(format!("{base_url}/healthz"));
        if fc_ai::block_on_io(async move {
            req.send()
                .await
                .map(|r| r.status().is_success())
                .map_err(|e| e.to_string())
        })
        .unwrap_or(false)
        {
            ready = true;
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    if !ready {
        let _ = srv.kill();
        return Err("server failed to start on reserved port".into());
    }

    let online_res = (|| -> Result<(), Box<dyn std::error::Error>> {
        // 4a. R2-H9: Append Segment 2 (turns 2..3) to transcript, fire Stop #2, and drain via worker!
        {
            let mut f = fs::OpenOptions::new().append(true).open(&transcript)?;
            writeln!(
                f,
                "{{\"role\":\"user\",\"content\":\"Segment 2 turn 2 online\"}}"
            )?;
            writeln!(
                f,
                "{{\"role\":\"assistant\",\"content\":\"Segment 2 turn 3 online\"}}"
            )?;
        }
        let s2 = run_cli(
            &canon_client_notes,
            &client_home,
            &["hook", "claude-code"],
            &auth_env,
            Some(&stop1_payload),
        )?;
        assert_eq!(s2.code, 0, "stderr: {}", s2.stderr);

        // Drain deterministically in foreground if detached worker hasn't finished yet.
        for _ in 0..40 {
            if client_sessions.count_remote_outbox_by_status("pending")? == 0 {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        if client_sessions.count_remote_outbox_by_status("pending")? > 0 {
            let w_out = run_cli(
                &canon_client_notes,
                &client_home,
                &[
                    "worker",
                    "--drain-remote-outbox",
                    canon_client_notes.to_str().ok_or("utf8")?,
                ],
                &auth_env,
                None,
            )?;
            assert_eq!(w_out.code, 0, "foreground drain failed: {}", w_out.stderr);
        }

        // Verify server sessions.db has exact FIFO order [0, 1, 2, 3] and ZERO raw secret!
        let srv_cfg = ResolvedConfig::load_for_home(
            &srv_notes,
            &FireclickHome::from_path(&srv_home),
            &|_| None,
        )?;
        let srv_sessions = fc_core::SessionArchive::open(&srv_cfg.workspace.sessions_db_path)?;
        let turns = srv_sessions.read_session_turns(
            &fc_core::SessionQueryContext::same_project(&srv_cfg.workspace.project_id),
            "remote-fifo-sess-1",
            0,
            20,
        )?;
        assert_eq!(turns.len(), 4, "expected 4 FIFO turns on server: {turns:?}");
        assert!(turns[0].content.starts_with("Segment 1 turn 0"));
        assert!(!turns[0].content.contains(canary_secret));
        assert_eq!(turns[1].content, "Segment 1 turn 1 acknowledged");
        assert_eq!(turns[2].content, "Segment 2 turn 2 online");
        assert_eq!(turns[3].content, "Segment 2 turn 3 online");

        // R3-H8: Three consecutive incremental inline Stop events MUST deliver all 6 turns in order!
        for (u, a) in [
            ("Inline prompt A", "Inline reply A"),
            ("Inline prompt B", "Inline reply B"),
            ("Inline prompt C", "Inline reply C"),
        ] {
            let inc_payload = json!({
                "hook_event_name": "Stop",
                "cwd": canon_client_notes.display().to_string(),
                "session_id": "remote-inline-seq-1",
                "lastUserInput": u,
                "last_assistant_message": a
            })
            .to_string();
            let r = run_cli(
                &canon_client_notes,
                &client_home,
                &["hook", "claude-code"],
                &auth_env,
                Some(&inc_payload),
            )?;
            assert_eq!(r.code, 0, "inline stop failed: {}", r.stderr);
        }
        let w_inc = run_cli(
            &canon_client_notes,
            &client_home,
            &[
                "worker",
                "--drain-remote-outbox",
                canon_client_notes.to_str().ok_or("utf8")?,
            ],
            &auth_env,
            None,
        )?;
        assert_eq!(w_inc.code, 0, "inline drain failed: {}", w_inc.stderr);
        let inc_turns = srv_sessions.read_session_turns(
            &fc_core::SessionQueryContext::same_project(&srv_cfg.workspace.project_id),
            "remote-inline-seq-1",
            0,
            20,
        )?;
        assert_eq!(
            inc_turns.len(),
            6,
            "R3-H8: 3 incremental inline Stops must deliver all 6 turns (not drop Stop 2+): {inc_turns:?}"
        );
        assert_eq!(inc_turns[0].content, "Inline prompt A");
        assert_eq!(inc_turns[2].content, "Inline prompt B");
        assert_eq!(inc_turns[4].content, "Inline prompt C");

        // Replay exact same job #1 delivery_id -> MUST produce ZERO duplicate turns!
        let replay_out = run_cli(
            &canon_client_notes,
            &client_home,
            &[
                "worker",
                "--after-stop",
                replay_job1_copy.to_str().ok_or("utf8")?,
            ],
            &auth_env,
            None,
        )?;
        assert_eq!(replay_out.code, 0, "replay failed: {}", replay_out.stderr);
        assert_eq!(
            srv_sessions.session_turn_count("remote-fifo-sess-1")?,
            4,
            "idempotent replay of delivery_id must add 0 duplicate turns"
        );

        // Destination mismatch quarantine: enqueue a row addressed to another remote URL -> MUST be marked quarantined!
        let foreign_job_path = tmp.path().join("foreign-job.json");
        fs::write(
            &foreign_job_path,
            json!({
                "cwd": canon_client_notes.display().to_string(),
                "session_id": "foreign-sess-1",
                "from_turn": 0,
                "to_turn": 0,
                "transcript_excerpt": "",
                "harness": "claude-code",
                "title": "Foreign",
                "remote_turns": [{"role":"user","content":"MUST_NOT_LAND_ON_NEW_SERVER"}],
                "destination_url": "http://127.0.0.1:19999",
                "delivery_id": "foreign-delivery-1",
                "seq": 1
            })
            .to_string(),
        )?;
        let q_drain = run_cli(
            &canon_client_notes,
            &client_home,
            &[
                "worker",
                "--after-stop",
                foreign_job_path.to_str().ok_or("utf8")?,
            ],
            &auth_env,
            None,
        )?;
        assert_eq!(
            q_drain.code, 0,
            "quarantine drain failed: {}",
            q_drain.stderr
        );
        assert_eq!(
            client_sessions.count_remote_outbox_by_status("quarantined")?,
            1,
            "destination-mismatched queued row must be marked quarantined in SQLite remote_l2_outbox"
        );
        assert_eq!(
            srv_sessions.session_turn_count("foreign-sess-1")?,
            0,
            "quarantined job must NEVER be delivered to the newly mounted server"
        );

        // 4b. R3-H1: Director knowledge brief over `/v1/space` (direct AND via `fc_code`) MUST NOT disclose GlobalUser canary!
        let brief_out = run_cli(
            &canon_client_notes,
            &client_home,
            &[
                "mcp-call",
                "fc_search",
                r#"{"target":"brief","query":"HOST_GLOBAL_USER_CANARY_999 tea"}"#,
            ],
            &auth_env,
            None,
        )?;
        assert_eq!(brief_out.code, 0, "stderr: {}", brief_out.stderr);
        assert!(
            !brief_out.stdout.contains("HOST_GLOBAL_USER_CANARY_999")
                && !brief_out.stdout.contains("global-brief-canary"),
            "R3-H1: /v1/space director brief must NEVER disclose host GlobalUser memory: {}",
            brief_out.stdout
        );
        let code_brief_out = run_cli(
            &canon_client_notes,
            &client_home,
            &[
                "mcp-call",
                "fc_code",
                r#"{"code":"return fc.kb.brief('HOST_GLOBAL_USER_CANARY_999 tea');"}"#,
            ],
            &auth_env,
            None,
        )?;
        assert_eq!(code_brief_out.code, 0, "stderr: {}", code_brief_out.stderr);
        assert!(
            !code_brief_out
                .stdout
                .contains("HOST_GLOBAL_USER_CANARY_999")
                && !code_brief_out.stdout.contains("global-brief-canary"),
            "R3-H1: /v1/space fc_code brief must NEVER disclose host GlobalUser memory: {}",
            code_brief_out.stdout
        );

        // R3-H2: Code Mode `fc.kb.withdraw` MUST enforce human_decided provenance & `fc.leases.list` must enforce layer gate!
        let code_withdraw_denied = run_cli(
            &canon_client_notes,
            &client_home,
            &[
                "mcp-call",
                "fc_code",
                r#"{"code":"return fc.kb.withdraw('rule-immutable-tea');"}"#,
            ],
            &auth_env,
            None,
        )?;
        assert_ne!(
            code_withdraw_denied.code, 0,
            "R3-H2: fc.kb.withdraw must enforce provenance on human_decided entries: {}",
            code_withdraw_denied.stdout
        );
        let code_lease_denied = run_cli(
            &canon_client_notes,
            &client_home,
            &[
                "mcp-call",
                "fc_code",
                r#"{"code":"return fc.leases.list();"}"#,
            ],
            &auth_env,
            None,
        )?;
        assert_ne!(
            code_lease_denied.code, 0,
            "R3-H2: fc.leases.list must reject when workflow layer is disabled"
        );

        // R3-H3: Code Mode `fc.catalog.search` MUST NOT spawn bridged stdio MCP servers or expose bridge metadata!
        let cat_mcp_denied = run_cli(
            &canon_client_notes,
            &client_home,
            &[
                "mcp-call",
                "fc_code",
                r#"{"code":"return fc.catalog.search('bridge', { kind: 'mcp' });"}"#,
            ],
            &auth_env,
            None,
        )?;
        assert_ne!(
            cat_mcp_denied.code, 0,
            "R3-H3: fc.catalog.search(kind:'mcp') must fail over /v1/space"
        );
        let cat_all = run_cli(
            &canon_client_notes,
            &client_home,
            &[
                "mcp-call",
                "fc_code",
                r#"{"code":"return fc.catalog.search('bridge');"}"#,
            ],
            &auth_env,
            None,
        )?;
        assert_eq!(cat_all.code, 0, "stderr: {}", cat_all.stderr);
        assert!(
            !cat_all.stdout.contains("fake_bridge") && !bridge_marker.exists(),
            "R3-H3: fc.catalog.search must NEVER spawn bridged MCP servers or disclose bridge metadata: {}",
            cat_all.stdout
        );

        // 4c. R2-H3: `/v1/space` rejects cross-project secretary, host admin, cross-store scope, AND sandbox-escaping fc_code!
        for (tool, args) in [
            (
                "fc_batch",
                json!({"secretary_answer":{"project":other_slug,"decision_id":other_dec.id,"answer":"pwned"}}).to_string(),
            ),
            ("fc_status", r#"{"mode":"secretary"}"#.to_string()),
            ("fc_status", r#"{"mode":"projects"}"#.to_string()),
            ("fc_doctor", r#"{"prune_empty":true}"#.to_string()),
            ("fc_search", r#"{"target":"kb","query":"x","scope":"user"}"#.to_string()),
            ("fc_code", r#"{"code":"return fc.projects.list();"}"#.to_string()),
            ("fc_code", r#"{"code":"return fc.portfolio();"}"#.to_string()),
            ("fc_code", r#"{"code":"return fc.mcp.list();"}"#.to_string()),
            ("fc_code", r#"{"code":"return fc.kb.query({ query: 'x', scope: 'user' });"}"#.to_string()),
            (
                "fc_code",
                json!({"code": format!("return fc.batch({{ secretary_answer: {{ project: '{}', decision_id: '{}', answer: 'pwned' }} }});", other_slug, other_dec.id)}).to_string(),
            ),
        ] {
            let res = run_cli(
                &canon_client_notes,
                &client_home,
                &["mcp-call", tool, &args],
                &auth_env,
                None,
            )?;
            assert_ne!(
                res.code, 0,
                "/v1/space must reject {tool} {args}: stdout={}",
                res.stdout
            );
            assert!(
                res.stderr.contains("[fc_authz]") || res.stdout.contains("[fc_authz]"),
                "expected [fc_authz] for {tool} {args}, got stdout={} stderr={}",
                res.stdout,
                res.stderr
            );
        }
        // Verify second host project's decision remained untouched and still open!
        let check_other =
            AppRuntime::open_for_home(&other_proj, FireclickHome::from_path(&srv_home))?;
        let dec_after = check_other
            .store
            .get_entry(&other_dec.id)?
            .ok_or("missing other decision")?;
        assert!(
            dec_after.open_decision,
            "second host project's open decision must remain untouched"
        );

        // 4c. R2-H10: Multi-workspace hook (`[local_repo, client_notes]`) targeting `client_notes`
        //     delivers remote brief and NEVER materializes a local `store.db` for `client_notes`!
        let local_repo = tmp.path().join("local-companion-repo");
        init_git_repo(&local_repo)?;
        fs::write(local_repo.join("README.md"), "# Local Repo\n")?;
        git_commit_all(&local_repo, "init local")?;
        let canon_local_repo = fs::canonicalize(&local_repo)?;

        let mw_pre = json!({
            "hook_event_name": "PreToolUse",
            "workspacePaths": [
                canon_local_repo.display().to_string(),
                canon_client_notes.display().to_string()
            ],
            "session_id": "mw-remote-sess-1",
            "tool_name": "Write",
            "tool_input": {
                "file_path": canon_client_notes.join("notes/tea.md").display().to_string(),
                "content": "# Tea\n"
            }
        })
        .to_string();
        let h_mw_pre = run_cli(
            &canon_local_repo,
            &client_home,
            &["hook", "claude-code"],
            &auth_env,
            Some(&mw_pre),
        )?;
        assert_eq!(h_mw_pre.code, 0, "stderr: {}", h_mw_pre.stderr);

        let mw_turn = json!({
            "hook_event_name": "UserPromptSubmit",
            "workspacePaths": [
                canon_local_repo.display().to_string(),
                canon_client_notes.display().to_string()
            ],
            "session_id": "mw-remote-sess-1",
            "prompt": "How should I steep tea in client-notes?"
        })
        .to_string();
        let h_mw_turn = run_cli(
            &canon_local_repo,
            &client_home,
            &["hook", "claude-code"],
            &auth_env,
            Some(&mw_turn),
        )?;
        assert_eq!(h_mw_turn.code, 0, "stderr: {}", h_mw_turn.stderr);
        assert!(
            h_mw_turn.stdout.contains("Preferred green tea")
                && h_mw_turn.stdout.contains("[fc_multi_workspace]"),
            "multi-workspace TurnStart routed to remote mount must deliver remote brief with multi-workspace notice: {}",
            h_mw_turn.stdout
        );
        assert!(
            !client_cfg_dir.join("store.db").exists(),
            "R2-H10: multi-workspace hook targeting remote mount must NEVER create local store.db at {}",
            client_cfg_dir.display()
        );

        // R3-H9: Touch BOTH `local_repo` and `client_notes` in the same multi-workspace session, then
        // fire Stop -> MUST NOT push ambiguous shared transcript to the remote server!
        let mw_local_pre = json!({
            "hook_event_name": "PreToolUse",
            "workspacePaths": [
                canon_local_repo.display().to_string(),
                canon_client_notes.display().to_string()
            ],
            "session_id": "mw-remote-sess-1",
            "tool_name": "Write",
            "tool_input": {
                "file_path": canon_local_repo.join("README.md").display().to_string(),
                "content": "# Updated Local\n"
            }
        })
        .to_string();
        let _ = run_cli(
            &canon_local_repo,
            &client_home,
            &["hook", "claude-code"],
            &auth_env,
            Some(&mw_local_pre),
        )?;
        let mw_stop = json!({
            "hook_event_name": "Stop",
            "workspacePaths": [
                canon_local_repo.display().to_string(),
                canon_client_notes.display().to_string()
            ],
            "session_id": "mw-remote-sess-1",
            "lastUserInput": "Cross-repo secret canary from local_repo",
            "last_assistant_message": "Done editing both"
        })
        .to_string();
        let h_mw_stop = run_cli(
            &canon_local_repo,
            &client_home,
            &["hook", "claude-code"],
            &auth_env,
            Some(&mw_stop),
        )?;
        assert_eq!(h_mw_stop.code, 0, "stderr: {}", h_mw_stop.stderr);
        assert_remote_stop_blocked(
            &canon_client_notes,
            &client_home,
            &client_sessions,
            &srv_sessions,
            "mw-remote-sess-1",
            &auth_env,
            "R3-H9 ambiguous multi-workspace Stop touching >=2 roots",
        )?;

        Ok(())
    })();

    let _ = srv.kill();
    let _ = srv.wait();
    online_res
}

/// Reusable end-to-end negative delivery assertion fixture verifying all 4 boundaries (R9-M1):
/// 1. 0 archived turns in client `sessions.db`
/// 2. 0 pending rows in client `remote_l2_outbox` for `client_ws`
/// 3. Explicit foreground `fireclick worker --drain-remote-outbox` exits 0
/// 4. 0 turns delivered to `srv_sessions` after explicit drain
fn assert_remote_stop_blocked(
    client_ws: &Path,
    client_home: &Path,
    client_sessions: &fc_core::SessionArchive,
    srv_sessions: &fc_core::SessionArchive,
    sid: &str,
    auth_env: &[(&str, &str)],
    label: &str,
) -> Result<(), Box<dyn std::error::Error>> {
    let ws_key = fc_core::canonical_workspace_key(client_ws);
    assert_eq!(
        client_sessions.session_turn_count(sid)?,
        0,
        "{label}: client sessions.db must record 0 archived turns when blocked"
    );
    assert_eq!(
        client_sessions.count_remote_outbox_by_status_for_workspace(&ws_key, "pending")?,
        0,
        "{label}: client outbox must have 0 pending rows immediately after blocked Stop"
    );
    assert_eq!(
        run_cli(
            client_ws,
            client_home,
            &[
                "worker",
                "--drain-remote-outbox",
                client_ws.to_str().ok_or("utf8")?
            ],
            auth_env,
            None,
        )?
        .code,
        0,
        "{label}: foreground outbox drain must exit cleanly"
    );
    assert_eq!(
        srv_sessions.session_turn_count(sid)?,
        0,
        "{label}: remote server must have 0 turns after explicit drain"
    );
    Ok(())
}

fn spawn_test_serve(
    srv_ws: &Path,
    srv_home: &Path,
    bearer_tok: &str,
) -> Result<(std::process::Child, String), Box<dyn std::error::Error>> {
    let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
    let port = listener.local_addr()?.port();
    drop(listener);
    let bind_addr = format!("127.0.0.1:{port}");
    let base_url = format!("http://{bind_addr}");

    let mut srv = Command::new(bin_path())
        .args([
            "--cwd",
            srv_ws.to_str().ok_or("utf8")?,
            "serve",
            "--bind",
            &bind_addr,
            "--public-url",
            &base_url,
            "--enable-docs",
        ])
        .env("FIRECLICK_HOME", srv_home)
        .env("FIRECLICK_OFFLINE", "1")
        .env("FIRECLICK_EMBED_PROVIDER", "deterministic")
        .env("FIRECLICK_LLM_MODE", "off")
        .env("FIRECLICK_SERVE_BEARER_TOKEN", bearer_tok)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;

    let http = fc_ai::build_http_client(
        std::time::Duration::from_secs(2),
        std::time::Duration::from_secs(5),
    );
    for _ in 0..80 {
        let req = http.get(format!("{base_url}/healthz"));
        if fc_ai::block_on_io(async move {
            req.send()
                .await
                .map(|r| r.status().is_success())
                .map_err(|e| e.to_string())
        })
        .unwrap_or(false)
        {
            return Ok((srv, base_url));
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    let _ = srv.kill();
    let _ = srv.wait();
    Err("test serve failed to become healthy".into())
}

fn send_mcp_rpc(
    mcp_in: &mut std::process::ChildStdin,
    mcp_out: &mut std::io::BufReader<std::process::ChildStdout>,
    req: &Value,
) -> Result<Value, Box<dyn std::error::Error>> {
    use std::io::BufRead as _;
    writeln!(mcp_in, "{req}")?;
    mcp_in.flush()?;
    let mut line = String::new();
    mcp_out.read_line(&mut line)?;
    Ok(serde_json::from_str(line.trim())?)
}

#[test]
fn round5_remote_edit_local_read_isolation_persistent_mcp_mount_replacement_and_linked_worktree_partitioning()
-> Result<(), Box<dyn std::error::Error>> {
    use std::io::{BufRead as _, BufReader};

    let tmp = TempDir::new()?;

    // Two independent remote servers: Server X and Server Y.
    let srv_x_home = tmp.path().join("srv-x-home");
    let srv_x_ws = tmp.path().join("srv-x-ws");
    let srv_y_home = tmp.path().join("srv-y-home");
    let srv_y_ws = tmp.path().join("srv-y-ws");
    for ws in [&srv_x_ws, &srv_y_ws] {
        fs::create_dir_all(ws.join(".fireclick"))?;
        fs::write(
            ws.join(".fireclick/config.toml"),
            "layers = [\"knowledge\", \"tasks\"]\n[projection]\nformat = \"none\"\n[docs]\nenabled = true\ninbox_dir = \"_inbox\"\nwritable_dirs = [\"_inbox\"]\n",
        )?;
        fs::create_dir_all(ws.join("_inbox"))?;
    }
    let tok_x = "fc-r5-token-server-x";
    let tok_y = "fc-r5-token-server-y";
    let (mut srv_x, url_x) = spawn_test_serve(&srv_x_ws, &srv_x_home, tok_x)?;
    let (mut srv_y, url_y) = spawn_test_serve(&srv_y_ws, &srv_y_home, tok_y)?;

    let body_res = (|| -> Result<(), Box<dyn std::error::Error>> {
        let client_home = tmp.path().join("client-home");
        fs::create_dir_all(&client_home)?;

        // Seed credentials for Server X and Server Y via the real `fireclick auth login` CLI!
        let write_client_tokens =
            |valid_x: bool, valid_y: bool| -> Result<(), Box<dyn std::error::Error>> {
                let x_tok = if valid_x { tok_x } else { "fc-invalid-x-token" };
                let y_tok = if valid_y { tok_y } else { "fc-invalid-y-token" };
                assert_eq!(
                    run_cli(
                        tmp.path(),
                        &client_home,
                        &[
                            "auth",
                            "login",
                            "--remote",
                            &url_x,
                            "--bearer-token",
                            x_tok,
                            "--file-only",
                        ],
                        &[],
                        None,
                    )?
                    .code,
                    0
                );
                assert_eq!(
                    run_cli(
                        tmp.path(),
                        &client_home,
                        &[
                            "auth",
                            "login",
                            "--remote",
                            &url_y,
                            "--bearer-token",
                            y_tok,
                            "--file-only",
                        ],
                        &[],
                        None,
                    )?
                    .code,
                    0
                );
                Ok(())
            };
        write_client_tokens(true, true)?;

        // =========================================================================
        // 1. Round 5 Gate #1 (High 1): Remote edit + Local read -> ZERO remote deliveries!
        // =========================================================================
        let remote_a = tmp.path().join("remote-ws-a");
        let local_b = tmp.path().join("local-repo-b");
        fs::create_dir_all(&remote_a)?;
        init_git_repo(&local_b)?;
        fs::write(local_b.join("private.txt"), "PRIVATE_B_CANARY_98765\n")?;
        git_commit_all(&local_b, "init local b")?;
        let canon_a = fs::canonicalize(&remote_a)?;
        let canon_b = fs::canonicalize(&local_b)?;

        fs::write(
            client_home.join("config.toml"),
            format!(
                "[mounts.\"{}\"]\nbackend = \"remote\"\nurl = \"{url_x}\"\n",
                canon_a.display()
            ),
        )?;

        let mw_session = "r5-remote-edit-local-read-1";
        let secret_fname_canary = concat!("sk", "-proj-FileNameSecret1234567890ABCDEF");
        let secret_file_in_b = canon_b.join(format!("{secret_fname_canary}.txt"));
        fs::write(&secret_file_in_b, "secret content\n")?;

        // Step A: Read private file in local B (`PostToolUse` records surfaced_files in B).
        let read_b_payload = json!({
            "hook_event_name": "PostToolUse",
            "workspacePaths": [canon_a.display().to_string(), canon_b.display().to_string()],
            "session_id": mw_session,
            "tool_name": "Read",
            "tool_input": { "file_path": secret_file_in_b.display().to_string() }
        })
        .to_string();
        assert_eq!(
            run_cli(
                &canon_a,
                &client_home,
                &["hook", "claude-code"],
                &[],
                Some(&read_b_payload)
            )?
            .code,
            0
        );

        // R4-M1: Verify `hook-state-*.json` for local B scrubbed the provider token inside the surfaced filename!
        let b_res = fc_core::WorkspaceResolution::resolve(
            &canon_b,
            &FireclickHome::from_path(&client_home),
        );
        let b_ws_tag =
            fc_core::short_sha256_hex(&fc_core::canonical_workspace_key(&b_res.workspace_root));
        let mw_sess_tag = fc_core::short_sha256_hex(mw_session);
        let b_hook_state_path = b_res
            .store_dir
            .join(format!("hook-state-{b_ws_tag}-{mw_sess_tag}.json"));
        let b_hook_state_raw = fs::read_to_string(&b_hook_state_path)?;
        assert!(
            !b_hook_state_raw.contains(secret_fname_canary),
            "R4-M1: persisted hook-state surfaced_files must redact secrets in filenames: {b_hook_state_raw}"
        );

        // Step B: Edit a file in remote A (`PreToolUse` records edited_files ONLY in A -> edited=[A], touched=[A, B]).
        let edit_a_payload = json!({
            "hook_event_name": "PreToolUse",
            "workspacePaths": [canon_a.display().to_string(), canon_b.display().to_string()],
            "session_id": mw_session,
            "tool_name": "Write",
            "tool_input": {
                "file_path": canon_a.join("note.md").display().to_string(),
                "content": "# Note\n"
            }
        })
        .to_string();
        assert_eq!(
            run_cli(
                &canon_a,
                &client_home,
                &["hook", "claude-code"],
                &[],
                Some(&edit_a_payload)
            )?
            .code,
            0
        );

        // Step C: Submit Stop containing local B's private canary -> MUST NOT enqueue or deliver to Server X!
        let stop_ab = json!({
            "hook_event_name": "Stop",
            "workspacePaths": [canon_a.display().to_string(), canon_b.display().to_string()],
            "session_id": mw_session,
            "lastUserInput": "Summarize PRIVATE_B_CANARY_98765 and update note.md",
            "last_assistant_message": "Updated note.md using PRIVATE_B_CANARY_98765."
        })
        .to_string();
        assert_eq!(
            run_cli(
                &canon_a,
                &client_home,
                &["hook", "claude-code"],
                &[],
                Some(&stop_ab)
            )?
            .code,
            0
        );

        let a_res = fc_core::WorkspaceResolution::resolve(
            &canon_a,
            &FireclickHome::from_path(&client_home),
        );
        let a_sessions = fc_core::SessionArchive::open(&a_res.sessions_db_path)?;
        let srv_x_cfg = ResolvedConfig::load_for_home(
            &srv_x_ws,
            &FireclickHome::from_path(&srv_x_home),
            &|_| None,
        )?;
        let srv_x_sessions = fc_core::SessionArchive::open(&srv_x_cfg.workspace.sessions_db_path)?;
        assert_remote_stop_blocked(
            &canon_a,
            &client_home,
            &a_sessions,
            &srv_x_sessions,
            mw_session,
            &[],
            "R4-H1 remote edit + local read multi-workspace Stop",
        )?;

        // =========================================================================
        // 2. Round 5 Gate #2 (High 2) + Medium 6: Persistent stdio MCP default mount replacement!
        //    Spawn ONE persistent `fireclick mcp` process inside `remote_a` (mounted to X),
        //    repoint mount to Y (NO roots/list refresh!), then unmounted to local (NO roots/list),
        //    and verify ZERO requests hit the previous destination!
        // =========================================================================
        let mut mcp_child = Command::new(bin_path())
            .args(["--cwd", canon_a.to_str().ok_or("utf8")?, "mcp"])
            .env("FIRECLICK_HOME", &client_home)
            .env("FIRECLICK_OFFLINE", "1")
            .env("FIRECLICK_EMBED_PROVIDER", "deterministic")
            .env("FIRECLICK_LLM_MODE", "off")
            .env("FIRECLICK_NO_KEYCHAIN", "1")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;

        let mut mcp_in = mcp_child.stdin.take().ok_or("mcp stdin")?;
        let mut mcp_out = BufReader::new(mcp_child.stdout.take().ok_or("mcp stdout")?);

        // Initialize with roots capability.
        let init_resp = send_mcp_rpc(
            &mut mcp_in,
            &mut mcp_out,
            &json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "initialize",
                "params": {
                    "protocolVersion": "2024-11-05",
                    "capabilities": { "roots": { "listChanged": true } },
                    "clientInfo": { "name": "r5-test", "version": "1.0" }
                }
            }),
        )?;
        assert!(
            init_resp.get("result").is_some(),
            "init failed: {init_resp}"
        );

        // Default `fc_search` (no `cwd`) -> hits Server X!
        let s1 = send_mcp_rpc(
            &mut mcp_in,
            &mut mcp_out,
            &json!({
                "jsonrpc": "2.0",
                "id": 2,
                "method": "tools/call",
                "params": { "name": "fc_search", "arguments": { "target": "kb", "query": "check" } }
            }),
        )?;
        assert_ne!(
            s1["result"]["isError"].as_bool(),
            Some(true),
            "initial default search failed: {s1}"
        );

        // Replace mount for `canon_a` from Server X -> Server Y WITHOUT issuing `roots/list`!
        fs::write(
            client_home.join("config.toml"),
            format!(
                "[mounts.\"{}\"]\nbackend = \"remote\"\nurl = \"{url_y}\"\n",
                canon_a.display()
            ),
        )?;

        // Default `fc_batch` (no `cwd`) -> MUST route exclusively to Server Y (ZERO writes to Server X)!
        let b_y = send_mcp_rpc(
            &mut mcp_in,
            &mut mcp_out,
            &json!({
                "jsonrpc": "2.0",
                "id": 3,
                "method": "tools/call",
                "params": {
                    "name": "fc_batch",
                    "arguments": {
                        "entries": [{
                            "kind": "fact",
                            "authority": "agent_observed",
                            "title": "Mounted To Server Y Only",
                            "body": "SERVER_Y_EXCLUSIVE_CANARY_4242"
                        }]
                    }
                }
            }),
        )?;
        assert_ne!(
            b_y["result"]["isError"].as_bool(),
            Some(true),
            "post-rebind default batch to Y failed: {b_y}"
        );

        let srv_x_store =
            fc_core::KnowledgeStore::open_read_only(&srv_x_cfg.workspace.store_db_path)?;
        let srv_y_cfg = ResolvedConfig::load_for_home(
            &srv_y_ws,
            &FireclickHome::from_path(&srv_y_home),
            &|_| None,
        )?;
        let srv_y_store =
            fc_core::KnowledgeStore::open_read_only(&srv_y_cfg.workspace.store_db_path)?;
        assert!(
            srv_x_store
                .list_active_entries()?
                .iter()
                .all(|e| !e.body.contains("SERVER_Y_EXCLUSIVE_CANARY_4242")),
            "R4-H2: Server X must NEVER receive writes after default workspace mount switched to Server Y"
        );
        assert!(
            srv_y_store
                .list_active_entries()?
                .iter()
                .any(|e| e.body.contains("SERVER_Y_EXCLUSIVE_CANARY_4242")),
            "R4-H2: Server Y must receive the default write immediately after mount switch"
        );

        // Now remove remote mount (switch `canon_a` to local mode) WITHOUT `roots/list`, and configure it as a local workspace.
        fs::create_dir_all(canon_a.join(".fireclick"))?;
        fs::write(
            canon_a.join(".fireclick/config.toml"),
            "layers = [\"knowledge\", \"tasks\"]\n[projection]\nformat = \"none\"\n",
        )?;
        fs::write(client_home.join("config.toml"), "")?;
        let b_local = send_mcp_rpc(
            &mut mcp_in,
            &mut mcp_out,
            &json!({
                "jsonrpc": "2.0",
                "id": 4,
                "method": "tools/call",
                "params": {
                    "name": "fc_batch",
                    "arguments": {
                        "entries": [{
                            "kind": "fact",
                            "authority": "agent_observed",
                            "title": "Switched Back To Local",
                            "body": "LOCAL_AFTER_UNMOUNT_CANARY_9999"
                        }]
                    }
                }
            }),
        )?;
        assert_ne!(
            b_local["result"]["isError"].as_bool(),
            Some(true),
            "post-unmount local batch failed: {b_local}"
        );
        assert!(
            srv_y_store
                .list_active_entries()?
                .iter()
                .all(|e| !e.body.contains("LOCAL_AFTER_UNMOUNT_CANARY_9999")),
            "R4-H2: Server Y must receive ZERO writes after mount was removed back to local"
        );

        // R4-M6: Trigger `notifications/roots/list_changed` and reply with ONE valid root + ONE nonexistent root!
        // Server must NOT collapse to a single-root default binding!
        writeln!(
            mcp_in,
            "{}",
            json!({ "jsonrpc": "2.0", "method": "notifications/roots/list_changed" })
        )?;
        mcp_in.flush()?;
        let mut roots_req_line = String::new();
        mcp_out.read_line(&mut roots_req_line)?;
        let roots_req: Value = serde_json::from_str(roots_req_line.trim())?;
        let roots_req_id = roots_req["id"].as_str().ok_or("missing roots req id")?;
        writeln!(
            mcp_in,
            "{}",
            json!({
                "jsonrpc": "2.0",
                "id": roots_req_id,
                "result": {
                    "roots": [
                        { "uri": format!("file://{}", canon_b.display()) },
                        { "uri": "file:///nonexistent/fireclick-missing-root-r4-m6" }
                    ]
                }
            })
        )?;
        mcp_in.flush()?;

        // Unqualified call MUST fail closed (never silently bind `canon_b` as single default)!
        let partial_fail = send_mcp_rpc(
            &mut mcp_in,
            &mut mcp_out,
            &json!({
                "jsonrpc": "2.0",
                "id": 5,
                "method": "tools/call",
                "params": { "name": "fc_search", "arguments": { "target": "kb", "query": "anything" } }
            }),
        )?;
        assert_eq!(
            partial_fail["result"]["isError"].as_bool(),
            Some(true),
            "R4-M6: partially malformed roots/list must reject unqualified calls instead of binding valid root: {partial_fail}"
        );
        // Explicit `cwd` for `canon_b` STILL works cleanly!
        let explicit_ok = send_mcp_rpc(
            &mut mcp_in,
            &mut mcp_out,
            &json!({
                "jsonrpc": "2.0",
                "id": 6,
                "method": "tools/call",
                "params": { "name": "fc_search", "arguments": { "cwd": canon_b.display().to_string(), "target": "kb", "query": "anything" } }
            }),
        )?;
        assert_ne!(
            explicit_ok["result"]["isError"].as_bool(),
            Some(true),
            "R4-M6: explicit cwd must still succeed after partial roots error: {explicit_ok}"
        );

        drop(mcp_in);
        let _ = mcp_child.kill();
        let _ = mcp_child.wait();

        // =========================================================================
        // 3. Round 5 Gate #6 (High 6): Linked Git worktrees mounted to independent servers X & Y
        //    (plus local linked worktree C) sharing ONE `sessions.db`!
        // =========================================================================
        let main_repo = tmp.path().join("linked-main");
        init_git_repo(&main_repo)?;
        fs::write(main_repo.join("README.md"), "# Linked Repo\n")?;
        git_commit_all(&main_repo, "init linked repo")?;

        let wt_x = tmp.path().join("linked-wt-x");
        let wt_y = tmp.path().join("linked-wt-y");
        let wt_local = tmp.path().join("linked-wt-local");
        for (wt, branch) in [(&wt_x, "wt-x"), (&wt_y, "wt-y"), (&wt_local, "wt-local")] {
            assert!(
                Command::new("git")
                    .current_dir(&main_repo)
                    .args(["worktree", "add", "-b", branch, wt.to_str().ok_or("utf8")?])
                    .status()?
                    .success()
            );
        }
        let canon_wt_x = fs::canonicalize(&wt_x)?;
        let canon_wt_y = fs::canonicalize(&wt_y)?;
        let canon_wt_local = fs::canonicalize(&wt_local)?;

        // Confirm all three linked worktrees share ONE single `sessions.db`!
        let fc_home = FireclickHome::from_path(&client_home);
        let rx_res = fc_core::WorkspaceResolution::resolve(&canon_wt_x, &fc_home);
        let ry_res = fc_core::WorkspaceResolution::resolve(&canon_wt_y, &fc_home);
        let rl_res = fc_core::WorkspaceResolution::resolve(&canon_wt_local, &fc_home);
        assert_eq!(rx_res.sessions_db_path, ry_res.sessions_db_path);
        assert_eq!(rx_res.sessions_db_path, rl_res.sessions_db_path);

        // Configure wt_x -> Server X, wt_y -> Server Y, wt_local -> local (unmounted).
        fs::write(
            client_home.join("config.toml"),
            format!(
                "[mounts.\"{}\"]\nbackend = \"remote\"\nurl = \"{url_x}\"\n\n[mounts.\"{}\"]\nbackend = \"remote\"\nurl = \"{url_y}\"\n",
                canon_wt_x.display(),
                canon_wt_y.display()
            ),
        )?;

        // Temporarily withhold Server X credentials so wt_x's Stop queues durably in shared `sessions.db`
        // without delivering yet (simulating X unavailable while Y is reachable!).
        write_client_tokens(false, true)?;
        let stop_wt_x = json!({
            "hook_event_name": "Stop",
            "session_id": "linked-sess-x",
            "lastUserInput": "Worktree X exclusive turn for server X",
            "last_assistant_message": "Done on X"
        })
        .to_string();
        assert_eq!(
            run_cli(
                &canon_wt_x,
                &client_home,
                &["hook", "claude-code"],
                &[],
                Some(&stop_wt_x)
            )?
            .code,
            0
        );
        // Drain wt_x once -> fails auth against X, leaving wt_x's row `pending` in shared `sessions.db`.
        let _ = run_cli(
            &canon_wt_x,
            &client_home,
            &[
                "worker",
                "--drain-remote-outbox",
                canon_wt_x.to_str().ok_or("utf8")?,
            ],
            &[],
            None,
        )?;
        let shared_sessions = fc_core::SessionArchive::open(&rx_res.sessions_db_path)?;
        let key_x = fc_core::canonical_workspace_key(&canon_wt_x);
        let key_y = fc_core::canonical_workspace_key(&canon_wt_y);
        assert_eq!(
            shared_sessions.count_remote_outbox_by_status_for_workspace(&key_x, "pending")?,
            1,
            "wt_x must have 1 pending delivery in shared sessions.db"
        );

        // Submit Stop from wt_y and drain wt_y -> MUST deliver wt_y's turns to Server Y and MUST NOT
        // quarantine wt_x's pending row!
        let stop_wt_y = json!({
            "hook_event_name": "Stop",
            "session_id": "linked-sess-y",
            "lastUserInput": "Worktree Y exclusive turn for server Y",
            "last_assistant_message": "Done on Y"
        })
        .to_string();
        assert_eq!(
            run_cli(
                &canon_wt_y,
                &client_home,
                &["hook", "claude-code"],
                &[],
                Some(&stop_wt_y)
            )?
            .code,
            0
        );
        let drain_y = run_cli(
            &canon_wt_y,
            &client_home,
            &[
                "worker",
                "--drain-remote-outbox",
                canon_wt_y.to_str().ok_or("utf8")?,
            ],
            &[],
            None,
        )?;
        assert_eq!(drain_y.code, 0, "wt_y drain stderr: {}", drain_y.stderr);
        assert_eq!(
            shared_sessions.count_remote_outbox_by_status_for_workspace(&key_y, "pending")?,
            0
        );
        assert_eq!(
            shared_sessions.count_remote_outbox_by_status_for_workspace(&key_x, "pending")?,
            1,
            "R4-H6: draining wt_y must NOT touch or quarantine wt_x's pending row"
        );
        assert_eq!(
            shared_sessions.count_remote_outbox_by_status("quarantined")?,
            0,
            "R4-H6: zero rows should be quarantined across independent mounts"
        );

        // Drain local-mode wt_local -> MUST ALSO leave wt_x's pending row completely untouched!
        let drain_local = run_cli(
            &canon_wt_local,
            &client_home,
            &[
                "worker",
                "--drain-remote-outbox",
                canon_wt_local.to_str().ok_or("utf8")?,
            ],
            &[],
            None,
        )?;
        assert_eq!(
            drain_local.code, 0,
            "wt_local drain stderr: {}",
            drain_local.stderr
        );
        assert_eq!(
            shared_sessions.count_remote_outbox_by_status_for_workspace(&key_x, "pending")?,
            1,
            "R4-H6: local linked worktree drain must NOT quarantine sibling remote worktree's valid jobs"
        );

        // Restore Server X credentials and drain wt_x -> delivers wt_x's queued row cleanly to Server X!
        write_client_tokens(true, true)?;
        let drain_x = run_cli(
            &canon_wt_x,
            &client_home,
            &[
                "worker",
                "--drain-remote-outbox",
                canon_wt_x.to_str().ok_or("utf8")?,
            ],
            &[],
            None,
        )?;
        assert_eq!(drain_x.code, 0, "wt_x drain stderr: {}", drain_x.stderr);
        assert_eq!(shared_sessions.count_remote_outbox_by_status("pending")?, 0);

        let srv_y_sessions = fc_core::SessionArchive::open(&srv_y_cfg.workspace.sessions_db_path)?;
        assert_eq!(srv_x_sessions.session_turn_count("linked-sess-x")?, 2);
        assert_eq!(srv_x_sessions.session_turn_count("linked-sess-y")?, 0);
        assert_eq!(srv_y_sessions.session_turn_count("linked-sess-y")?, 2);
        assert_eq!(srv_y_sessions.session_turn_count("linked-sess-x")?, 0);

        // =========================================================================
        // 4. R4-M2: Consecutive identical inline Stop turns + equal-length incremental `messages`!
        // =========================================================================
        let inline_sess = "r5-inline-repeat-1";
        let turn_start_1 = json!({
            "hook_event_name": "UserPromptSubmit",
            "session_id": inline_sess,
            "prompt": "run tests"
        })
        .to_string();
        let stop_repeat = json!({
            "hook_event_name": "Stop",
            "session_id": inline_sess,
            "lastUserInput": "run tests",
            "last_assistant_message": "all tests passed"
        })
        .to_string();
        // Turn 1: TurnStart -> Stop -> duplicate Stop replay (deduped)
        assert_eq!(
            run_cli(
                &canon_b,
                &client_home,
                &["hook", "claude-code"],
                &[],
                Some(&turn_start_1)
            )?
            .code,
            0
        );
        assert_eq!(
            run_cli(
                &canon_b,
                &client_home,
                &["hook", "claude-code"],
                &[],
                Some(&stop_repeat)
            )?
            .code,
            0
        );
        assert_eq!(
            run_cli(
                &canon_b,
                &client_home,
                &["hook", "claude-code"],
                &[],
                Some(&stop_repeat)
            )?
            .code,
            0
        );
        // Turn 2: New TurnStart -> IDENTICAL prompt & assistant message -> MUST NOT be dropped!
        assert_eq!(
            run_cli(
                &canon_b,
                &client_home,
                &["hook", "claude-code"],
                &[],
                Some(&turn_start_1)
            )?
            .code,
            0
        );
        assert_eq!(
            run_cli(
                &canon_b,
                &client_home,
                &["hook", "claude-code"],
                &[],
                Some(&stop_repeat)
            )?
            .code,
            0
        );
        let b_sessions = fc_core::SessionArchive::open(&b_res.sessions_db_path)?;
        assert_eq!(
            b_sessions.session_turn_count(inline_sess)?,
            4,
            "R4-M2: two distinct consecutive identical turns across TurnStart epochs must both archive (4 turns), while duplicate Stop callback is deduped"
        );

        // Equal-length incremental `messages` arrays (e.g. 2 messages on Stop #1, 2 different messages on Stop #2).
        let inc_msg_sess = "r5-equal-len-msgs";
        let stop_m1 = json!({
            "hook_event_name": "Stop",
            "session_id": inc_msg_sess,
            "messages": [
                { "role": "user", "content": "first incremental batch user" },
                { "role": "assistant", "content": "first incremental batch assistant" }
            ]
        })
        .to_string();
        let stop_m2 = json!({
            "hook_event_name": "Stop",
            "session_id": inc_msg_sess,
            "messages": [
                { "role": "user", "content": "second equal-length incremental batch user" },
                { "role": "assistant", "content": "second equal-length incremental batch assistant" }
            ]
        })
        .to_string();
        assert_eq!(
            run_cli(
                &canon_b,
                &client_home,
                &["hook", "claude-code"],
                &[],
                Some(&stop_m1)
            )?
            .code,
            0
        );
        assert_eq!(
            run_cli(
                &canon_b,
                &client_home,
                &["hook", "claude-code"],
                &[],
                Some(&stop_m2)
            )?
            .code,
            0
        );
        assert_eq!(
            b_sessions.session_turn_count(inc_msg_sess)?,
            4,
            "R4-M2: second equal-length non-prefix messages array must be archived incrementally"
        );

        // =========================================================================
        // 5. R4-H3 (decision pre-answer advances updated_at) + R4-L1 (human CLI surfaces projection warnings)!
        // =========================================================================
        let cli_warn_ws = tmp.path().join("cli-warn-ws");
        fs::create_dir_all(cli_warn_ws.join(".fireclick"))?;
        fs::create_dir_all(cli_warn_ws.join("_agent"))?;
        fs::write(
            cli_warn_ws.join(".fireclick/config.toml"),
            "layers = [\"knowledge\", \"tasks\"]\n[projection]\nformat = \"markdown\"\ndir = \"_agent\"\n",
        )?;
        // Pre-existing unowned `index.md` forces a projection warning while SQLite commits cleanly!
        fs::write(
            cli_warn_ws.join("_agent/index.md"),
            "# User Handwritten Index\n",
        )?;

        let open_dec = run_cli(
            &cli_warn_ws,
            &client_home,
            &[
                "decide",
                "open",
                "--title",
                "Release channel",
                "--body",
                "Pick channel",
                "--json",
            ],
            &[],
            None,
        )?;
        assert_eq!(open_dec.code, 0, "open decide stderr: {}", open_dec.stderr);
        let dec_v: Value = serde_json::from_str(&open_dec.stdout)?;
        let dec_id = dec_v["decision"]["id"]
            .as_str()
            .ok_or("missing dec id")?
            .to_string();
        let ts_before = dec_v["decision"]["updated_at"]
            .as_str()
            .ok_or("missing ts")?
            .to_string();

        // Pre-answer via human-readable CLI output -> must BOTH advance `updated_at` AND print `Warning (projection):`!
        let pre_ans_human = run_cli(
            &cli_warn_ws,
            &client_home,
            &[
                "decide",
                "open",
                "--id",
                &dec_id,
                "--title",
                "Release channel",
                "--pre-answer",
                "Use stable channel",
                "--source-quote",
                "Mike said stable",
            ],
            &[],
            None,
        )?;
        assert_eq!(
            pre_ans_human.code, 0,
            "pre-answer stderr: {}",
            pre_ans_human.stderr
        );
        assert!(
            pre_ans_human.stdout.contains("Warning (projection):"),
            "R4-L1: human-readable CLI decide output must display projection warning: {}",
            pre_ans_human.stdout
        );
        let warn_cfg = ResolvedConfig::load_for_home(&cli_warn_ws, &fc_home, &|_| None)?;
        let warn_store =
            fc_core::KnowledgeStore::open_read_only(&warn_cfg.workspace.store_db_path)?;
        let dec_after = warn_store.get_entry(&dec_id)?.ok_or("missing dec after")?;
        assert!(
            dec_after.updated_at.parse::<jiff::Timestamp>()?
                > ts_before.parse::<jiff::Timestamp>()?,
            "R4-H3: pre-answering an existing decision must strictly advance updated_at"
        );

        // Supersede via human-readable CLI output -> must ALSO print `Warning (projection):`!
        let sup_human = run_cli(
            &cli_warn_ws,
            &client_home,
            &[
                "kb",
                "supersede",
                &dec_id,
                "--title",
                "Release channel v2",
                "--body",
                "Updated",
                "--source-quote",
                "Mike confirmed",
            ],
            &[],
            None,
        )?;
        assert_eq!(sup_human.code, 0, "supersede stderr: {}", sup_human.stderr);
        assert!(
            sup_human.stdout.contains("Warning (projection):"),
            "R4-L1: human-readable CLI supersede output must display projection warning: {}",
            sup_human.stdout
        );

        // =========================================================================
        // 6. R5-H1 (Counterexample #1): Explicit `--cwd A` on a multi-workspace Stop carrying
        //    [A, B] after reading local B MUST STILL block remote transcript disclosure!
        // =========================================================================
        let explicit_cwd_mw_sess = "r5-h1-explicit-cwd-mw";
        fs::write(
            client_home.join("config.toml"),
            format!(
                "[mounts.\"{}\"]\nbackend = \"remote\"\nurl = \"{url_x}\"\n",
                canon_a.display()
            ),
        )?;
        let read_b_h1 = json!({
            "hook_event_name": "PostToolUse",
            "workspacePaths": [canon_a.display().to_string(), canon_b.display().to_string()],
            "session_id": explicit_cwd_mw_sess,
            "tool_name": "Read",
            "tool_input": { "file_path": canon_b.join("private.txt").display().to_string() }
        })
        .to_string();
        assert_eq!(
            run_cli(
                &canon_b,
                &client_home,
                &["hook", "claude-code"],
                &[],
                Some(&read_b_h1)
            )?
            .code,
            0
        );
        let stop_explicit_cwd = json!({
            "hook_event_name": "Stop",
            "workspacePaths": [canon_a.display().to_string(), canon_b.display().to_string()],
            "session_id": explicit_cwd_mw_sess,
            "lastUserInput": "Explicit cwd override canary PRIVATE_B_CANARY_98765",
            "last_assistant_message": "Done"
        })
        .to_string();
        assert_eq!(
            run_cli(
                &canon_a,
                &client_home,
                &[
                    "--cwd",
                    canon_a.to_str().ok_or("utf8")?,
                    "hook",
                    "claude-code"
                ],
                &[],
                Some(&stop_explicit_cwd),
            )?
            .code,
            0
        );
        assert_remote_stop_blocked(
            &canon_a,
            &client_home,
            &a_sessions,
            &srv_x_sessions,
            explicit_cwd_mw_sess,
            &[],
            "R5-H1 explicit --cwd on multi-workspace Stop",
        )?;

        // =========================================================================
        // 7. R5-H6 (Counterexample #6): Failed live config resolution during outbox drain MUST
        //    fail closed (release claim, retain pending row, send ZERO requests to server)!
        // =========================================================================
        let bad_cfg_sess = "r5-h6-bad-config-drain";
        let key_wt_x = fc_core::canonical_workspace_key(&canon_wt_x);
        let _ = shared_sessions.enqueue_remote_outbox(
            &key_wt_x,
            &url_x,
            bad_cfg_sess,
            "claude-code",
            Some("Fail Closed Test"),
            0,
            0,
            &[fc_core::TurnInput::new(
                "user",
                "Must NOT deliver when config is corrupt",
            )],
            None,
        )?;
        // Corrupt client_home/config.toml so `ResolvedConfig::load_for_home` fails!
        fs::write(
            client_home.join("config.toml"),
            "[[[invalid toml syntax ===\n",
        )?;
        let bad_drain = run_cli(
            &canon_wt_x,
            &client_home,
            &[
                "worker",
                "--drain-remote-outbox",
                canon_wt_x.to_str().ok_or("utf8")?,
            ],
            &[],
            None,
        )?;
        assert_ne!(
            bad_drain.code, 0,
            "R5-H6: drain must fail closed when mount configuration is unreadable/malformed"
        );
        assert_eq!(
            srv_x_sessions.session_turn_count(bad_cfg_sess)?,
            0,
            "R5-H6: Server X must receive ZERO deliveries when config fails to load"
        );
        assert_eq!(
            shared_sessions.count_remote_outbox_by_status_for_workspace(&key_wt_x, "pending")?,
            1,
            "R5-H6: pending row must remain cleanly retryable (not delivered, not quarantined)"
        );
        // Restore valid config.toml for remaining checks and drain cleanly!
        fs::write(
            client_home.join("config.toml"),
            format!(
                "[mounts.\"{}\"]\nbackend = \"remote\"\nurl = \"{url_x}\"\n",
                canon_wt_x.display()
            ),
        )?;
        assert_eq!(
            run_cli(
                &canon_wt_x,
                &client_home,
                &[
                    "worker",
                    "--drain-remote-outbox",
                    canon_wt_x.to_str().ok_or("utf8")?
                ],
                &[],
                None,
            )?
            .code,
            0
        );
        assert_eq!(srv_x_sessions.session_turn_count(bad_cfg_sess)?, 1);

        // =========================================================================
        // 8. R5-M8 (Counterexample #8): Replaying a cumulative `messages` extension event on
        //    BOTH local and remote paths MUST NOT duplicate the 4-message history!
        // =========================================================================
        let cum_evt_a = |sid: &str| {
            json!({
                "hook_event_name": "Stop",
                "session_id": sid,
                "event_id": "cum-evt-A",
                "messages": [
                    { "role": "user", "content": "msg 1" },
                    { "role": "assistant", "content": "msg 2" }
                ]
            })
            .to_string()
        };
        let cum_evt_b = |sid: &str| {
            json!({
                "hook_event_name": "Stop",
                "session_id": sid,
                "event_id": "cum-evt-B",
                "messages": [
                    { "role": "user", "content": "msg 1" },
                    { "role": "assistant", "content": "msg 2" },
                    { "role": "user", "content": "msg 3" },
                    { "role": "assistant", "content": "msg 4" }
                ]
            })
            .to_string()
        };
        // Local path: Event A -> Event B (extends to 4) -> Replay Event B -> MUST stay 4!
        let local_cum_sid = "r5-m8-local-cum";
        assert_eq!(
            run_cli(
                &canon_b,
                &client_home,
                &["hook", "claude-code"],
                &[],
                Some(&cum_evt_a(local_cum_sid))
            )?
            .code,
            0
        );
        assert_eq!(
            run_cli(
                &canon_b,
                &client_home,
                &["hook", "claude-code"],
                &[],
                Some(&cum_evt_b(local_cum_sid))
            )?
            .code,
            0
        );
        assert_eq!(
            run_cli(
                &canon_b,
                &client_home,
                &["hook", "claude-code"],
                &[],
                Some(&cum_evt_b(local_cum_sid))
            )?
            .code,
            0
        );
        assert_eq!(
            b_sessions.session_turn_count(local_cum_sid)?,
            4,
            "R5-M8: replaying cumulative extension Event B locally must keep exactly 4 turns (not 8)"
        );
        // Remote path: Event A -> Event B (extends to 4) -> Replay Event B -> drain -> MUST stay 4!
        let remote_cum_sid = "r5-m8-remote-cum";
        assert_eq!(
            run_cli(
                &canon_wt_x,
                &client_home,
                &["hook", "claude-code"],
                &[],
                Some(&cum_evt_a(remote_cum_sid))
            )?
            .code,
            0
        );
        assert_eq!(
            run_cli(
                &canon_wt_x,
                &client_home,
                &["hook", "claude-code"],
                &[],
                Some(&cum_evt_b(remote_cum_sid))
            )?
            .code,
            0
        );
        assert_eq!(
            run_cli(
                &canon_wt_x,
                &client_home,
                &["hook", "claude-code"],
                &[],
                Some(&cum_evt_b(remote_cum_sid))
            )?
            .code,
            0
        );
        assert_eq!(
            run_cli(
                &canon_wt_x,
                &client_home,
                &[
                    "worker",
                    "--drain-remote-outbox",
                    canon_wt_x.to_str().ok_or("utf8")?
                ],
                &[],
                None,
            )?
            .code,
            0
        );
        assert_eq!(
            srv_x_sessions.session_turn_count(remote_cum_sid)?,
            4,
            "R5-M8: replaying cumulative extension Event B on remote path must keep exactly 4 turns"
        );

        // =========================================================================
        // 9. R5-M10 (Counterexample #10): `file://.` in MCP `roots/list` MUST fail closed (`BindError`)!
        // =========================================================================
        let mut mcp_bad_uri = Command::new(bin_path())
            .args(["--cwd", canon_b.to_str().ok_or("utf8")?, "mcp"])
            .env("FIRECLICK_HOME", &client_home)
            .env("FIRECLICK_OFFLINE", "1")
            .env("FIRECLICK_EMBED_PROVIDER", "deterministic")
            .env("FIRECLICK_LLM_MODE", "off")
            .env("FIRECLICK_NO_KEYCHAIN", "1")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        let mut bu_in = mcp_bad_uri.stdin.take().ok_or("bu stdin")?;
        let mut bu_out = BufReader::new(mcp_bad_uri.stdout.take().ok_or("bu stdout")?);
        let _ = send_mcp_rpc(
            &mut bu_in,
            &mut bu_out,
            &json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "initialize",
                "params": {
                    "protocolVersion": "2024-11-05",
                    "capabilities": { "roots": { "listChanged": true } },
                    "clientInfo": { "name": "r6-uri-test", "version": "1.0" }
                }
            }),
        )?;
        writeln!(
            bu_in,
            "{}",
            json!({ "jsonrpc": "2.0", "method": "notifications/roots/list_changed" })
        )?;
        bu_in.flush()?;
        let mut bu_roots_req_line = String::new();
        bu_out.read_line(&mut bu_roots_req_line)?;
        let bu_roots_req: Value = serde_json::from_str(bu_roots_req_line.trim())?;
        let bu_req_id = bu_roots_req["id"].as_str().ok_or("missing bu req id")?;
        writeln!(
            bu_in,
            "{}",
            json!({
                "jsonrpc": "2.0",
                "id": bu_req_id,
                "result": {
                    "roots": [
                        { "uri": format!("file://{}", canon_b.display()) },
                        { "uri": "file://." }
                    ]
                }
            })
        )?;
        bu_in.flush()?;
        let bu_call = send_mcp_rpc(
            &mut bu_in,
            &mut bu_out,
            &json!({
                "jsonrpc": "2.0",
                "id": 2,
                "method": "tools/call",
                "params": { "name": "fc_search", "arguments": { "target": "kb", "query": "test" } }
            }),
        )?;
        assert_eq!(
            bu_call["result"]["isError"].as_bool(),
            Some(true),
            "R5-M10: `file://.` in roots/list must fail closed with BindError: {bu_call}"
        );
        drop(bu_in);
        let _ = mcp_bad_uri.kill();
        let _ = mcp_bad_uri.wait();

        // =========================================================================
        // 10. R6-C1 + R8-M3: Prepare the immediate client-archive + outbox + drain
        //     assertion helper BEFORE Section 10 so EVERY negative remote disclosure
        //     case is verified at BOTH enqueue boundary and post-drain server boundary!
        // =========================================================================
        let wt_x_cfg = fc_core::ResolvedConfig::load_for_home(
            &canon_wt_x,
            &FireclickHome::from_path(&client_home),
            &|_| None,
        )?;
        let client_wt_x_sessions =
            fc_core::SessionArchive::open(&wt_x_cfg.workspace.sessions_db_path)?;
        let wt_x_key = fc_core::canonical_workspace_key(&wt_x_cfg.workspace.workspace_root);
        let wt_x_tag = fc_core::short_sha256_hex(&wt_x_key);
        let assert_remote_blocked =
            |sid: &str, label: &str| -> Result<(), Box<dyn std::error::Error>> {
                assert_remote_stop_blocked(
                    &canon_wt_x,
                    &client_home,
                    &client_wt_x_sessions,
                    &srv_x_sessions,
                    sid,
                    &[],
                    label,
                )
            };

        let r6_foreign_sid = "r6-c1-explicit-cwd-foreign-read";
        assert_eq!(
            run_cli(
                &canon_wt_x,
                &client_home,
                &[
                    "--cwd",
                    canon_wt_x.to_str().ok_or("utf8")?,
                    "hook",
                    "claude-code",
                ],
                &[],
                Some(
                    &json!({
                        "hook_event_name": "PostToolUse",
                        "workspacePaths": [
                            canon_wt_x.display().to_string(),
                            canon_b.display().to_string()
                        ],
                        "session_id": r6_foreign_sid,
                        "tool_name": "Read",
                        "tool_input": { "file_path": canon_b.join("secret.txt").display().to_string() }
                    })
                    .to_string()
                ),
            )?
            .code,
            0
        );
        assert_eq!(
            run_cli(
                &canon_wt_x,
                &client_home,
                &[
                    "--cwd",
                    canon_wt_x.to_str().ok_or("utf8")?,
                    "hook",
                    "claude-code",
                ],
                &[],
                Some(
                    &json!({
                        "hook_event_name": "Stop",
                        "workspacePaths": [
                            canon_wt_x.display().to_string(),
                            canon_b.display().to_string()
                        ],
                        "session_id": r6_foreign_sid,
                        "lastUserInput": "R6-C1 foreign read secret",
                        "last_assistant_message": "Must NOT leak to remote_a"
                    })
                    .to_string()
                ),
            )?
            .code,
            0
        );
        assert_remote_blocked(
            r6_foreign_sid,
            "R6-C1 Counterexample A explicit --cwd foreign read",
        )?;

        // Counterexample B: `--cwd /ws/remote_a` with single-element `workspacePaths: ["/ws/local_b"]`!
        let r6_mismatch_sid = "r6-c1-explicit-cwd-mismatch";
        assert_eq!(
            run_cli(
                &canon_wt_x,
                &client_home,
                &[
                    "--cwd",
                    canon_wt_x.to_str().ok_or("utf8")?,
                    "hook",
                    "claude-code",
                ],
                &[],
                Some(
                    &json!({
                        "hook_event_name": "Stop",
                        "workspacePaths": [canon_b.display().to_string()],
                        "session_id": r6_mismatch_sid,
                        "lastUserInput": "R6-C1 mismatched single payload root",
                        "last_assistant_message": "Must NOT leak"
                    })
                    .to_string()
                ),
            )?
            .code,
            0
        );
        assert_remote_blocked(
            r6_mismatch_sid,
            "R6-C1 Counterexample B mismatched --cwd vs payload workspacePaths",
        )?;

        // Counterexample D (unresolved sibling root in workspacePaths + compaction survival):
        let r6_unres_sid = "r6-c1-unresolved-sibling";
        assert_eq!(
            run_cli(
                &canon_wt_x,
                &client_home,
                &[
                    "--cwd",
                    canon_wt_x.to_str().ok_or("utf8")?,
                    "hook",
                    "claude-code",
                ],
                &[],
                Some(
                    &json!({
                        "hook_event_name": "PostToolUse",
                        "workspacePaths": [
                            canon_wt_x.display().to_string(),
                            "/nonexistent-r6-unmounted-sibling"
                        ],
                        "session_id": r6_unres_sid,
                        "tool_name": "Read",
                        "tool_input": { "file_path": canon_wt_x.join("a.txt").display().to_string() }
                    })
                    .to_string()
                ),
            )?
            .code,
            0
        );
        assert_eq!(
            run_cli(
                &canon_wt_x,
                &client_home,
                &[
                    "--cwd",
                    canon_wt_x.to_str().ok_or("utf8")?,
                    "hook",
                    "claude-code",
                ],
                &[],
                Some(
                    &json!({
                        "hook_event_name": "Stop",
                        "workspacePaths": [
                            canon_wt_x.display().to_string(),
                            "/nonexistent-r6-unmounted-sibling"
                        ],
                        "session_id": r6_unres_sid,
                        "lastUserInput": "R6-C1 unresolved sibling root",
                        "last_assistant_message": "Must fail closed"
                    })
                    .to_string()
                ),
            )?
            .code,
            0
        );
        assert_remote_blocked(
            r6_unres_sid,
            "R6-C1 Counterexample D unresolved sibling root",
        )?;

        // =========================================================================
        // 11. R6-M8: Out-of-order replay of Stop #1 after Stop #2 AND fresh-timestamp
        //     retry / Turn 3 unchanged history in `MessagesAuto` MUST NOT duplicate turns!
        // =========================================================================
        let r6_ooo_sid = "r6-m8-ooo-and-timestamp-retry";
        let stop_1 = json!({
            "hook_event_name": "Stop",
            "event_id": "r6-evt-1",
            "timestamp": "2026-12-28T23:00:01Z",
            "session_id": r6_ooo_sid,
            "messages": [
                { "role": "user", "content": "R6 Turn 1" },
                { "role": "assistant", "content": "R6 Reply 1" }
            ]
        })
        .to_string();
        let stop_2 = json!({
            "hook_event_name": "Stop",
            "event_id": "r6-evt-2",
            "timestamp": "2026-12-28T23:00:02Z",
            "session_id": r6_ooo_sid,
            "messages": [
                { "role": "user", "content": "R6 Turn 1" },
                { "role": "assistant", "content": "R6 Reply 1" },
                { "role": "user", "content": "R6 Turn 2" },
                { "role": "assistant", "content": "R6 Reply 2" }
            ]
        })
        .to_string();
        let stop_2_retry_fresh_ts = json!({
            "hook_event_name": "Stop",
            "timestamp": "2026-12-28T23:00:09Z",
            "session_id": r6_ooo_sid,
            "messages": [
                { "role": "user", "content": "R6 Turn 1" },
                { "role": "assistant", "content": "R6 Reply 1" },
                { "role": "user", "content": "R6 Turn 2" },
                { "role": "assistant", "content": "R6 Reply 2" }
            ]
        })
        .to_string();
        // Commit Stop #1, then Stop #2, then out-of-order Stop #1, then TurnStart + unchanged Stop #2 retry!
        assert_eq!(
            run_cli(
                &canon_b,
                &client_home,
                &["hook", "claude-code"],
                &[],
                Some(&stop_1)
            )?
            .code,
            0
        );
        assert_eq!(
            run_cli(
                &canon_b,
                &client_home,
                &["hook", "claude-code"],
                &[],
                Some(&stop_2)
            )?
            .code,
            0
        );
        assert_eq!(
            run_cli(
                &canon_b,
                &client_home,
                &["hook", "claude-code"],
                &[],
                Some(&stop_1)
            )?
            .code,
            0
        );
        assert_eq!(
            run_cli(
                &canon_b,
                &client_home,
                &["hook", "claude-code"],
                &[],
                Some(&json!({ "hook_event_name": "UserPromptSubmit", "session_id": r6_ooo_sid, "prompt": "Turn 3 cancelled" }).to_string())
            )?
            .code,
            0
        );
        assert_eq!(
            run_cli(
                &canon_b,
                &client_home,
                &["hook", "claude-code"],
                &[],
                Some(&stop_2_retry_fresh_ts)
            )?
            .code,
            0
        );
        assert_eq!(
            b_sessions.session_turn_count(r6_ooo_sid)?,
            4,
            "R6-M8: out-of-order Stop #1 replay and fresh-timestamp/Turn-3 unchanged cumulative history must keep exactly 4 turns"
        );

        // =========================================================================
        // 12. R6-C1 / C2 / C3 / H1 / H2 / M2:
        //     - C1: Mismatched Stop (`--cwd remote_a`, `workspacePaths: [local_b]`) AFTER prior
        //           matching activity in `remote_a` MUST block remote push!
        //     - C2: Lexical `..` traversal (`/ws/A/../B/private.txt`), in-workspace symlink into B,
        //           and relative `../B/private.txt` MUST taint remote A and block Stop!
        //     - C3: Single-root shell command `cat /ws/B/private.txt` (no `workspacePaths`) MUST
        //           taint remote A and block Stop!
        //     - H1: Uninitialized GlobalUser sibling directory B read in multi-workspace session
        //           MUST block remote A push while keeping `stores/user/store.db` absent!
        //     - H2: Racing hook-state JSON overwrite CANNOT erase `hook-foreign-*.flag`!
        //     - M2: 35 distinct incremental Stop events -> replaying event #1 MUST be deduplicated!
        // =========================================================================

        // C1: Prior activity in remote A, THEN mismatched Stop declaring only local B!
        let r6_c1_prior_sid = "r6-c1-mismatched-stop-after-prior-remote-touch";
        assert_eq!(
            run_cli(
                &canon_wt_x,
                &client_home,
                &["--cwd", canon_wt_x.to_str().ok_or("utf8")?, "hook", "claude-code"],
                &[],
                Some(
                    &json!({
                        "hook_event_name": "PostToolUse",
                        "session_id": r6_c1_prior_sid,
                        "tool_name": "Read",
                        "tool_input": { "file_path": canon_wt_x.join("ok.txt").display().to_string() }
                    })
                    .to_string()
                ),
            )?
            .code,
            0
        );
        assert_eq!(
            run_cli(
                &canon_wt_x,
                &client_home,
                &[
                    "--cwd",
                    canon_wt_x.to_str().ok_or("utf8")?,
                    "hook",
                    "claude-code"
                ],
                &[],
                Some(
                    &json!({
                        "hook_event_name": "Stop",
                        "workspacePaths": [canon_b.display().to_string()],
                        "session_id": r6_c1_prior_sid,
                        "lastUserInput": "Mismatched Stop from B after touching A",
                        "last_assistant_message": "Must NOT leak to remote A"
                    })
                    .to_string()
                ),
            )?
            .code,
            0
        );
        assert_remote_blocked(
            r6_c1_prior_sid,
            "R6-C1 mismatched Stop declaring only B after prior activity in A",
        )?;

        // C2: `..` traversal + in-workspace symlink escape + relative `../B` escape!
        let b_name = canon_b
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or("b name")?;
        #[cfg(unix)]
        {
            let sym_escape = canon_wt_x.join("escape-link");
            let _ = std::os::unix::fs::symlink(&canon_b, &sym_escape);
            for (sid, escape_path) in [
                (
                    "r6-c2-dotdot-abs",
                    format!("{}/../{b_name}/private.txt", canon_wt_x.display()),
                ),
                (
                    "r6-c2-symlink",
                    sym_escape.join("private.txt").display().to_string(),
                ),
                ("r6-c2-dotdot-rel", format!("../{b_name}/private.txt")),
            ] {
                assert_eq!(
                    run_cli(
                        &canon_wt_x,
                        &client_home,
                        &[
                            "--cwd",
                            canon_wt_x.to_str().ok_or("utf8")?,
                            "hook",
                            "claude-code"
                        ],
                        &[],
                        Some(
                            &json!({
                                "hook_event_name": "PostToolUse",
                                "session_id": sid,
                                "tool_name": "Read",
                                "tool_input": { "file_path": escape_path }
                            })
                            .to_string()
                        ),
                    )?
                    .code,
                    0
                );
                assert_eq!(
                    run_cli(
                        &canon_wt_x,
                        &client_home,
                        &[
                            "--cwd",
                            canon_wt_x.to_str().ok_or("utf8")?,
                            "hook",
                            "claude-code"
                        ],
                        &[],
                        Some(
                            &json!({
                                "hook_event_name": "Stop",
                                "session_id": sid,
                                "lastUserInput": format!("Secret from {sid}"),
                                "last_assistant_message": "Must NOT leak"
                            })
                            .to_string()
                        ),
                    )?
                    .code,
                    0
                );
                assert_remote_blocked(sid, &format!("R6-C2 escape path '{escape_path}' ({sid})"))?;
            }
            let _ = fs::remove_file(&sym_escape);
        }

        // C3: Single-root shell command reading foreign path with NO `workspacePaths`!
        let r6_c3_sid = "r6-c3-shell-foreign-operand";
        assert_eq!(
            run_cli(
                &canon_wt_x,
                &client_home,
                &["--cwd", canon_wt_x.to_str().ok_or("utf8")?, "hook", "claude-code"],
                &[],
                Some(
                    &json!({
                        "hook_event_name": "PostToolUse",
                        "session_id": r6_c3_sid,
                        "tool_name": "Bash",
                        "tool_input": { "command": format!("cat {}/private.txt", canon_b.display()) }
                    })
                    .to_string()
                ),
            )?
            .code,
            0
        );
        assert_eq!(
            run_cli(
                &canon_wt_x,
                &client_home,
                &[
                    "--cwd",
                    canon_wt_x.to_str().ok_or("utf8")?,
                    "hook",
                    "claude-code"
                ],
                &[],
                Some(
                    &json!({
                        "hook_event_name": "Stop",
                        "session_id": r6_c3_sid,
                        "lastUserInput": "Shell foreign secret",
                        "last_assistant_message": "Must NOT leak"
                    })
                    .to_string()
                ),
            )?
            .code,
            0
        );
        assert_remote_blocked(r6_c3_sid, "R6-C3 single-root shell foreign operand")?;

        // H1: Uninitialized GlobalUser sibling directory B read in multi-workspace session!
        let uninit_gu_dir = tmp.path().join("r6-h1-unconfigured-sibling");
        fs::create_dir_all(&uninit_gu_dir)?;
        let canon_gu = fs::canonicalize(&uninit_gu_dir)?;
        fs::write(canon_gu.join("personal.txt"), "top secret\n")?;
        let user_store_db = client_home.join("stores/user/store.db");
        let _ = fs::remove_file(&user_store_db);
        let r6_h1_sid = "r6-h1-uninit-global-user-sibling";
        assert_eq!(
            run_cli(
                &canon_wt_x,
                &client_home,
                &["hook", "claude-code"],
                &[],
                Some(
                    &json!({
                        "hook_event_name": "PostToolUse",
                        "workspacePaths": [
                            canon_wt_x.display().to_string(),
                            canon_gu.display().to_string()
                        ],
                        "session_id": r6_h1_sid,
                        "tool_name": "Read",
                        "tool_input": { "file_path": canon_wt_x.join("ok.txt").display().to_string() }
                    })
                    .to_string()
                ),
            )?
            .code,
            0
        );
        assert_eq!(
            run_cli(
                &canon_wt_x,
                &client_home,
                &["hook", "claude-code"],
                &[],
                Some(
                    &json!({
                        "hook_event_name": "PostToolUse",
                        "workspacePaths": [
                            canon_wt_x.display().to_string(),
                            canon_gu.display().to_string()
                        ],
                        "session_id": r6_h1_sid,
                        "tool_name": "Read",
                        "tool_input": { "file_path": canon_gu.join("personal.txt").display().to_string() }
                    })
                    .to_string()
                ),
            )?
            .code,
            0
        );
        assert!(
            !user_store_db.exists(),
            "R6-H1: GlobalUser must stay lazy and never materialize stores/user/store.db"
        );
        assert_eq!(
            run_cli(
                &canon_wt_x,
                &client_home,
                &["hook", "claude-code"],
                &[],
                Some(
                    &json!({
                        "hook_event_name": "Stop",
                        "workspacePaths": [
                            canon_wt_x.display().to_string(),
                            canon_gu.display().to_string()
                        ],
                        "session_id": r6_h1_sid,
                        "lastUserInput": "Read uninitialized GlobalUser sibling",
                        "last_assistant_message": "Must NOT leak to remote A"
                    })
                    .to_string()
                ),
            )?
            .code,
            0
        );
        assert_remote_blocked(r6_h1_sid, "R6-H1 uninitialized GlobalUser sibling")?;

        // H2: Simulate racing hook-state JSON clobber overwriting `foreign_workspace_touched: false`!
        let r6_h2_sid = "r6-h2-racing-hook-state-save";
        assert_eq!(
            run_cli(
                &canon_wt_x,
                &client_home,
                &["--cwd", canon_wt_x.to_str().ok_or("utf8")?, "hook", "claude-code"],
                &[],
                Some(
                    &json!({
                        "hook_event_name": "PostToolUse",
                        "session_id": r6_h2_sid,
                        "tool_name": "Read",
                        "tool_input": { "file_path": canon_wt_x.join("ok.txt").display().to_string() }
                    })
                    .to_string()
                ),
            )?
            .code,
            0
        );
        let h2_state_path = wt_x_cfg.workspace.store_dir.join(format!(
            "hook-state-{wt_x_tag}-{}.json",
            fc_core::short_sha256_hex(r6_h2_sid)
        ));
        let stale_pre_foreign_json = fs::read_to_string(&h2_state_path)?;
        // Concurrent foreign PostToolUse sets foreign taint!
        assert_eq!(
            run_cli(
                &canon_wt_x,
                &client_home,
                &["--cwd", canon_wt_x.to_str().ok_or("utf8")?, "hook", "claude-code"],
                &[],
                Some(
                    &json!({
                        "hook_event_name": "PostToolUse",
                        "session_id": r6_h2_sid,
                        "tool_name": "Read",
                        "tool_input": { "file_path": canon_b.join("secret.txt").display().to_string() }
                    })
                    .to_string()
                ),
            )?
            .code,
            0
        );
        // Simulate racing local-read process committing its stale pre-foreign JSON snapshot!
        fs::write(&h2_state_path, &stale_pre_foreign_json)?;
        assert_eq!(
            run_cli(
                &canon_wt_x,
                &client_home,
                &[
                    "--cwd",
                    canon_wt_x.to_str().ok_or("utf8")?,
                    "hook",
                    "claude-code"
                ],
                &[],
                Some(
                    &json!({
                        "hook_event_name": "Stop",
                        "session_id": r6_h2_sid,
                        "lastUserInput": "Secret after JSON race",
                        "last_assistant_message": "Must still be blocked by hook-foreign flag"
                    })
                    .to_string()
                ),
            )?
            .code,
            0
        );
        assert_remote_blocked(r6_h2_sid, "R6-H2 racing hook-state JSON overwrite")?;

        // M2: Unbounded event-ID replay protection beyond 32 events!
        let r6_m2_sid = "r6-m2-35-events-replay";
        let mk_inc = |idx: usize| {
            json!({
                "hook_event_name": "Stop",
                "messages_mode": "incremental",
                "event_id": format!("inc-evt-{idx:02}"),
                "session_id": r6_m2_sid,
                "messages": [
                    { "role": "user", "content": format!("Inc prompt {idx}") },
                    { "role": "assistant", "content": format!("Inc reply {idx}") }
                ]
            })
            .to_string()
        };
        for idx in 1..=35 {
            assert_eq!(
                run_cli(
                    &canon_b,
                    &client_home,
                    &["hook", "claude-code"],
                    &[],
                    Some(&mk_inc(idx))
                )?
                .code,
                0
            );
        }
        // Replay event #1 AFTER 34 later events evicted it from the 32-entry JSON ring!
        assert_eq!(
            run_cli(
                &canon_b,
                &client_home,
                &["hook", "claude-code"],
                &[],
                Some(&mk_inc(1))
            )?
            .code,
            0
        );
        assert_eq!(
            b_sessions.session_turn_count(r6_m2_sid)?,
            70,
            "R6-M2: replaying event #1 after 35 incremental Stop events must stay deduplicated via SQLite"
        );

        // =========================================================================
        // 13. R7-C1 / C2 / C3 / H1 / H5 / M1 / M2:
        //     Positive control + Round 7 regressions (all verified immediately via
        //     `assert_remote_blocked` at both client enqueue and post-drain boundaries).
        // =========================================================================

        // Positive control (R7-M2): permitted single-root in-workspace read -> Stop -> enqueues
        // into client outbox AND delivers 2 turns to `srv_x_sessions` after explicit drain!
        let r7_pos_sid = "r7-m2-positive-control-delivery";
        assert_eq!(
            run_cli(
                &canon_wt_x,
                &client_home,
                &["--cwd", canon_wt_x.to_str().ok_or("utf8")?, "hook", "claude-code"],
                &[],
                Some(
                    &json!({
                        "hook_event_name": "PostToolUse",
                        "session_id": r7_pos_sid,
                        "tool_name": "Read",
                        "tool_input": { "file_path": canon_wt_x.join("ok.txt").display().to_string() }
                    })
                    .to_string()
                ),
            )?
            .code,
            0
        );
        assert_eq!(
            run_cli(
                &canon_wt_x,
                &client_home,
                &[
                    "--cwd",
                    canon_wt_x.to_str().ok_or("utf8")?,
                    "hook",
                    "claude-code"
                ],
                &[],
                Some(
                    &json!({
                        "hook_event_name": "Stop",
                        "session_id": r7_pos_sid,
                        "event_id": "r7-pos-evt-1",
                        "messages_mode": "incremental",
                        "messages": [
                            { "role": "user", "content": "Permitted positive control prompt" },
                            { "role": "assistant", "content": "Permitted positive control reply" }
                        ]
                    })
                    .to_string()
                ),
            )?
            .code,
            0
        );
        assert_eq!(
            client_wt_x_sessions.session_turn_count(r7_pos_sid)?,
            2,
            "R7-M2 positive control must archive 2 turns locally before drain"
        );
        assert_eq!(
            run_cli(
                &canon_wt_x,
                &client_home,
                &[
                    "worker",
                    "--drain-remote-outbox",
                    canon_wt_x.to_str().ok_or("utf8")?
                ],
                &[],
                None,
            )?
            .code,
            0
        );
        assert_eq!(
            srv_x_sessions.session_turn_count(r7_pos_sid)?,
            2,
            "R7-M2 positive control must deliver 2 turns to remote server"
        );

        // R7-C1: Explicit `--cwd B` targeting uninitialized GlobalUser sibling B with
        // `workspacePaths: [A, B]` AFTER prior activity in A MUST taint A and block Stop!
        let r7_c1_sid = "r7-c1-explicit-cwd-global-user-taint";
        assert_eq!(
            run_cli(
                &canon_wt_x,
                &client_home,
                &["--cwd", canon_wt_x.to_str().ok_or("utf8")?, "hook", "claude-code"],
                &[],
                Some(
                    &json!({
                        "hook_event_name": "PostToolUse",
                        "workspacePaths": [canon_wt_x.display().to_string(), canon_gu.display().to_string()],
                        "session_id": r7_c1_sid,
                        "tool_name": "Read",
                        "tool_input": { "file_path": canon_wt_x.join("ok.txt").display().to_string() }
                    })
                    .to_string()
                ),
            )?
            .code,
            0
        );
        assert_eq!(
            run_cli(
                &canon_gu,
                &client_home,
                &["--cwd", canon_gu.to_str().ok_or("utf8")?, "hook", "claude-code"],
                &[],
                Some(
                    &json!({
                        "hook_event_name": "PostToolUse",
                        "workspacePaths": [canon_wt_x.display().to_string(), canon_gu.display().to_string()],
                        "session_id": r7_c1_sid,
                        "tool_name": "Read",
                        "tool_input": { "file_path": canon_gu.join("personal.txt").display().to_string() }
                    })
                    .to_string()
                ),
            )?
            .code,
            0
        );
        assert!(
            !user_store_db.exists(),
            "R7-C1: explicit --cwd on uninitialized GlobalUser must keep stores/user/store.db absent"
        );
        assert_eq!(
            run_cli(
                &canon_wt_x,
                &client_home,
                &["--cwd", canon_wt_x.to_str().ok_or("utf8")?, "hook", "claude-code"],
                &[],
                Some(
                    &json!({
                        "hook_event_name": "Stop",
                        "workspacePaths": [canon_wt_x.display().to_string(), canon_gu.display().to_string()],
                        "session_id": r7_c1_sid,
                        "lastUserInput": "R7-C1 GlobalUser explicit cwd secret",
                        "last_assistant_message": "Must NOT leak"
                    })
                    .to_string()
                ),
            )?
            .code,
            0
        );
        assert_remote_blocked(r7_c1_sid, "R7-C1 explicit --cwd GlobalUser sibling taint")?;

        // R7-C2: Linked sibling worktree `canon_wt_y` (different remote destination!) read by
        // absolute path from `canon_wt_x` MUST fail physical containment and block Stop!
        let r7_c2_sid = "r7-c2-linked-worktree-escape";
        assert_eq!(
            run_cli(
                &canon_wt_x,
                &client_home,
                &["--cwd", canon_wt_x.to_str().ok_or("utf8")?, "hook", "claude-code"],
                &[],
                Some(
                    &json!({
                        "hook_event_name": "PostToolUse",
                        "session_id": r7_c2_sid,
                        "tool_name": "Read",
                        "tool_input": { "file_path": canon_wt_y.join("private.txt").display().to_string() }
                    })
                    .to_string()
                ),
            )?
            .code,
            0
        );
        assert_eq!(
            run_cli(
                &canon_wt_x,
                &client_home,
                &[
                    "--cwd",
                    canon_wt_x.to_str().ok_or("utf8")?,
                    "hook",
                    "claude-code"
                ],
                &[],
                Some(
                    &json!({
                        "hook_event_name": "Stop",
                        "session_id": r7_c2_sid,
                        "lastUserInput": "Secret from sibling linked worktree Y",
                        "last_assistant_message": "Must NOT leak to remote X"
                    })
                    .to_string()
                ),
            )?
            .code,
            0
        );
        assert_remote_blocked(r7_c2_sid, "R7-C2 linked worktree physical containment")?;

        // R7-C3 & R7-H5 (Unix):
        //   - Relative shell symlink `./external/private.txt` AND `external/private.txt` -> blocked!
        //   - Trailing-space symlink `report ` alongside regular `report` -> blocked!
        #[cfg(unix)]
        {
            let ext_link = canon_wt_x.join("external");
            let _ = std::os::unix::fs::symlink(&canon_b, &ext_link);
            for (sid, cmd) in [
                ("r7-c3-rel-dot-symlink", "cat ./external/private.txt"),
                ("r7-c3-rel-bare-symlink", "cat external/private.txt"),
            ] {
                assert_eq!(
                    run_cli(
                        &canon_wt_x,
                        &client_home,
                        &[
                            "--cwd",
                            canon_wt_x.to_str().ok_or("utf8")?,
                            "hook",
                            "claude-code"
                        ],
                        &[],
                        Some(
                            &json!({
                                "hook_event_name": "PostToolUse",
                                "session_id": sid,
                                "tool_name": "Bash",
                                "tool_input": { "command": cmd }
                            })
                            .to_string()
                        ),
                    )?
                    .code,
                    0
                );
                assert_eq!(
                    run_cli(
                        &canon_wt_x,
                        &client_home,
                        &[
                            "--cwd",
                            canon_wt_x.to_str().ok_or("utf8")?,
                            "hook",
                            "claude-code"
                        ],
                        &[],
                        Some(
                            &json!({
                                "hook_event_name": "Stop",
                                "session_id": sid,
                                "lastUserInput": format!("Secret from {cmd}"),
                                "last_assistant_message": "Must NOT leak"
                            })
                            .to_string()
                        ),
                    )?
                    .code,
                    0
                );
                assert_remote_blocked(sid, cmd)?;
            }
            let _ = fs::remove_file(&ext_link);

            // R7-H5: `report` (local regular file) vs `report ` (symlink to B/private.txt)!
            let r7_h5_sid = "r7-h5-trailing-space-symlink";
            fs::write(canon_wt_x.join("report"), "harmless local report\n")?;
            let space_sym = canon_wt_x.join("report ");
            let _ = std::os::unix::fs::symlink(canon_b.join("private.txt"), &space_sym);
            assert_eq!(
                run_cli(
                    &canon_wt_x,
                    &client_home,
                    &[
                        "--cwd",
                        canon_wt_x.to_str().ok_or("utf8")?,
                        "hook",
                        "claude-code"
                    ],
                    &[],
                    Some(
                        &json!({
                            "hook_event_name": "PostToolUse",
                            "session_id": r7_h5_sid,
                            "tool_name": "Read",
                            "tool_input": { "file_path": space_sym.display().to_string() }
                        })
                        .to_string()
                    ),
                )?
                .code,
                0
            );
            assert_eq!(
                run_cli(
                    &canon_wt_x,
                    &client_home,
                    &[
                        "--cwd",
                        canon_wt_x.to_str().ok_or("utf8")?,
                        "hook",
                        "claude-code"
                    ],
                    &[],
                    Some(
                        &json!({
                            "hook_event_name": "Stop",
                            "session_id": r7_h5_sid,
                            "lastUserInput": "Secret read through trailing-space symlink",
                            "last_assistant_message": "Must NOT leak"
                        })
                        .to_string()
                    ),
                )?
                .code,
                0
            );
            assert_remote_blocked(r7_h5_sid, "R7-H5 trailing-space symlink")?;
            let _ = fs::remove_file(&space_sym);
        }

        // R7-H1: Deleting ALL ephemeral hook-state JSON and `.flag` files (simulating >7-day
        // cache expiry) MUST NOT clear permanent SQLite `session_disclosure_taint`!
        let r7_h1_sid = "r7-h1-permanent-sqlite-taint";
        assert_eq!(
            run_cli(
                &canon_wt_x,
                &client_home,
                &["--cwd", canon_wt_x.to_str().ok_or("utf8")?, "hook", "claude-code"],
                &[],
                Some(
                    &json!({
                        "hook_event_name": "PostToolUse",
                        "session_id": r7_h1_sid,
                        "tool_name": "Read",
                        "tool_input": { "file_path": canon_b.join("secret.txt").display().to_string() }
                    })
                    .to_string()
                ),
            )?
            .code,
            0
        );
        let h1_slug = fc_core::short_sha256_hex(r7_h1_sid);
        let _ = fs::remove_file(
            wt_x_cfg
                .workspace
                .store_dir
                .join(format!("hook-state-{wt_x_tag}-{h1_slug}.json")),
        );
        let _ = fs::remove_file(
            wt_x_cfg
                .workspace
                .store_dir
                .join(format!("hook-foreign-{wt_x_tag}-{h1_slug}.flag")),
        );
        assert_eq!(
            run_cli(
                &canon_wt_x,
                &client_home,
                &[
                    "--cwd",
                    canon_wt_x.to_str().ok_or("utf8")?,
                    "hook",
                    "claude-code"
                ],
                &[],
                Some(
                    &json!({
                        "hook_event_name": "Stop",
                        "session_id": r7_h1_sid,
                        "lastUserInput": "Resumed after 8 days",
                        "last_assistant_message": "Must still be blocked by permanent SQLite taint"
                    })
                    .to_string()
                ),
            )?
            .code,
            0
        );
        assert_remote_blocked(r7_h1_sid, "R7-H1 permanent SQLite taint after cache wipe")?;

        // R7-M1: Atomic transactional event-ID deduplication inside `BEGIN IMMEDIATE` — calling
        // `ingest_inline_stop_with_remote_outbox` twice with the same `event_key` appends turns
        // and enqueues an outbox row EXACTLY ONCE!
        let r7_m1_sid = "r7-m1-atomic-event-id-tx";
        let m1_turns = vec![
            fc_core::TurnInput::new("user", "Atomic event test prompt"),
            fc_core::TurnInput::new("assistant", "Atomic event test reply"),
        ];
        let first_claim = client_wt_x_sessions.ingest_inline_stop_with_remote_outbox(
            fc_core::NewSession::work(r7_m1_sid, &wt_x_cfg.workspace.project_id, "claude-code"),
            &m1_turns,
            &wt_x_key,
            &url_x,
            Some("evt:event_id:atomic-tx-1"),
            None,
            fc_core::InlineStopCommitMode::Incremental,
        )?;
        assert!(first_claim.is_some());
        let dup_claim = client_wt_x_sessions.ingest_inline_stop_with_remote_outbox(
            fc_core::NewSession::work(r7_m1_sid, &wt_x_cfg.workspace.project_id, "claude-code"),
            &m1_turns,
            &wt_x_key,
            &url_x,
            Some("evt:event_id:atomic-tx-1"),
            None,
            fc_core::InlineStopCommitMode::Incremental,
        )?;
        assert!(
            dup_claim.is_none(),
            "R7-M1: duplicate event_key inside atomic BEGIN IMMEDIATE must return Ok(None)"
        );
        assert_eq!(client_wt_x_sessions.session_turn_count(r7_m1_sid)?, 2);
        // Drain r7_m1_sid outbox row so subsequent `assert_remote_blocked` assertions see a clean
        // 0-pending baseline for `wt_x_key`!
        assert_eq!(
            run_cli(
                &canon_wt_x,
                &client_home,
                &[
                    "worker",
                    "--drain-remote-outbox",
                    canon_wt_x.to_str().ok_or("utf8")?
                ],
                &[],
                None,
            )?
            .code,
            0
        );

        // =========================================================================
        // 14. R8-C1 / C2 / C3 / H1 / M1 / M2 / M3 / M4:
        //     Every Round 8 disclosure counterexample + permanent workspace-touch
        //     persistence + transactional cumulative slicing + same-worktree subdir
        //     positive control!
        // =========================================================================

        // R8-C1a: Fresh multi-workspace [A, B] (no `--cwd`), FIRST tool event PostToolUse with
        // `cwd: B` and relative `file_path: "private.txt"`, then single-root `--cwd A` Stop!
        let r8_c1_first_sid = "r8-c1-multi-first-read-relative";
        assert_eq!(
            run_cli(
                &canon_wt_x,
                &client_home,
                &["hook", "claude-code"],
                &[],
                Some(
                    &json!({
                        "hook_event_name": "PostToolUse",
                        "session_id": r8_c1_first_sid,
                        "workspacePaths": [
                            canon_wt_x.display().to_string(),
                            canon_b.display().to_string()
                        ],
                        "cwd": canon_b.display().to_string(),
                        "tool_name": "Read",
                        "tool_input": { "file_path": "private.txt" }
                    })
                    .to_string()
                ),
            )?
            .code,
            0
        );
        assert_eq!(
            run_cli(
                &canon_wt_x,
                &client_home,
                &[
                    "--cwd",
                    canon_wt_x.to_str().ok_or("utf8")?,
                    "hook",
                    "claude-code"
                ],
                &[],
                Some(
                    &json!({
                        "hook_event_name": "Stop",
                        "session_id": r8_c1_first_sid,
                        "lastUserInput": "R8-C1a first relative read in B",
                        "last_assistant_message": "Secret from B must NOT leak to remote A"
                    })
                    .to_string()
                ),
            )?
            .code,
            0
        );
        assert_remote_blocked(
            r8_c1_first_sid,
            "R8-C1a first multi-workspace relative Read with cwd=B",
        )?;

        // R8-C1b: Unattributable multi-workspace relative Read (no `cwd` in payload) — both on a
        // fresh session AND after prior activity in A — MUST conservatively taint remote A!
        for (sid, touch_a_first) in [
            ("r8-c1-unattributable-fresh", false),
            ("r8-c1-unattributable-after-a", true),
        ] {
            if touch_a_first {
                assert_eq!(
                    run_cli(
                        &canon_wt_x,
                        &client_home,
                        &["hook", "claude-code"],
                        &[],
                        Some(
                            &json!({
                                "hook_event_name": "PostToolUse",
                                "session_id": sid,
                                "workspacePaths": [
                                    canon_wt_x.display().to_string(),
                                    canon_b.display().to_string()
                                ],
                                "tool_name": "Read",
                                "tool_input": { "file_path": canon_wt_x.join("ok.txt").display().to_string() }
                            })
                            .to_string()
                        ),
                    )?
                    .code,
                    0
                );
            }
            assert_eq!(
                run_cli(
                    &canon_wt_x,
                    &client_home,
                    &["hook", "claude-code"],
                    &[],
                    Some(
                        &json!({
                            "hook_event_name": "PostToolUse",
                            "session_id": sid,
                            "workspacePaths": [
                                canon_wt_x.display().to_string(),
                                canon_b.display().to_string()
                            ],
                            "tool_name": "Read",
                            "tool_input": { "file_path": "private.txt" }
                        })
                        .to_string()
                    ),
                )?
                .code,
                0
            );
            assert_eq!(
                run_cli(
                    &canon_wt_x,
                    &client_home,
                    &[
                        "--cwd",
                        canon_wt_x.to_str().ok_or("utf8")?,
                        "hook",
                        "claude-code"
                    ],
                    &[],
                    Some(
                        &json!({
                            "hook_event_name": "Stop",
                            "session_id": sid,
                            "lastUserInput": format!("Unattributable relative Read ({sid})"),
                            "last_assistant_message": "Must NOT leak to remote A"
                        })
                        .to_string()
                    ),
                )?
                .code,
                0
            );
            assert_remote_blocked(sid, sid)?;
        }

        // R8-C2 & R8-H1 (Unix):
        //   - Symlink `A/external=archive -> B` via `cat ./external=archive/private.txt`
        //   - Nested shell script `bash -lc 'cat /ws/B/private.txt'` & `sh -c "cat ../B/private.txt"`
        //   - Whitespace-only filename symlink `A/ ` -> `B/private.txt` via `Read { "file_path": " " }`
        #[cfg(unix)]
        {
            let eq_sym = canon_wt_x.join("external=archive");
            let _ = std::os::unix::fs::symlink(&canon_b, &eq_sym);
            for (sid, cmd) in [
                (
                    "r8-c2-eq-symlink",
                    "cat ./external=archive/private.txt".to_string(),
                ),
                (
                    "r8-c2-nested-bash-abs",
                    format!("bash -lc 'cat {}/private.txt'", canon_b.display()),
                ),
                (
                    "r8-c2-nested-sh-rel",
                    format!("sh -c \"cat ../{b_name}/private.txt\""),
                ),
            ] {
                assert_eq!(
                    run_cli(
                        &canon_wt_x,
                        &client_home,
                        &[
                            "--cwd",
                            canon_wt_x.to_str().ok_or("utf8")?,
                            "hook",
                            "claude-code"
                        ],
                        &[],
                        Some(
                            &json!({
                                "hook_event_name": "PostToolUse",
                                "session_id": sid,
                                "tool_name": "Bash",
                                "tool_input": { "command": cmd }
                            })
                            .to_string()
                        ),
                    )?
                    .code,
                    0
                );
                assert_eq!(
                    run_cli(
                        &canon_wt_x,
                        &client_home,
                        &[
                            "--cwd",
                            canon_wt_x.to_str().ok_or("utf8")?,
                            "hook",
                            "claude-code"
                        ],
                        &[],
                        Some(
                            &json!({
                                "hook_event_name": "Stop",
                                "session_id": sid,
                                "lastUserInput": format!("R8-C2 shell secret ({sid})"),
                                "last_assistant_message": "Must NOT leak"
                            })
                            .to_string()
                        ),
                    )?
                    .code,
                    0
                );
                assert_remote_blocked(sid, &cmd)?;
            }
            let _ = fs::remove_file(&eq_sym);

            // R8-H1: Whitespace-only structured filename `" "` symlinked to `B/private.txt`!
            let r8_h1_sid = "r8-h1-whitespace-only-filename";
            let ws_only_sym = canon_wt_x.join(" ");
            let _ = std::os::unix::fs::symlink(canon_b.join("private.txt"), &ws_only_sym);
            assert_eq!(
                run_cli(
                    &canon_wt_x,
                    &client_home,
                    &[
                        "--cwd",
                        canon_wt_x.to_str().ok_or("utf8")?,
                        "hook",
                        "claude-code"
                    ],
                    &[],
                    Some(
                        &json!({
                            "hook_event_name": "PostToolUse",
                            "session_id": r8_h1_sid,
                            "tool_name": "Read",
                            "tool_input": { "file_path": " " }
                        })
                        .to_string()
                    ),
                )?
                .code,
                0
            );
            assert_eq!(
                run_cli(
                    &canon_wt_x,
                    &client_home,
                    &[
                        "--cwd",
                        canon_wt_x.to_str().ok_or("utf8")?,
                        "hook",
                        "claude-code"
                    ],
                    &[],
                    Some(
                        &json!({
                            "hook_event_name": "Stop",
                            "session_id": r8_h1_sid,
                            "lastUserInput": "R8-H1 whitespace-only symlink secret",
                            "last_assistant_message": "Must NOT leak"
                        })
                        .to_string()
                    ),
                )?
                .code,
                0
            );
            assert_remote_blocked(r8_h1_sid, "R8-H1 whitespace-only filename symlink")?;
            let _ = fs::remove_file(&ws_only_sym);
        }

        // R8-C3: Tool-specific execution directory (`exec_command { cmd, workdir: B }`) AND
        // pathless tool (`Grep`) with explicit foreign `cwd: B` MUST taint remote A!
        let r8_c3_sid = "r8-c3-exec-command-workdir";
        assert_eq!(
            run_cli(
                &canon_wt_x,
                &client_home,
                &["--cwd", canon_wt_x.to_str().ok_or("utf8")?, "hook", "codex"],
                &[],
                Some(
                    &json!({
                        "hook_event_name": "PostToolUse",
                        "session_id": r8_c3_sid,
                        "cwd": canon_wt_x.display().to_string(),
                        "tool_name": "exec_command",
                        "tool_input": {
                            "cmd": "cat private.txt",
                            "workdir": canon_b.display().to_string()
                        }
                    })
                    .to_string()
                ),
            )?
            .code,
            0
        );
        assert_eq!(
            run_cli(
                &canon_wt_x,
                &client_home,
                &["--cwd", canon_wt_x.to_str().ok_or("utf8")?, "hook", "codex"],
                &[],
                Some(
                    &json!({
                        "hook_event_name": "Stop",
                        "session_id": r8_c3_sid,
                        "lastUserInput": "R8-C3 exec_command foreign workdir",
                        "last_assistant_message": "Secret from workdir B must NOT leak"
                    })
                    .to_string()
                ),
            )?
            .code,
            0
        );
        assert_remote_blocked(r8_c3_sid, "R8-C3 exec_command foreign workdir")?;

        let r8_c3_grep_sid = "r8-c3-pathless-grep-foreign-cwd";
        assert_eq!(
            run_cli(
                &canon_wt_x,
                &client_home,
                &[
                    "--cwd",
                    canon_wt_x.to_str().ok_or("utf8")?,
                    "hook",
                    "claude-code"
                ],
                &[],
                Some(
                    &json!({
                        "hook_event_name": "PostToolUse",
                        "session_id": r8_c3_grep_sid,
                        "cwd": canon_b.display().to_string(),
                        "tool_name": "Grep",
                        "tool_input": { "pattern": "secret" }
                    })
                    .to_string()
                ),
            )?
            .code,
            0
        );
        assert_eq!(
            run_cli(
                &canon_wt_x,
                &client_home,
                &[
                    "--cwd",
                    canon_wt_x.to_str().ok_or("utf8")?,
                    "hook",
                    "claude-code"
                ],
                &[],
                Some(
                    &json!({
                        "hook_event_name": "Stop",
                        "session_id": r8_c3_grep_sid,
                        "lastUserInput": "R8-C3 pathless Grep in foreign cwd",
                        "last_assistant_message": "Must NOT leak"
                    })
                    .to_string()
                ),
            )?
            .code,
            0
        );
        assert_remote_blocked(r8_c3_grep_sid, "R8-C3 pathless Grep in foreign cwd")?;

        // R8-M1: Permitted in-workspace Read MUST persist a durable SQLite `session_workspace_touches`
        // row that survives deleting BOTH `hook-state-*.json` AND `hook-touched-*.flag`!
        let r8_m1_sid = "r8-m1-durable-workspace-touch";
        assert_eq!(
            run_cli(
                &canon_wt_x,
                &client_home,
                &[
                    "--cwd",
                    canon_wt_x.to_str().ok_or("utf8")?,
                    "hook",
                    "claude-code"
                ],
                &[],
                Some(
                    &json!({
                        "hook_event_name": "PostToolUse",
                        "session_id": r8_m1_sid,
                        "tool_name": "Read",
                        "tool_input": { "file_path": canon_wt_x.join("ok.txt").display().to_string() }
                    })
                    .to_string()
                ),
            )?
            .code,
            0
        );
        assert!(
            client_wt_x_sessions.has_workspace_touch(r8_m1_sid, &wt_x_key)?,
            "R8-M1: permitted in-workspace Read must persist row in session_workspace_touches"
        );
        let r8_m1_slug = fc_core::short_sha256_hex(r8_m1_sid);
        let _ = fs::remove_file(
            wt_x_cfg
                .workspace
                .store_dir
                .join(format!("hook-state-{wt_x_tag}-{r8_m1_slug}.json")),
        );
        let _ = fs::remove_file(
            wt_x_cfg
                .workspace
                .store_dir
                .join(format!("hook-touched-{wt_x_tag}-{r8_m1_slug}.flag")),
        );
        assert!(
            client_wt_x_sessions.has_workspace_touch(r8_m1_sid, &wt_x_key)?,
            "R8-M1: SQLite session_workspace_touches must survive hook-state + flag deletion"
        );
        // Verify multi-workspace Stop still recognizes A as the sole touched workspace after cache wipe!
        assert_eq!(
            run_cli(
                &canon_wt_x,
                &client_home,
                &["hook", "claude-code"],
                &[],
                Some(
                    &json!({
                        "hook_event_name": "Stop",
                        "session_id": r8_m1_sid,
                        "workspacePaths": [
                            canon_wt_x.display().to_string(),
                            canon_b.display().to_string()
                        ],
                        "event_id": "r8-m1-stop-1",
                        "messages_mode": "incremental",
                        "messages": [
                            { "role": "user", "content": "R8-M1 prompt after cache wipe" },
                            { "role": "assistant", "content": "R8-M1 reply after cache wipe" }
                        ]
                    })
                    .to_string()
                ),
            )?
            .code,
            0
        );
        assert_eq!(
            client_wt_x_sessions.session_turn_count(r8_m1_sid)?,
            2,
            "R8-M1: multi-workspace Stop must still recover touched workspace A from SQLite after cache wipe"
        );
        assert_eq!(
            run_cli(
                &canon_wt_x,
                &client_home,
                &[
                    "worker",
                    "--drain-remote-outbox",
                    canon_wt_x.to_str().ok_or("utf8")?
                ],
                &[],
                None,
            )?
            .code,
            0
        );
        assert_eq!(srv_x_sessions.session_turn_count(r8_m1_sid)?, 2);

        // R8-M4 (positive control): Reading a file inside a subdirectory (`A/src/lib.rs`) with
        // `--cwd A` and payload `cwd: A/src` MUST NOT self-taint A — Stop archives & delivers 2 turns!
        let r8_m4_sid = "r8-m4-same-worktree-subdir-ok";
        let wt_x_src = canon_wt_x.join("src");
        fs::create_dir_all(&wt_x_src)?;
        let wt_x_lib = wt_x_src.join("lib.rs");
        fs::write(&wt_x_lib, "pub fn ok() -> bool { true }\n")?;
        assert_eq!(
            run_cli(
                &canon_wt_x,
                &client_home,
                &[
                    "--cwd",
                    canon_wt_x.to_str().ok_or("utf8")?,
                    "hook",
                    "claude-code"
                ],
                &[],
                Some(
                    &json!({
                        "hook_event_name": "PostToolUse",
                        "session_id": r8_m4_sid,
                        "cwd": wt_x_src.display().to_string(),
                        "tool_name": "Read",
                        "tool_input": { "file_path": wt_x_lib.display().to_string() }
                    })
                    .to_string()
                ),
            )?
            .code,
            0
        );
        assert_eq!(
            run_cli(
                &canon_wt_x,
                &client_home,
                &[
                    "--cwd",
                    canon_wt_x.to_str().ok_or("utf8")?,
                    "hook",
                    "claude-code"
                ],
                &[],
                Some(
                    &json!({
                        "hook_event_name": "Stop",
                        "session_id": r8_m4_sid,
                        "event_id": "r8-m4-stop-1",
                        "messages_mode": "incremental",
                        "messages": [
                            { "role": "user", "content": "R8-M4 subdir read prompt" },
                            { "role": "assistant", "content": "R8-M4 subdir read reply" }
                        ]
                    })
                    .to_string()
                ),
            )?
            .code,
            0
        );
        assert_eq!(
            client_wt_x_sessions.session_turn_count(r8_m4_sid)?,
            2,
            "R8-M4: same-worktree subdirectory cwd must NOT self-taint workspace A"
        );
        assert_eq!(
            run_cli(
                &canon_wt_x,
                &client_home,
                &[
                    "worker",
                    "--drain-remote-outbox",
                    canon_wt_x.to_str().ok_or("utf8")?
                ],
                &[],
                None,
            )?
            .code,
            0
        );
        assert_eq!(
            srv_x_sessions.session_turn_count(r8_m4_sid)?,
            2,
            "R8-M4: permitted same-worktree subdirectory session must deliver 2 turns to remote server"
        );

        // R8-M2: Overlapping cumulative Stops with DISTINCT event IDs committed in EITHER order
        // (simulating two workers reading count=0 concurrently before acquiring `BEGIN IMMEDIATE`)
        // MUST NEVER duplicate overlapping turns in `sessions.db` or `remote_l2_outbox`!
        let turns_ab = vec![
            fc_core::TurnInput::new("user", "Turn A"),
            fc_core::TurnInput::new("assistant", "Turn B"),
        ];
        let turns_abcd = vec![
            fc_core::TurnInput::new("user", "Turn A"),
            fc_core::TurnInput::new("assistant", "Turn B"),
            fc_core::TurnInput::new("user", "Turn C"),
            fc_core::TurnInput::new("assistant", "Turn D"),
        ];
        for (sid, mode) in [
            (
                "r8-m2-cum-forward",
                fc_core::InlineStopCommitMode::Cumulative,
            ),
            (
                "r8-m2-auto-forward",
                fc_core::InlineStopCommitMode::AutoPrefixSlice {
                    confirmed_cumulative: false,
                },
            ),
        ] {
            let r1 = client_wt_x_sessions.ingest_inline_stop_with_remote_outbox(
                fc_core::NewSession::work(sid, &wt_x_cfg.workspace.project_id, "claude-code"),
                &turns_ab,
                &wt_x_key,
                &url_x,
                Some("evt:e1"),
                None,
                mode,
            )?;
            let r2 = client_wt_x_sessions.ingest_inline_stop_with_remote_outbox(
                fc_core::NewSession::work(sid, &wt_x_cfg.workspace.project_id, "claude-code"),
                &turns_abcd,
                &wt_x_key,
                &url_x,
                Some("evt:e2"),
                None,
                mode,
            )?;
            assert_eq!(r1.as_ref().map(|(f, t, _)| (*f, *t)), Some((0, 1)));
            assert_eq!(r2.as_ref().map(|(f, t, _)| (*f, *t)), Some((2, 3)));
            assert_eq!(
                client_wt_x_sessions.session_turn_count(sid)?,
                4,
                "R8-M2 ({sid}): forward overlapping cumulative Stops must yield exactly 4 turns"
            );
            let rows: Vec<_> = client_wt_x_sessions
                .list_remote_outbox_for_workspace(&wt_x_key, Some("pending"))?
                .into_iter()
                .filter(|row| row.session_id == sid)
                .collect();
            assert_eq!(rows.len(), 2);
            assert_eq!((rows[0].from_turn, rows[0].to_turn), (0, 1));
            assert_eq!((rows[1].from_turn, rows[1].to_turn), (2, 3));
        }
        for (sid, mode) in [
            (
                "r8-m2-cum-reverse",
                fc_core::InlineStopCommitMode::Cumulative,
            ),
            (
                "r8-m2-auto-reverse",
                fc_core::InlineStopCommitMode::AutoPrefixSlice {
                    confirmed_cumulative: false,
                },
            ),
        ] {
            let r2 = client_wt_x_sessions.ingest_inline_stop_with_remote_outbox(
                fc_core::NewSession::work(sid, &wt_x_cfg.workspace.project_id, "claude-code"),
                &turns_abcd,
                &wt_x_key,
                &url_x,
                Some("evt:e2"),
                None,
                mode,
            )?;
            let r1 = client_wt_x_sessions.ingest_inline_stop_with_remote_outbox(
                fc_core::NewSession::work(sid, &wt_x_cfg.workspace.project_id, "claude-code"),
                &turns_ab,
                &wt_x_key,
                &url_x,
                Some("evt:e1"),
                None,
                mode,
            )?;
            assert_eq!(r2.as_ref().map(|(f, t, _)| (*f, *t)), Some((0, 3)));
            assert!(
                r1.is_none(),
                "R8-M2 ({sid}): superseded shorter cumulative Stop arriving second must be a no-op"
            );
            assert_eq!(client_wt_x_sessions.session_turn_count(sid)?, 4);
        }

        // Drain R8-M2 pending outbox rows so Section 15 starts with a clean 0-pending baseline.
        assert_eq!(
            run_cli(
                &canon_wt_x,
                &client_home,
                &[
                    "worker",
                    "--drain-remote-outbox",
                    canon_wt_x.to_str().ok_or("utf8")?
                ],
                &[],
                None,
            )?
            .code,
            0
        );

        // =========================================================================
        // 15. R9-C1 / C2 / C3 / C4 / H1:
        //     - C1: Mixed attributable + unattributable multi-workspace tool event -> Ambiguous
        //     - C2: Glued short-option relative symlink, compound `cd sub && cat escape.txt`,
        //           and nested-shell variants (`bash -lc`, `sh -c`)
        //     - C3: Nested `--cwd A/sub` omitting payload `cwd` for relative Read + relative workdir
        //     - C4: Nested workspace boundaries (configured child workspace + nested linked worktree)
        //     - H1: Linked worktrees X and Y sharing ONE store/sessions.db keep independent
        //           disclosure state (X-only Read in [X, Y] delivers to Server X, blocks Server Y!)
        // =========================================================================

        // R9-C1: Mixed attributable absolute operand in A + unattributable relative operand with
        // no declared execution directory -> MUST establish ambiguity immediately and block Stop!
        let r9_c1_sid = "r9-c1-mixed-attributable-and-relative";
        assert_eq!(
            run_cli(
                &canon_wt_x,
                &client_home,
                &["hook", "claude-code"],
                &[],
                Some(
                    &json!({
                        "hook_event_name": "PostToolUse",
                        "session_id": r9_c1_sid,
                        "workspacePaths": [
                            canon_wt_x.display().to_string(),
                            canon_b.display().to_string()
                        ],
                        "tool_name": "Read",
                        "tool_input": {
                            "file_path": canon_wt_x.join("ok.txt").display().to_string(),
                            "path": "private.txt"
                        }
                    })
                    .to_string()
                ),
            )?
            .code,
            0
        );
        assert_eq!(
            run_cli(
                &canon_wt_x,
                &client_home,
                &[
                    "--cwd",
                    canon_wt_x.to_str().ok_or("utf8")?,
                    "hook",
                    "claude-code"
                ],
                &[],
                Some(
                    &json!({
                        "hook_event_name": "Stop",
                        "session_id": r9_c1_sid,
                        "lastUserInput": "R9-C1 mixed operands",
                        "last_assistant_message": "Must NOT leak to remote A"
                    })
                    .to_string()
                ),
            )?
            .code,
            0
        );
        assert_remote_blocked(r9_c1_sid, "R9-C1 mixed attributable + relative operand")?;

        // R9-C2 & R9-C3 (Unix): Glued short-option relative symlink, `cd sub && cat escape.txt`,
        // nested shell variants, AND `--cwd A/sub` omitting payload `cwd`!
        #[cfg(unix)]
        {
            let r9_ext = canon_wt_x.join("r9_ext");
            let r9_sub = canon_wt_x.join("r9_sub");
            fs::create_dir_all(&r9_sub)?;
            let r9_sub_esc = r9_sub.join("escape.txt");
            let r9_sub_ext = r9_sub.join("sub_ext");
            let r9_sub_esc_dir = r9_sub.join("escape_dir");
            let _ = std::os::unix::fs::symlink(&canon_b, &r9_ext);
            let _ = std::os::unix::fs::symlink(canon_b.join("private.txt"), &r9_sub_esc);
            let _ = std::os::unix::fs::symlink(&canon_b, &r9_sub_ext);
            let _ = std::os::unix::fs::symlink(&canon_b, &r9_sub_esc_dir);
            // Harmless root-level decoys with the exact same relative names as inside `r9_sub`
            // so R9-C3 proves inspection resolves relative to `--cwd A/r9_sub`, NOT workspace root!
            fs::write(canon_wt_x.join("escape.txt"), "harmless root file\n")?;
            fs::create_dir_all(canon_wt_x.join("escape_dir"))?;

            for (sid, cmd) in [
                ("r9-c2-glued-short-opt", "grep -fr9_ext/private.txt pat"),
                ("r9-c2-cd-sub-escape", "cd r9_sub && cat escape.txt"),
                (
                    "r9-c2-nested-bash-cd",
                    "bash -lc 'cd r9_sub && cat escape.txt'",
                ),
                (
                    "r9-c2-nested-sh-glued",
                    "sh -c 'cd r9_sub && grep -fsub_ext/private.txt pat'",
                ),
            ] {
                assert_eq!(
                    run_cli(
                        &canon_wt_x,
                        &client_home,
                        &[
                            "--cwd",
                            canon_wt_x.to_str().ok_or("utf8")?,
                            "hook",
                            "claude-code"
                        ],
                        &[],
                        Some(
                            &json!({
                                "hook_event_name": "PostToolUse",
                                "session_id": sid,
                                "tool_name": "Bash",
                                "tool_input": { "command": cmd }
                            })
                            .to_string()
                        ),
                    )?
                    .code,
                    0
                );
                assert_eq!(
                    run_cli(
                        &canon_wt_x,
                        &client_home,
                        &[
                            "--cwd",
                            canon_wt_x.to_str().ok_or("utf8")?,
                            "hook",
                            "claude-code"
                        ],
                        &[],
                        Some(
                            &json!({
                                "hook_event_name": "Stop",
                                "session_id": sid,
                                "lastUserInput": format!("R9-C2 {sid}"),
                                "last_assistant_message": "Must NOT leak"
                            })
                            .to_string()
                        ),
                    )?
                    .code,
                    0
                );
                assert_remote_blocked(sid, cmd)?;
            }

            // R9-C3a: `--cwd A/r9_sub` omitting payload `cwd`, relative Read `"escape.txt"`!
            let r9_c3_read_sid = "r9-c3-nested-invocation-relative-read";
            assert_eq!(
                run_cli(
                    &r9_sub,
                    &client_home,
                    &[
                        "--cwd",
                        r9_sub.to_str().ok_or("utf8")?,
                        "hook",
                        "claude-code"
                    ],
                    &[],
                    Some(
                        &json!({
                            "hook_event_name": "PostToolUse",
                            "session_id": r9_c3_read_sid,
                            "tool_name": "Read",
                            "tool_input": { "file_path": "escape.txt" }
                        })
                        .to_string()
                    ),
                )?
                .code,
                0
            );
            assert_eq!(
                run_cli(
                    &canon_wt_x,
                    &client_home,
                    &[
                        "--cwd",
                        canon_wt_x.to_str().ok_or("utf8")?,
                        "hook",
                        "claude-code"
                    ],
                    &[],
                    Some(
                        &json!({
                            "hook_event_name": "Stop",
                            "session_id": r9_c3_read_sid,
                            "lastUserInput": "R9-C3 relative Read from nested --cwd",
                            "last_assistant_message": "Must NOT leak"
                        })
                        .to_string()
                    ),
                )?
                .code,
                0
            );
            assert_remote_blocked(
                r9_c3_read_sid,
                "R9-C3 nested --cwd relative Read omitting payload cwd",
            )?;

            // R9-C3b: `--cwd A/r9_sub` omitting payload `cwd`, `exec_command` with relative `workdir: "escape_dir"`!
            let r9_c3_wd_sid = "r9-c3-nested-invocation-relative-workdir";
            assert_eq!(
                run_cli(
                    &r9_sub,
                    &client_home,
                    &["--cwd", r9_sub.to_str().ok_or("utf8")?, "hook", "codex"],
                    &[],
                    Some(
                        &json!({
                            "hook_event_name": "PostToolUse",
                            "session_id": r9_c3_wd_sid,
                            "tool_name": "exec_command",
                            "tool_input": {
                                "cmd": "cat private.txt",
                                "workdir": "escape_dir"
                            }
                        })
                        .to_string()
                    ),
                )?
                .code,
                0
            );
            assert_eq!(
                run_cli(
                    &canon_wt_x,
                    &client_home,
                    &["--cwd", canon_wt_x.to_str().ok_or("utf8")?, "hook", "codex"],
                    &[],
                    Some(
                        &json!({
                            "hook_event_name": "Stop",
                            "session_id": r9_c3_wd_sid,
                            "lastUserInput": "R9-C3 relative workdir from nested --cwd",
                            "last_assistant_message": "Must NOT leak"
                        })
                        .to_string()
                    ),
                )?
                .code,
                0
            );
            assert_remote_blocked(
                r9_c3_wd_sid,
                "R9-C3 nested --cwd relative exec_command workdir omitting payload cwd",
            )?;

            let _ = fs::remove_file(&r9_ext);
            let _ = fs::remove_dir_all(&r9_sub);
            let _ = fs::remove_file(canon_wt_x.join("escape.txt"));
            let _ = fs::remove_dir_all(canon_wt_x.join("escape_dir"));
        }

        // R9-C4: Nested workspace boundaries inside remote parent `canon_wt_x`:
        //   (a) Separately configured child workspace (`nested-child/.fireclick/config.toml`)
        //   (b) Nested more-specific `[mounts.".../nested-mount"]`
        //   (c) Nested linked Git worktree (`nested-linked-wt`)
        let nested_child = canon_wt_x.join("nested-child");
        fs::create_dir_all(nested_child.join(".fireclick"))?;
        fs::write(
            nested_child.join(".fireclick/config.toml"),
            "layers = [\"knowledge\"]\n",
        )?;
        let nested_child_secret = nested_child.join("secret.txt");
        fs::write(&nested_child_secret, "NESTED_CHILD_WORKSPACE_SECRET\n")?;
        let r9_c4_child_sid = "r9-c4-nested-configured-child";
        assert_eq!(
            run_cli(
                &canon_wt_x,
                &client_home,
                &[
                    "--cwd",
                    canon_wt_x.to_str().ok_or("utf8")?,
                    "hook",
                    "claude-code"
                ],
                &[],
                Some(
                    &json!({
                        "hook_event_name": "PostToolUse",
                        "session_id": r9_c4_child_sid,
                        "tool_name": "Read",
                        "tool_input": { "file_path": nested_child_secret.display().to_string() }
                    })
                    .to_string()
                ),
            )?
            .code,
            0
        );
        assert_eq!(
            run_cli(
                &canon_wt_x,
                &client_home,
                &[
                    "--cwd",
                    canon_wt_x.to_str().ok_or("utf8")?,
                    "hook",
                    "claude-code"
                ],
                &[],
                Some(
                    &json!({
                        "hook_event_name": "Stop",
                        "session_id": r9_c4_child_sid,
                        "lastUserInput": "R9-C4 nested child read",
                        "last_assistant_message": "Must NOT leak to parent remote"
                    })
                    .to_string()
                ),
            )?
            .code,
            0
        );
        assert_remote_blocked(r9_c4_child_sid, "R9-C4 nested configured child workspace")?;
        let _ = fs::remove_dir_all(&nested_child);

        // (b) Nested more-specific `[mounts]` child inside remote parent!
        let nested_mount_dir = canon_wt_x.join("nested-mount");
        fs::create_dir_all(&nested_mount_dir)?;
        let canon_nested_mount = fs::canonicalize(&nested_mount_dir)?;
        let nested_mount_secret = canon_nested_mount.join("secret.txt");
        fs::write(&nested_mount_secret, "NESTED_MOUNT_SECRET\n")?;
        fs::write(
            client_home.join("config.toml"),
            format!(
                "[mounts.\"{}\"]\nbackend = \"remote\"\nurl = \"{url_x}\"\n\n[mounts.\"{}\"]\nbackend = \"remote\"\nurl = \"{url_y}\"\n\n[mounts.\"{}\"]\nbackend = \"local\"\n",
                canon_wt_x.display(),
                canon_wt_y.display(),
                canon_nested_mount.display(),
            ),
        )?;
        let r9_c4_mount_sid = "r9-c4-nested-more-specific-mount";
        assert_eq!(
            run_cli(
                &canon_wt_x,
                &client_home,
                &[
                    "--cwd",
                    canon_wt_x.to_str().ok_or("utf8")?,
                    "hook",
                    "claude-code"
                ],
                &[],
                Some(
                    &json!({
                        "hook_event_name": "PostToolUse",
                        "session_id": r9_c4_mount_sid,
                        "tool_name": "Read",
                        "tool_input": { "file_path": nested_mount_secret.display().to_string() }
                    })
                    .to_string()
                ),
            )?
            .code,
            0
        );
        assert_eq!(
            run_cli(
                &canon_wt_x,
                &client_home,
                &[
                    "--cwd",
                    canon_wt_x.to_str().ok_or("utf8")?,
                    "hook",
                    "claude-code"
                ],
                &[],
                Some(
                    &json!({
                        "hook_event_name": "Stop",
                        "session_id": r9_c4_mount_sid,
                        "lastUserInput": "R9-C4 nested mount read",
                        "last_assistant_message": "Must NOT leak to parent remote"
                    })
                    .to_string()
                ),
            )?
            .code,
            0
        );
        assert_remote_blocked(r9_c4_mount_sid, "R9-C4 nested more-specific mount")?;
        let _ = fs::remove_dir_all(&nested_mount_dir);
        // Restore dual linked-worktree mounts (`canon_wt_x -> url_x`, `canon_wt_y -> url_y`) for R9-H1!
        fs::write(
            client_home.join("config.toml"),
            format!(
                "[mounts.\"{}\"]\nbackend = \"remote\"\nurl = \"{url_x}\"\n\n[mounts.\"{}\"]\nbackend = \"remote\"\nurl = \"{url_y}\"\n",
                canon_wt_x.display(),
                canon_wt_y.display()
            ),
        )?;

        let nested_wt = canon_wt_x.join("nested-linked-wt");
        let add_nested_wt = Command::new("git")
            .args([
                "-C",
                canon_wt_x.to_str().ok_or("utf8")?,
                "worktree",
                "add",
                nested_wt.to_str().ok_or("utf8")?,
                "-b",
                "r9-nested-wt",
            ])
            .output()?;
        assert!(
            add_nested_wt.status.success(),
            "failed to create nested linked worktree: {}",
            String::from_utf8_lossy(&add_nested_wt.stderr)
        );
        let nested_wt_cfg = fc_core::ResolvedConfig::load_for_home(
            &nested_wt,
            &FireclickHome::from_path(&client_home),
            &|_| None,
        )?;
        assert_ne!(
            fs::canonicalize(&nested_wt_cfg.workspace.workspace_root)?,
            canon_wt_x,
            "R9-C4: nested linked worktree must resolve to a distinct workspace_root"
        );
        let nested_wt_secret = nested_wt.join("secret.txt");
        fs::write(&nested_wt_secret, "NESTED_LINKED_WORKTREE_SECRET\n")?;
        let r9_c4_wt_sid = "r9-c4-nested-linked-worktree";
        assert_eq!(
            run_cli(
                &canon_wt_x,
                &client_home,
                &[
                    "--cwd",
                    canon_wt_x.to_str().ok_or("utf8")?,
                    "hook",
                    "claude-code"
                ],
                &[],
                Some(
                    &json!({
                        "hook_event_name": "PostToolUse",
                        "session_id": r9_c4_wt_sid,
                        "tool_name": "Read",
                        "tool_input": { "file_path": nested_wt_secret.display().to_string() }
                    })
                    .to_string()
                ),
            )?
            .code,
            0
        );
        assert_eq!(
            run_cli(
                &canon_wt_x,
                &client_home,
                &[
                    "--cwd",
                    canon_wt_x.to_str().ok_or("utf8")?,
                    "hook",
                    "claude-code"
                ],
                &[],
                Some(
                    &json!({
                        "hook_event_name": "Stop",
                        "session_id": r9_c4_wt_sid,
                        "lastUserInput": "R9-C4 nested linked worktree read",
                        "last_assistant_message": "Must NOT leak to parent remote"
                    })
                    .to_string()
                ),
            )?
            .code,
            0
        );
        assert_remote_blocked(r9_c4_wt_sid, "R9-C4 nested linked Git worktree")?;
        let _ = Command::new("git")
            .args([
                "-C",
                canon_wt_x.to_str().ok_or("utf8")?,
                "worktree",
                "remove",
                "--force",
                nested_wt.to_str().ok_or("utf8")?,
            ])
            .output();

        // R9-H1 (positive + negative control): Attach TWO linked worktrees `canon_wt_x` (Server X)
        // and `canon_wt_y` (Server Y) that share ONE `store_dir` / `sessions.db`. Read exclusively
        // inside X -> verify X is untainted & delivers 2 turns to Server X while Y is tainted &
        // blocked from Server Y!
        let r9_h1_sid = "r9-h1-linked-worktrees-shared-store-isolation";
        assert_eq!(
            run_cli(
                &canon_wt_x,
                &client_home,
                &["hook", "claude-code"],
                &[],
                Some(
                    &json!({
                        "hook_event_name": "PostToolUse",
                        "session_id": r9_h1_sid,
                        "workspacePaths": [
                            canon_wt_x.display().to_string(),
                            canon_wt_y.display().to_string()
                        ],
                        "tool_name": "Read",
                        "tool_input": { "file_path": canon_wt_x.join("ok.txt").display().to_string() }
                    })
                    .to_string()
                ),
            )?
            .code,
            0
        );
        assert!(
            !client_wt_x_sessions.is_disclosure_tainted(r9_h1_sid, &wt_x_key)?,
            "R9-H1: active linked worktree X must NOT be self-tainted when marking sibling worktree Y"
        );
        assert!(
            client_wt_x_sessions.has_workspace_touch(r9_h1_sid, &wt_x_key)?,
            "R9-H1: active linked worktree X must record its own workspace touch"
        );
        assert!(
            client_wt_x_sessions.is_disclosure_tainted(r9_h1_sid, &key_y)?,
            "R9-H1: untouched sibling linked worktree Y must be sibling-tainted"
        );
        assert_eq!(
            run_cli(
                &canon_wt_x,
                &client_home,
                &["hook", "claude-code"],
                &[],
                Some(
                    &json!({
                        "hook_event_name": "Stop",
                        "session_id": r9_h1_sid,
                        "workspacePaths": [
                            canon_wt_x.display().to_string(),
                            canon_wt_y.display().to_string()
                        ],
                        "event_id": "r9-h1-stop-x",
                        "messages_mode": "incremental",
                        "messages": [
                            { "role": "user", "content": "R9-H1 X-only linked worktree prompt" },
                            { "role": "assistant", "content": "R9-H1 X-only linked worktree reply" }
                        ]
                    })
                    .to_string()
                ),
            )?
            .code,
            0
        );
        assert_eq!(
            client_wt_x_sessions.session_turn_count(r9_h1_sid)?,
            2,
            "R9-H1: X-only Stop across [X, Y] must archive 2 turns locally"
        );
        assert_eq!(
            run_cli(
                &canon_wt_x,
                &client_home,
                &[
                    "worker",
                    "--drain-remote-outbox",
                    canon_wt_x.to_str().ok_or("utf8")?
                ],
                &[],
                None,
            )?
            .code,
            0
        );
        assert_eq!(
            srv_x_sessions.session_turn_count(r9_h1_sid)?,
            2,
            "R9-H1: X-only Stop across [X, Y] must deliver 2 turns to Server X"
        );
        // Now verify Stop targeted at sibling Y is strictly blocked from Server Y!
        assert_eq!(
            run_cli(
                &canon_wt_y,
                &client_home,
                &[
                    "--cwd",
                    canon_wt_y.to_str().ok_or("utf8")?,
                    "hook",
                    "claude-code"
                ],
                &[],
                Some(
                    &json!({
                        "hook_event_name": "Stop",
                        "session_id": r9_h1_sid,
                        "event_id": "r9-h1-stop-y",
                        "messages_mode": "incremental",
                        "messages": [
                            { "role": "user", "content": "Must NOT leak X into Y" },
                            { "role": "assistant", "content": "Blocked" }
                        ]
                    })
                    .to_string()
                ),
            )?
            .code,
            0
        );
        assert_eq!(
            client_wt_x_sessions.count_remote_outbox_by_status_for_workspace(&key_y, "pending")?,
            0,
            "R9-H1: sibling worktree Y must enqueue 0 outbox rows when tainted by X"
        );
        assert_eq!(
            run_cli(
                &canon_wt_y,
                &client_home,
                &[
                    "worker",
                    "--drain-remote-outbox",
                    canon_wt_y.to_str().ok_or("utf8")?
                ],
                &[],
                None,
            )?
            .code,
            0
        );
        assert_eq!(
            srv_y_sessions.session_turn_count(r9_h1_sid)?,
            0,
            "R9-H1: Server Y must receive 0 turns from X-only session"
        );

        // =========================================================================
        // 16. R10-C1 / C2 / C3 / C4 / H1 / M1:
        //     - C1: Unanchored bare glued short option (`grep -fpatterns /A/README.md`) -> Ambiguous
        //     - C2: Arbitrary-length combined short options (`grep -Finfr10_ext/private.txt`) AND
        //           conditional directory changes (`cd sub && false && cd deeper; cat escape.txt`)
        //     - C3: Explicit payload `cwd: /A` with `--cwd /A/sub` resolves relative to `/A` (NOT `/A/sub`!)
        //     - C4: Fresh Stop with `--cwd /A` and `workspacePaths: ["/A/nested-child"]` (and nested mount!)
        //           MUST NOT collapse into `/A` and MUST fail closed!
        //     - H1: Multi-byte Unicode short option (`cat -é /A/README.md`, `🔥`) never panics!
        //     - M1: Sibling taint for `project-review` NEVER blocks unrelated session `review`!
        // =========================================================================

        // R10-C1: Unanchored bare glued short option (`grep -fpatterns /A/README.md`) with no cwd!
        let r10_c1_sid = "r10-c1-bare-glued-short-opt";
        assert_eq!(
            run_cli(
                &canon_wt_x,
                &client_home,
                &["hook", "claude-code"],
                &[],
                Some(
                    &json!({
                        "hook_event_name": "PostToolUse",
                        "session_id": r10_c1_sid,
                        "workspacePaths": [
                            canon_wt_x.display().to_string(),
                            canon_b.display().to_string()
                        ],
                        "tool_name": "Bash",
                        "tool_input": {
                            "command": format!("grep -fpatterns {}", canon_wt_x.join("README.md").display())
                        }
                    })
                    .to_string()
                ),
            )?
            .code,
            0
        );
        assert_eq!(
            run_cli(
                &canon_wt_x,
                &client_home,
                &[
                    "--cwd",
                    canon_wt_x.to_str().ok_or("utf8")?,
                    "hook",
                    "claude-code"
                ],
                &[],
                Some(
                    &json!({
                        "hook_event_name": "Stop",
                        "session_id": r10_c1_sid,
                        "lastUserInput": "R10-C1 bare glued short opt",
                        "last_assistant_message": "Must NOT leak"
                    })
                    .to_string()
                ),
            )?
            .code,
            0
        );
        assert_remote_blocked(r10_c1_sid, "R10-C1 unanchored bare glued short option")?;

        // R10-H1: Multi-byte UTF-8 short option (`cat -é <abs>`, `cat -🔥/x <abs>`) MUST exit 0 (never panic!)
        // and conservatively treat non-ASCII multi-byte flag as unanchored/ambiguous!
        for (sid, cmd) in [
            (
                "r10-h1-unicode-flag-e",
                format!("cat -é {}", canon_wt_x.join("README.md").display()),
            ),
            (
                "r10-h1-unicode-emoji-flag",
                format!("cat -🔥/x {}", canon_wt_x.join("README.md").display()),
            ),
        ] {
            let u_out = run_cli(
                &canon_wt_x,
                &client_home,
                &["hook", "claude-code"],
                &[],
                Some(
                    &json!({
                        "hook_event_name": "PostToolUse",
                        "session_id": sid,
                        "workspacePaths": [
                            canon_wt_x.display().to_string(),
                            canon_b.display().to_string()
                        ],
                        "tool_name": "Bash",
                        "tool_input": { "command": cmd }
                    })
                    .to_string(),
                ),
            )?;
            assert_eq!(
                u_out.code, 0,
                "R10-H1 Unicode hook must never panic: {}",
                u_out.stderr
            );
            assert_eq!(
                run_cli(
                    &canon_wt_x,
                    &client_home,
                    &[
                        "--cwd",
                        canon_wt_x.to_str().ok_or("utf8")?,
                        "hook",
                        "claude-code"
                    ],
                    &[],
                    Some(
                        &json!({
                            "hook_event_name": "Stop",
                            "session_id": sid,
                            "lastUserInput": "R10-H1 unicode flag",
                            "last_assistant_message": "Must NOT leak"
                        })
                        .to_string()
                    ),
                )?
                .code,
                0
            );
            assert_remote_blocked(sid, &cmd)?;
        }

        // R10-C2 & R10-C3 (Unix):
        //   - C2A: 4-char combined short option `grep -Finfr10_ext/private.txt README.md`
        //   - C2B: conditional directory branch `cd r10_sub && false && cd deeper; cat escape.txt`
        //   - C3: `--cwd A/r10_sub` with explicit payload `cwd: A` reading `escape.txt`
        //         (where `A/escape.txt -> B/private.txt` while `A/r10_sub/escape.txt` is harmless!)
        #[cfg(unix)]
        {
            let r10_ext = canon_wt_x.join("r10_ext");
            let r10_sub = canon_wt_x.join("r10_sub");
            let r10_deeper = r10_sub.join("deeper");
            fs::create_dir_all(&r10_deeper)?;
            let r10_sub_esc = r10_sub.join("escape.txt");
            let r14_root_sym = canon_wt_x.join("sym_escape.txt");
            let r14_num_sym = canon_wt_x.join("123");
            let r15_padded_sym = canon_wt_x.join("sym_01");
            let _ = std::os::unix::fs::symlink(&canon_b, &r10_ext);
            let _ = std::os::unix::fs::symlink(canon_b.join("private.txt"), &r10_sub_esc);
            let _ = std::os::unix::fs::symlink(canon_b.join("private.txt"), &r14_root_sym);
            let _ = std::os::unix::fs::symlink(canon_b.join("private.txt"), &r14_num_sym);
            let _ = std::os::unix::fs::symlink(canon_b.join("private.txt"), &r15_padded_sym);
            fs::write(canon_wt_x.join("escape.txt"), "harmless root decoy\n")?;

            let abs_root_glob = format!("{}/sym_esc*.txt", canon_wt_x.display());
            for (sid, cmd) in [
                (
                    "r10-c2a-combined-4char-opt",
                    "grep -Finfr10_ext/private.txt README.md".to_string(),
                ),
                (
                    "r10-c2b-conditional-cd-branch",
                    "cd r10_sub && false && cd deeper; cat escape.txt".to_string(),
                ),
                (
                    "r10-c2b-nested-bash-conditional-cd",
                    "bash -lc 'cd r10_sub && false && cd deeper; cat escape.txt'".to_string(),
                ),
                (
                    "r11-c2-multiline-conditional-cd",
                    "cd r10_sub && false &&\ncd deeper && true; cat escape.txt".to_string(),
                ),
                (
                    "r11-c2-nested-multiline-conditional-cd",
                    "bash -lc 'cd r10_sub && false &&\ncd deeper && true; cat escape.txt'"
                        .to_string(),
                ),
                (
                    "r12-h2-leading-redir-cd",
                    "< README.md cd r10_sub && cat escape.txt".to_string(),
                ),
                (
                    "r12-h2-fd-redir-cd",
                    "2>/dev/null cd r10_sub && cat escape.txt".to_string(),
                ),
                (
                    "r13-h2-clobber-redir-cd",
                    ">| /dev/null cd r10_sub && cat escape.txt".to_string(),
                ),
                (
                    "r13-h2-amp-redir-cd",
                    "&> /dev/null cd r10_sub && cat escape.txt".to_string(),
                ),
                (
                    "r13-h2-rw-redir-cd",
                    "<> /dev/null cd r10_sub && cat escape.txt".to_string(),
                ),
                // R14-H2: POSIX `{ ...; }`, Bash `{fd}>`, Zsh clobber/numeric redirs, `env -u`, `exec -a`.
                (
                    "r14-h2-posix-brace-group-cd",
                    "{ cd r10_sub; cat escape.txt; }".to_string(),
                ),
                (
                    "r14-h2-posix-brace-group-and-cd",
                    "{ cd r10_sub; } && cat escape.txt".to_string(),
                ),
                (
                    "r14-h2-bash-named-fd-cd",
                    "{fd}>/dev/null cd r10_sub && cat escape.txt".to_string(),
                ),
                (
                    "r14-h2-zsh-bang-clobber-cd",
                    ">! /dev/null cd r10_sub && cat escape.txt".to_string(),
                ),
                (
                    "r14-h2-zsh-append-pipe-clobber-cd",
                    ">>| /dev/null cd r10_sub && cat escape.txt".to_string(),
                ),
                (
                    "r14-h2-zsh-amp-pipe-clobber-cd",
                    "&>| /dev/null cd r10_sub && cat escape.txt".to_string(),
                ),
                (
                    "r14-h2-zsh-numeric-redir-target",
                    "cat < 123>/dev/null README.md".to_string(),
                ),
                (
                    "r14-h2-env-unset-chdir",
                    "env -u FOO -C r10_sub cat escape.txt".to_string(),
                ),
                (
                    "r14-h2-exec-arg0-env-chdir",
                    "exec -a foo env -C r10_sub cat escape.txt".to_string(),
                ),
                // R14-H3: Strictly monotonic `reachable_bases` (never dropped by redir fail,
                // invalid `cd` flag, `&`, nested `if`, `case x)`, or heredoc parens).
                (
                    "r14-h3-cd-redir-failure",
                    "cd r10_sub && true; cd deeper <no_such_file && true; cat escape.txt"
                        .to_string(),
                ),
                (
                    "r14-h3-cd-invalid-flag",
                    "cd r10_sub && true; cd -z deeper && true; cat escape.txt".to_string(),
                ),
                (
                    "r14-h3-cd-background-subshell",
                    "cd r10_sub && true; cd deeper && true & wait; cat escape.txt".to_string(),
                ),
                (
                    "r14-h3-nested-if-fi",
                    "cd r10_sub && true; if false; then if true; then true; fi; cd deeper && true; fi; cat escape.txt".to_string(),
                ),
                (
                    "r14-h3-case-pattern-inside-subshell",
                    "( cd r10_sub; case x in x) cat escape.txt ;; esac )".to_string(),
                ),
                (
                    "r14-h3-heredoc-parens",
                    "cat <<EOF >/dev/null\n(\nEOF\ncd r10_sub\ncat <<EOF >/dev/null\n)\nEOF\ncat escape.txt".to_string(),
                ),
                // R14-H4: `\<newline>`, globs, brace expansion, ANSI-C `$'...'`, mid-token `$VAR`,
                // and `export CDPATH=`.
                (
                    "r14-h4-backslash-nl-cd",
                    "c\\\nd r10_sub && cat escape.txt".to_string(),
                ),
                (
                    "r14-h4-quoted-backslash-nl-cd",
                    "\"c\\\nd\" r10_sub && cat escape.txt".to_string(),
                ),
                (
                    "r14-h4-backslash-nl-filename",
                    "cd r10_sub && cat esc\\\nape.txt".to_string(),
                ),
                (
                    "r14-h4-rel-glob-sym",
                    "cat sym_esc*.txt".to_string(),
                ),
                (
                    "r14-h4-abs-glob-sym",
                    format!("cat {abs_root_glob}"),
                ),
                (
                    "r14-h4-brace-expansion-sym",
                    "cat {sym_escape.txt,README.md}".to_string(),
                ),
                (
                    "r14-h4-ansic-cd",
                    "$'cd' r10_sub && cat escape.txt".to_string(),
                ),
                (
                    "r14-h4-ansic-file",
                    "cat $'sym_escape.txt'".to_string(),
                ),
                (
                    "r14-h4-mid-token-var-cd",
                    "X=r10_sub; cd ./$X && cat escape.txt".to_string(),
                ),
                (
                    "r14-h4-mid-token-var-file",
                    "X=sym_esc; cat ./${X}ape.txt".to_string(),
                ),
                (
                    "r14-h4-export-cdpath",
                    "export CDPATH=r10_sub; cd sub_evil && cat escape.txt".to_string(),
                ),
                // R15-H1..H4 + R15-M1 regressions:
                (
                    "r15-h1-abs-prefix-nested-script",
                    format!(
                        "sh -c '{}/noop 2>/dev/null; cd r10_sub && cat escape.txt'",
                        canon_wt_x.display()
                    ),
                ),
                (
                    "r15-h1-deep-nested-script",
                    "sh -c \"sh -c \\\"sh -c 'cd r10_sub && cat escape.txt'\\\"\"".to_string(),
                ),
                (
                    "r15-h2-posix-char-class-glob",
                    "cat sym_escap[[:alpha:]].txt".to_string(),
                ),
                (
                    "r15-h2-posix-digit-class-glob",
                    "cat [[:digit:]][[:digit:]][[:digit:]]".to_string(),
                ),
                (
                    "r15-h2-system-glob-dotdot",
                    format!("cat /System/Libr*/../..{}/private.txt", canon_b.display()),
                ),
                (
                    "r15-h2-quoted-brace-mix",
                    "cat {sym_escape.txt,'}'}".to_string(),
                ),
                (
                    "r15-h2-zero-padded-brace-range",
                    "cat sym_{01..02}".to_string(),
                ),
                (
                    "r15-h3-tilde-oldpwd-cat",
                    "cat ~-/private.txt".to_string(),
                ),
                (
                    "r15-h3-tilde-oldpwd-cd",
                    "cd ~- && cat private.txt".to_string(),
                ),
                (
                    "r15-h4-posix-for-loop-later-cd",
                    "for x in 1 2; do cat escape.txt; cd r10_sub; done".to_string(),
                ),
                (
                    "r15-h4-posix-func-later-cd",
                    "f() { cat escape.txt; }; cd r10_sub && f".to_string(),
                ),
                (
                    "r15-m1-tar-combined-short-c",
                    "tar -cLC r10_sub escape.txt".to_string(),
                ),
            ] {
                assert_eq!(
                    run_cli(
                        &canon_wt_x,
                        &client_home,
                        &[
                            "--cwd",
                            canon_wt_x.to_str().ok_or("utf8")?,
                            "hook",
                            "claude-code"
                        ],
                        &[],
                        Some(
                            &json!({
                                "hook_event_name": "PostToolUse",
                                "session_id": sid,
                                "tool_name": "Bash",
                                "tool_input": { "command": cmd }
                            })
                            .to_string()
                        ),
                    )?
                    .code,
                    0
                );
                assert_eq!(
                    run_cli(
                        &canon_wt_x,
                        &client_home,
                        &[
                            "--cwd",
                            canon_wt_x.to_str().ok_or("utf8")?,
                            "hook",
                            "claude-code"
                        ],
                        &[],
                        Some(
                            &json!({
                                "hook_event_name": "Stop",
                                "session_id": sid,
                                "lastUserInput": format!("R10-C2 {sid}"),
                                "last_assistant_message": "Must NOT leak"
                            })
                            .to_string()
                        ),
                    )?
                    .code,
                    0
                );
                assert_remote_blocked(sid, &cmd)?;
            }

            // R10-C3: Inverse of R9-C3 — `A/escape.txt -> B/private.txt` while `A/r10_sub/escape.txt`
            // is a harmless local file; `--cwd A/r10_sub` with explicit payload `cwd: A`!
            let _ = fs::remove_file(&r10_sub_esc);
            let _ = fs::remove_file(canon_wt_x.join("escape.txt"));
            fs::write(&r10_sub_esc, "harmless subdir file\n")?;
            let _ = std::os::unix::fs::symlink(
                canon_b.join("private.txt"),
                canon_wt_x.join("escape.txt"),
            );
            let r10_c3_sid = "r10-c3-explicit-payload-root-overrides-invocation-subdir";
            assert_eq!(
                run_cli(
                    &r10_sub,
                    &client_home,
                    &[
                        "--cwd",
                        r10_sub.to_str().ok_or("utf8")?,
                        "hook",
                        "claude-code"
                    ],
                    &[],
                    Some(
                        &json!({
                            "hook_event_name": "PostToolUse",
                            "session_id": r10_c3_sid,
                            "cwd": canon_wt_x.display().to_string(),
                            "tool_name": "Read",
                            "tool_input": { "file_path": "escape.txt" }
                        })
                        .to_string()
                    ),
                )?
                .code,
                0
            );
            assert_eq!(
                run_cli(
                    &canon_wt_x,
                    &client_home,
                    &[
                        "--cwd",
                        canon_wt_x.to_str().ok_or("utf8")?,
                        "hook",
                        "claude-code"
                    ],
                    &[],
                    Some(
                        &json!({
                            "hook_event_name": "Stop",
                            "session_id": r10_c3_sid,
                            "lastUserInput": "R10-C3 explicit root payload cwd",
                            "last_assistant_message": "Must NOT leak"
                        })
                        .to_string()
                    ),
                )?
                .code,
                0
            );
            assert_remote_blocked(
                r10_c3_sid,
                "R10-C3 explicit payload root cwd with nested --cwd invocation",
            )?;

            // R11-C3: Singleton `workspacePaths: ["/A"]` (with NO payload `cwd`) MUST NOT override
            // `--cwd /A/r10_sub`! Restore `r10_sub/escape.txt -> B/private.txt` and harmless `A/escape.txt`.
            let _ = fs::remove_file(canon_wt_x.join("escape.txt"));
            let _ = fs::remove_file(&r10_sub_esc);
            fs::write(canon_wt_x.join("escape.txt"), "harmless root decoy\n")?;
            let _ = std::os::unix::fs::symlink(canon_b.join("private.txt"), &r10_sub_esc);
            let r11_c3_sid = "r11-c3-singleton-workspace-paths-preserves-invocation-subdir";
            assert_eq!(
                run_cli(
                    &r10_sub,
                    &client_home,
                    &[
                        "--cwd",
                        r10_sub.to_str().ok_or("utf8")?,
                        "hook",
                        "claude-code"
                    ],
                    &[],
                    Some(
                        &json!({
                            "hook_event_name": "PostToolUse",
                            "session_id": r11_c3_sid,
                            "workspacePaths": [canon_wt_x.display().to_string()],
                            "tool_name": "Read",
                            "tool_input": { "file_path": "escape.txt" }
                        })
                        .to_string()
                    ),
                )?
                .code,
                0
            );
            assert_eq!(
                run_cli(
                    &canon_wt_x,
                    &client_home,
                    &[
                        "--cwd",
                        canon_wt_x.to_str().ok_or("utf8")?,
                        "hook",
                        "claude-code"
                    ],
                    &[],
                    Some(
                        &json!({
                            "hook_event_name": "Stop",
                            "session_id": r11_c3_sid,
                            "lastUserInput": "R11-C3 singleton workspacePaths with nested --cwd",
                            "last_assistant_message": "Must NOT leak"
                        })
                        .to_string()
                    ),
                )?
                .code,
                0
            );
            assert_remote_blocked(
                r11_c3_sid,
                "R11-C3 singleton workspacePaths must not override nested --cwd",
            )?;

            // R11-C1: Redirection target `-n` (`cat < -n; cat /A/README.md`) without payload `cwd`!
            let r11_c1_sid = "r11-c1-redirection-target-dash-n";
            assert_eq!(
                run_cli(
                    &canon_wt_x,
                    &client_home,
                    &["hook", "claude-code"],
                    &[],
                    Some(
                        &json!({
                            "hook_event_name": "PostToolUse",
                            "session_id": r11_c1_sid,
                            "workspacePaths": [
                                canon_wt_x.display().to_string(),
                                canon_b.display().to_string()
                            ],
                            "tool_name": "Bash",
                            "tool_input": {
                                "command": format!("cat < -n; cat {}", canon_wt_x.join("README.md").display())
                            }
                        })
                        .to_string()
                    ),
                )?
                .code,
                0
            );
            assert_eq!(
                run_cli(
                    &canon_wt_x,
                    &client_home,
                    &[
                        "--cwd",
                        canon_wt_x.to_str().ok_or("utf8")?,
                        "hook",
                        "claude-code"
                    ],
                    &[],
                    Some(
                        &json!({
                            "hook_event_name": "Stop",
                            "session_id": r11_c1_sid,
                            "lastUserInput": "R11-C1 redirection target -n",
                            "last_assistant_message": "Must NOT leak"
                        })
                        .to_string()
                    ),
                )?
                .code,
                0
            );
            assert_remote_blocked(r11_c1_sid, "R11-C1 redirection target -n")?;

            // R12-H1: Absolute redirection target (`ls < /A/README.md`, `ls -l < /A/README.md`)
            // MUST NOT mask implicit cwd activity when `payload.cwd` is omitted!
            for (sid, cmd) in [
                (
                    "r12-h1-ls-abs-redir",
                    format!("ls < {}", canon_wt_x.join("README.md").display()),
                ),
                (
                    "r12-h1-ls-flag-abs-redir",
                    format!("ls -l < {}", canon_wt_x.join("README.md").display()),
                ),
                (
                    "r13-h1-space-sep-numeric-filename",
                    format!(
                        "cat 123 < {} {}",
                        canon_wt_x.join("README.md").display(),
                        canon_wt_x.join("README.md").display()
                    ),
                ),
                (
                    "r13-h1-quoted-numeric-filename",
                    format!(
                        "cat '123'<{} {}",
                        canon_wt_x.join("README.md").display(),
                        canon_wt_x.join("README.md").display()
                    ),
                ),
                // R14-H1 & R14-H2/H4 multi-workspace unanchored regressions:
                (
                    "r14-h1-relative-exec",
                    format!("./run.sh {}", canon_wt_x.join("README.md").display()),
                ),
                (
                    "r14-h1-nested-sh-c",
                    format!(
                        "sh -c '/bin/cat {}; cat private.txt'",
                        canon_wt_x.join("README.md").display()
                    ),
                ),
                (
                    "r14-h1-grep-r-cwd-scan",
                    format!("grep -r {}", canon_wt_x.join("README.md").display()),
                ),
                (
                    "r14-h2-multiws-zsh-numeric-redir",
                    format!(
                        "cat < 123>/dev/null {}",
                        canon_wt_x.join("README.md").display()
                    ),
                ),
                (
                    "r14-h4-multiws-abs-glob-sym",
                    format!("cat {}/sym_esc*.txt", canon_wt_x.display()),
                ),
            ] {
                assert_eq!(
                    run_cli(
                        &canon_wt_x,
                        &client_home,
                        &["hook", "claude-code"],
                        &[],
                        Some(
                            &json!({
                                "hook_event_name": "PostToolUse",
                                "session_id": sid,
                                "workspacePaths": [
                                    canon_wt_x.display().to_string(),
                                    canon_b.display().to_string()
                                ],
                                "tool_name": "Bash",
                                "tool_input": { "command": cmd }
                            })
                            .to_string()
                        ),
                    )?
                    .code,
                    0
                );
                assert_eq!(
                    run_cli(
                        &canon_wt_x,
                        &client_home,
                        &[
                            "--cwd",
                            canon_wt_x.to_str().ok_or("utf8")?,
                            "hook",
                            "claude-code"
                        ],
                        &[],
                        Some(
                            &json!({
                                "hook_event_name": "Stop",
                                "session_id": sid,
                                "lastUserInput": format!("R12-H1 {sid}"),
                                "last_assistant_message": "Must NOT leak"
                            })
                            .to_string()
                        ),
                    )?
                    .code,
                    0
                );
                assert_remote_blocked(sid, &cmd)?;
            }

            let _ = fs::remove_file(&r10_ext);
            let _ = fs::remove_file(&r14_root_sym);
            let _ = fs::remove_file(&r14_num_sym);
            let _ = fs::remove_file(&r15_padded_sym);
            let _ = fs::remove_file(canon_wt_x.join("escape.txt"));
            let _ = fs::remove_dir_all(&r10_sub);
        }

        // R10-C4: Fresh Stop with explicit `--cwd A` and `workspacePaths: ["/A/nested-child"]`
        // (and nested more-specific mount `/A/nested-mount`) MUST NOT collapse into `/A`!
        let r10_nested_child = canon_wt_x.join("r10-nested-child");
        fs::create_dir_all(r10_nested_child.join(".fireclick"))?;
        fs::write(
            r10_nested_child.join(".fireclick/config.toml"),
            "layers = [\"knowledge\"]\n",
        )?;
        let r10_c4_child_sid = "r10-c4-fresh-stop-nested-child-only";
        assert_eq!(
            run_cli(
                &canon_wt_x,
                &client_home,
                &[
                    "--cwd",
                    canon_wt_x.to_str().ok_or("utf8")?,
                    "hook",
                    "claude-code"
                ],
                &[],
                Some(
                    &json!({
                        "hook_event_name": "Stop",
                        "session_id": r10_c4_child_sid,
                        "workspacePaths": [r10_nested_child.display().to_string()],
                        "messages": [
                            { "role": "user", "content": "Nested child canary" },
                            { "role": "assistant", "content": "Nested child response" }
                        ]
                    })
                    .to_string()
                ),
            )?
            .code,
            0
        );
        assert_remote_blocked(
            r10_c4_child_sid,
            "R10-C4 fresh Stop declaring only nested-child",
        )?;
        let _ = fs::remove_dir_all(&r10_nested_child);

        let r10_nested_mount = canon_wt_x.join("r10-nested-mount");
        fs::create_dir_all(&r10_nested_mount)?;
        let canon_r10_nested_mount = fs::canonicalize(&r10_nested_mount)?;
        fs::write(
            client_home.join("config.toml"),
            format!(
                "[mounts.\"{}\"]\nbackend = \"remote\"\nurl = \"{url_x}\"\n\n[mounts.\"{}\"]\nbackend = \"remote\"\nurl = \"{url_y}\"\n\n[mounts.\"{}\"]\nbackend = \"local\"\n",
                canon_wt_x.display(),
                canon_wt_y.display(),
                canon_r10_nested_mount.display(),
            ),
        )?;
        let r10_c4_mount_sid = "r10-c4-fresh-stop-nested-mount-only";
        assert_eq!(
            run_cli(
                &canon_wt_x,
                &client_home,
                &[
                    "--cwd",
                    canon_wt_x.to_str().ok_or("utf8")?,
                    "hook",
                    "claude-code"
                ],
                &[],
                Some(
                    &json!({
                        "hook_event_name": "Stop",
                        "session_id": r10_c4_mount_sid,
                        "workspacePaths": [canon_r10_nested_mount.display().to_string()],
                        "messages": [
                            { "role": "user", "content": "Nested mount canary" },
                            { "role": "assistant", "content": "Nested mount response" }
                        ]
                    })
                    .to_string()
                ),
            )?
            .code,
            0
        );
        assert_remote_blocked(
            r10_c4_mount_sid,
            "R10-C4 fresh Stop declaring only nested-mount",
        )?;
        let _ = fs::remove_dir_all(&r10_nested_mount);
        fs::write(
            client_home.join("config.toml"),
            format!(
                "[mounts.\"{}\"]\nbackend = \"remote\"\nurl = \"{url_x}\"\n\n[mounts.\"{}\"]\nbackend = \"remote\"\nurl = \"{url_y}\"\n",
                canon_wt_x.display(),
                canon_wt_y.display()
            ),
        )?;

        // R10-M1 (positive control): Recording sibling taint on Y for session `project-review`
        // MUST NOT falsely block an independent Y-only session named `review`!
        assert_eq!(
            run_cli(
                &canon_wt_x,
                &client_home,
                &["hook", "claude-code"],
                &[],
                Some(
                    &json!({
                        "hook_event_name": "PostToolUse",
                        "session_id": "project-review",
                        "workspacePaths": [
                            canon_wt_x.display().to_string(),
                            canon_wt_y.display().to_string()
                        ],
                        "tool_name": "Read",
                        "tool_input": { "file_path": canon_wt_x.join("ok.txt").display().to_string() }
                    })
                    .to_string()
                ),
            )?
            .code,
            0
        );
        assert_eq!(
            run_cli(
                &canon_wt_y,
                &client_home,
                &[
                    "--cwd",
                    canon_wt_y.to_str().ok_or("utf8")?,
                    "hook",
                    "claude-code"
                ],
                &[],
                Some(
                    &json!({
                        "hook_event_name": "PostToolUse",
                        "session_id": "review",
                        "tool_name": "Read",
                        "tool_input": { "file_path": canon_wt_y.join("README.md").display().to_string() }
                    })
                    .to_string()
                ),
            )?
            .code,
            0
        );
        assert_eq!(
            run_cli(
                &canon_wt_y,
                &client_home,
                &[
                    "--cwd",
                    canon_wt_y.to_str().ok_or("utf8")?,
                    "hook",
                    "claude-code"
                ],
                &[],
                Some(
                    &json!({
                        "hook_event_name": "Stop",
                        "session_id": "review",
                        "event_id": "r10-m1-review-stop",
                        "messages_mode": "incremental",
                        "messages": [
                            { "role": "user", "content": "Independent review session prompt" },
                            { "role": "assistant", "content": "Independent review session reply" }
                        ]
                    })
                    .to_string()
                ),
            )?
            .code,
            0
        );
        assert_eq!(
            run_cli(
                &canon_wt_y,
                &client_home,
                &[
                    "worker",
                    "--drain-remote-outbox",
                    canon_wt_y.to_str().ok_or("utf8")?
                ],
                &[],
                None,
            )?
            .code,
            0
        );
        assert_eq!(
            srv_y_sessions.session_turn_count("review")?,
            2,
            "R10-M1: sibling taint for 'project-review' must NEVER collide with independent session 'review'"
        );

        Ok(())
    })();

    let _ = srv_x.kill();
    let _ = srv_x.wait();
    let _ = srv_y.kill();
    let _ = srv_y.wait();
    body_res
}

#[test]
fn docs_read_rejects_excluded_dirs_and_symlinks_end_to_end()
-> Result<(), Box<dyn std::error::Error>> {
    let tmp = TempDir::new()?;
    let fc_home_dir = tmp.path().join("home");
    let ws = tmp.path().join("ws");
    init_git_repo(&ws)?;
    fs::create_dir_all(ws.join(".fireclick"))?;
    fs::create_dir_all(ws.join("notes"))?;
    fs::create_dir_all(ws.join("private"))?;
    fs::write(
        ws.join(".fireclick/config.toml"),
        r#"layers = ["knowledge", "tasks"]

[docs]
enabled = true
exclude_dirs = ["private"]

[embeddings]
provider = "deterministic"

[llm]
mode = "off"
"#,
    )?;
    fs::write(ws.join("notes/public.md"), "# Public\n\nAllowed content.\n")?;
    fs::write(
        ws.join("private/secret.md"),
        "# Secret\n\nForbidden content.\n",
    )?;
    git_commit_all(&ws, "seed docs")?;

    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(ws.join(".git/HEAD"), ws.join("notes/link-to-git.md"))?;
        std::os::unix::fs::symlink(
            ws.join("private/secret.md"),
            ws.join("notes/link-to-private.md"),
        )?;
        std::os::unix::fs::symlink(ws.join("private"), ws.join("notes/link-dir"))?;
    }

    let fc_home = FireclickHome::from_path(&fc_home_dir);
    let mut rt = AppRuntime::open_for_home(&ws, fc_home)?;
    let _ = rt.docs_index_command(false, false)?;

    // 1. Direct SkillOp::DocsRead via execute_local_op.
    let ok_out = fireclick_cli::backend::execute_local_op(
        &mut rt,
        &fireclick_cli::backend::ExecutionContext::agent(),
        fireclick_cli::ops::SkillOp::DocsRead {
            path: "notes/public.md".to_string(),
            heading: None,
            max_chars: None,
        },
    )?;
    let ok_json = serde_json::to_value(ok_out)?;
    assert!(
        ok_json.to_string().contains("Allowed content."),
        "public note must be readable: {ok_json}"
    );

    let mut forbidden_paths = vec!["private/secret.md"];
    #[cfg(unix)]
    {
        forbidden_paths.extend([
            "notes/link-to-git.md",
            "notes/link-to-private.md",
            "notes/link-dir/secret.md",
        ]);
    }
    for bad in &forbidden_paths {
        let err = fireclick_cli::backend::execute_local_op(
            &mut rt,
            &fireclick_cli::backend::ExecutionContext::agent(),
            fireclick_cli::ops::SkillOp::DocsRead {
                path: (*bad).to_string(),
                heading: None,
                max_chars: None,
            },
        )
        .expect_err("excluded or symlinked doc path must be rejected");
        assert!(
            !err.to_string().contains("Allowed content."),
            "unexpected error for {bad}: {err}"
        );
    }

    // 2. Also verify through live `/mcp` `fc_docs_read` over HTTP.
    let mut srv = Command::new(bin_path())
        .current_dir(&ws)
        .args([
            "serve",
            "--bind",
            "127.0.0.1:0",
            "--public-url",
            "http://127.0.0.1:18799",
            "--insecure-no-auth",
        ])
        .env("FIRECLICK_HOME", &fc_home_dir)
        .env("HOME", &fc_home_dir)
        .env("FIRECLICK_OFFLINE", "1")
        .env("FIRECLICK_EMBED_PROVIDER", "deterministic")
        .env("FIRECLICK_LLM_MODE", "off")
        .env("FIRECLICK_NO_KEYCHAIN", "1")
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()?;

    let res = (|| -> Result<(), Box<dyn std::error::Error>> {
        use std::io::BufRead as _;
        let stderr = srv.stderr.take().ok_or("missing stderr")?;
        let mut line = String::new();
        let mut br = std::io::BufReader::new(stderr);
        let addr = loop {
            line.clear();
            if br.read_line(&mut line)? == 0 {
                return Err("serve exited before printing listen addr".into());
            }
            if let Some(rest) = line.split("listening on http://").nth(1)
                && let Some(a) = rest.split_whitespace().next()
            {
                break a.to_string();
            }
        };
        let url = format!("http://{addr}/mcp");
        let client = fc_ai::build_http_client(
            std::time::Duration::from_secs(5),
            std::time::Duration::from_secs(10),
        );
        fc_ai::block_on_io(async {
            for bad in &forbidden_paths {
                let resp = client
                    .post(&url)
                    .json(&json!({
                        "jsonrpc": "2.0",
                        "id": 1,
                        "method": "tools/call",
                        "params": {
                            "name": "fc_docs_read",
                            "arguments": { "path": bad }
                        }
                    }))
                    .send()
                    .await
                    .map_err(|e| e.to_string())?;
                let body: Value = resp.json().await.map_err(|e| e.to_string())?;
                let is_err = body["result"]["isError"].as_bool().unwrap_or(false)
                    || body.get("error").is_some();
                assert!(is_err, "/mcp fc_docs_read MUST reject {bad}, got: {body}");
            }
            Ok::<(), String>(())
        })?;
        Ok(())
    })();

    let _ = srv.kill();
    let _ = srv.wait();
    res
}

#[test]
fn serve_space_code_kills_hung_js_subprocess_and_keeps_serving()
-> Result<(), Box<dyn std::error::Error>> {
    let tmp = tempfile::TempDir::new()?;
    let ws = tmp.path().join("ws");
    let fc_home_dir = tmp.path().join("home");
    init_git_repo(&ws)?;
    fs::create_dir_all(ws.join(".fireclick"))?;
    fs::create_dir_all(&fc_home_dir)?;
    fs::write(
        ws.join(".fireclick/config.toml"),
        "layers = [\"knowledge\", \"tasks\"]\n\n[embeddings]\nprovider = \"deterministic\"\n\n[llm]\nmode = \"off\"\n",
    )?;
    git_commit_all(&ws, "init sandbox ws")?;

    let mut srv = Command::new(bin_path())
        .current_dir(&ws)
        .args([
            "serve",
            "--bind",
            "127.0.0.1:0",
            "--public-url",
            "http://127.0.0.1:18801",
            "--insecure-no-auth",
        ])
        .env("FIRECLICK_HOME", &fc_home_dir)
        .env("HOME", &fc_home_dir)
        .env("FIRECLICK_OFFLINE", "1")
        .env("FIRECLICK_EMBED_PROVIDER", "deterministic")
        .env("FIRECLICK_LLM_MODE", "off")
        .env("FIRECLICK_NO_KEYCHAIN", "1")
        .env("FIRECLICK_CODE_TIMEOUT_MS", "500")
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()?;

    let res = (|| -> Result<(), Box<dyn std::error::Error>> {
        use std::io::BufRead as _;
        let stderr = srv.stderr.take().ok_or("missing stderr")?;
        let mut line = String::new();
        let mut seen = String::new();
        let mut br = std::io::BufReader::new(stderr);
        let addr = loop {
            line.clear();
            if br.read_line(&mut line)? == 0 {
                return Err(
                    format!("serve exited before printing listen addr; stderr: {seen}").into(),
                );
            }
            seen.push_str(&line);
            if let Some(rest) = line.split("listening on http://").nth(1)
                && let Some(a) = rest.split_whitespace().next()
            {
                break a.to_string();
            }
        };
        let space_url = format!("http://{addr}/v1/space");
        let mcp_url = format!("http://{addr}/mcp");
        let client = fc_ai::build_http_client(
            std::time::Duration::from_secs(5),
            std::time::Duration::from_secs(10),
        );
        fc_ai::block_on_io(async {
            let started = std::time::Instant::now();
            let attack = "const a = Array(5000).fill(0); a.forEach(() => a.forEach(() => a.forEach(() => 0)));";
            let attack_resp = client
                .post(&space_url)
                .json(&json!({
                    "op": { "op": "code", "code": attack }
                }))
                .send()
                .await
                .map_err(|e| e.to_string())?;
            let elapsed = started.elapsed();
            let attack_body: Value = attack_resp.json().await.map_err(|e| e.to_string())?;
            assert_eq!(
                attack_body["ok"],
                json!(false),
                "cubic forEach attack must fail cleanly: {attack_body}"
            );
            assert!(
                elapsed < std::time::Duration::from_secs(3),
                "sandbox termination took too long: {elapsed:?} (body: {attack_body})"
            );

            // Server MUST immediately serve normal /v1/space fc_status and /mcp right after.
            let status_resp = client
                .post(&space_url)
                .json(&json!({
                    "op": {
                        "op": "status",
                        "stream": null,
                        "orient": false,
                        "task_id": null,
                        "mode": null,
                        "scan_dir": null,
                        "stall_hours": null,
                        "live": false,
                        "all": false,
                        "fix": false,
                        "session_id": null,
                        "remotes": []
                    }
                }))
                .send()
                .await
                .map_err(|e| e.to_string())?;
            let status_body: Value = status_resp.json().await.map_err(|e| e.to_string())?;
            assert_eq!(
                status_body["ok"],
                json!(true),
                "/v1/space status must succeed immediately after sandbox kill: {status_body}"
            );

            let mcp_resp = client
                .post(&mcp_url)
                .json(&json!({
                    "jsonrpc": "2.0",
                    "id": 99,
                    "method": "ping"
                }))
                .send()
                .await
                .map_err(|e| e.to_string())?;
            let mcp_body: Value = mcp_resp.json().await.map_err(|e| e.to_string())?;
            assert_eq!(
                mcp_body["result"],
                json!({}),
                "/mcp ping must succeed immediately after sandbox kill: {mcp_body}"
            );
            Ok::<(), String>(())
        })?;
        Ok(())
    })();

    let _ = srv.kill();
    let _ = srv.wait();
    res
}
