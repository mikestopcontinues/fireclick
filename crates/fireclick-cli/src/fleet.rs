use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use fc_core::db::{DbConn as Connection, DbResult, DbRow, OptionalRowExt as _};
use fc_core::fc_params as params;
use fc_core::{FireclickHome, ResolvedConfig, sanitize_slug};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::model_routing::{
    RouteContext, RouteRequest, RoutingRole, classify_prompt_for_routing,
    load_or_refresh_model_bands, load_provider_health, normalize_pi_thinking_level,
    recommend_route_with_context,
};
use crate::runtime::{CliError, resolve_decision_engine_from_config};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct FleetPeer {
    pub peer_id: String,
    pub role: String,
    pub harness: String,
    pub model: String,
    pub effort: String,
    pub cwd: String,
    pub worktree: String,
    pub rex_session_id: String,
    pub rex_window_id: String,
    pub rex_block_id: String,
    pub director_id: String,
    pub status: String,
    pub last_summary: String,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct FleetMessage {
    pub seq: i64,
    pub from_peer: String,
    pub to_peer: String,
    pub kind: String,
    pub body: String,
    pub created_at: String,
}

#[derive(Debug, Clone)]
pub struct RegisterPeerInput {
    pub peer_id: String,
    pub role: String,
    pub harness: String,
    pub model: String,
    pub effort: String,
    pub cwd: String,
    pub worktree: String,
    pub rex_session_id: String,
    pub rex_window_id: String,
    pub rex_block_id: String,
    pub director_id: String,
    pub status: String,
    pub last_summary: String,
}

#[derive(Debug, Clone)]
pub struct SpawnPeerInput {
    pub name: String,
    pub prompt: String,
    pub role: String,
    pub harness: String,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub cwd: PathBuf,
    pub worktree: bool,
    pub split: Option<String>,
    pub focus: bool,
    pub director_id: String,
    pub current_model: Option<String>,
    pub need_alt: bool,
    pub same_family: bool,
    pub dry_run: bool,
    pub no_rex: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SpawnPeerOutcome {
    pub peer: FleetPeer,
    pub routed_band: Option<String>,
    pub routed_family_mode: Option<String>,
    pub launch_argv: Vec<String>,
    pub launched_via: String,
    pub rex_warning: Option<String>,
    pub assign_seq: i64,
}

pub fn fleet_db_path(home: &FireclickHome) -> PathBuf {
    home.as_path().join("fleet.db")
}

fn now_iso8601() -> String {
    jiff::Timestamp::now().to_string()
}

pub struct FleetStore {
    conn: Connection,
}

impl FleetStore {
    pub fn open(home: &FireclickHome) -> Result<Self, CliError> {
        let path = fleet_db_path(home);
        Self::open_path(&path)
    }

    pub fn open_path(path: &Path) -> Result<Self, CliError> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let conn = Connection::open(path).map_err(|e| {
            CliError::Usage(format!("failed to open fleet db '{}': {e}", path.display()))
        })?;
        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA synchronous = NORMAL;
             PRAGMA busy_timeout = 5000;
             CREATE TABLE IF NOT EXISTS fleet_peers (
                 peer_id TEXT PRIMARY KEY,
                 role TEXT NOT NULL,
                 harness TEXT NOT NULL,
                 model TEXT NOT NULL DEFAULT '',
                 effort TEXT NOT NULL DEFAULT '',
                 cwd TEXT NOT NULL DEFAULT '',
                 worktree TEXT NOT NULL DEFAULT '',
                 rex_session_id TEXT NOT NULL DEFAULT '',
                 rex_window_id TEXT NOT NULL DEFAULT '',
                 rex_block_id TEXT NOT NULL DEFAULT '',
                 director_id TEXT NOT NULL DEFAULT 'director',
                 status TEXT NOT NULL DEFAULT 'starting',
                 last_summary TEXT NOT NULL DEFAULT '',
                 created_at TEXT NOT NULL,
                 updated_at TEXT NOT NULL
             );
             CREATE TABLE IF NOT EXISTS fleet_messages (
                 seq INTEGER PRIMARY KEY AUTOINCREMENT,
                 from_peer TEXT NOT NULL,
                 to_peer TEXT NOT NULL,
                 kind TEXT NOT NULL,
                 body TEXT NOT NULL,
                 created_at TEXT NOT NULL
             );
             CREATE INDEX IF NOT EXISTS idx_fleet_messages_to_seq
                 ON fleet_messages(to_peer, seq);
             CREATE INDEX IF NOT EXISTS idx_fleet_messages_kind_seq
                 ON fleet_messages(kind, seq);
             CREATE TABLE IF NOT EXISTS fleet_cursors (
                 subscriber_id TEXT PRIMARY KEY,
                 last_seq INTEGER NOT NULL DEFAULT 0,
                 updated_at TEXT NOT NULL
             );",
        )
        .map_err(|e| CliError::Usage(format!("fleet db schema init failed: {e}")))?;
        Ok(Self { conn })
    }

    pub fn register_peer(&self, input: &RegisterPeerInput) -> Result<FleetPeer, CliError> {
        let peer_id = sanitize_peer_id(&input.peer_id)?;
        let now = now_iso8601();
        let existing_created: Option<String> = self
            .conn
            .query_row(
                "SELECT created_at FROM fleet_peers WHERE peer_id = ?1",
                params![peer_id],
                |row| row.get(0),
            )
            .optional()
            .map_err(|e| CliError::Usage(format!("fleet query failed: {e}")))?;
        let created_at = existing_created.unwrap_or_else(|| now.clone());

        self.conn
            .execute(
                "INSERT INTO fleet_peers (
                    peer_id, role, harness, model, effort, cwd, worktree,
                    rex_session_id, rex_window_id, rex_block_id, director_id,
                    status, last_summary, created_at, updated_at
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15)
                 ON CONFLICT(peer_id) DO UPDATE SET
                    role = CASE WHEN excluded.role != '' THEN excluded.role ELSE fleet_peers.role END,
                    harness = CASE WHEN excluded.harness != '' THEN excluded.harness ELSE fleet_peers.harness END,
                    model = CASE WHEN excluded.model != '' THEN excluded.model ELSE fleet_peers.model END,
                    effort = CASE WHEN excluded.effort != '' THEN excluded.effort ELSE fleet_peers.effort END,
                    cwd = CASE WHEN excluded.cwd != '' THEN excluded.cwd ELSE fleet_peers.cwd END,
                    worktree = CASE WHEN excluded.worktree != '' THEN excluded.worktree ELSE fleet_peers.worktree END,
                    rex_session_id = CASE WHEN excluded.rex_session_id != '' THEN excluded.rex_session_id ELSE fleet_peers.rex_session_id END,
                    rex_window_id = CASE WHEN excluded.rex_window_id != '' THEN excluded.rex_window_id ELSE fleet_peers.rex_window_id END,
                    rex_block_id = CASE WHEN excluded.rex_block_id != '' THEN excluded.rex_block_id ELSE fleet_peers.rex_block_id END,
                    director_id = CASE WHEN excluded.director_id != '' THEN excluded.director_id ELSE fleet_peers.director_id END,
                    status = excluded.status,
                    last_summary = CASE WHEN excluded.last_summary != '' THEN excluded.last_summary ELSE fleet_peers.last_summary END,
                    updated_at = excluded.updated_at",
                params![
                    peer_id,
                    input.role,
                    input.harness,
                    input.model,
                    input.effort,
                    input.cwd,
                    input.worktree,
                    input.rex_session_id,
                    input.rex_window_id,
                    input.rex_block_id,
                    if input.director_id.trim().is_empty() {
                        "director"
                    } else {
                        input.director_id.trim()
                    },
                    if input.status.trim().is_empty() {
                        "starting"
                    } else {
                        input.status.trim()
                    },
                    input.last_summary,
                    created_at,
                    now,
                ],
            )
            .map_err(|e| CliError::Usage(format!("fleet register_peer failed: {e}")))?;

        self.get_peer(&peer_id)?
            .ok_or_else(|| CliError::Usage(format!("registered peer '{peer_id}' not found")))
    }

    pub fn get_peer(&self, peer_id: &str) -> Result<Option<FleetPeer>, CliError> {
        let norm = sanitize_peer_id(peer_id)?;
        self.conn
            .query_row(
                "SELECT peer_id, role, harness, model, effort, cwd, worktree,
                        rex_session_id, rex_window_id, rex_block_id, director_id,
                        status, last_summary, created_at, updated_at
                 FROM fleet_peers WHERE peer_id = ?1",
                params![norm],
                row_to_peer,
            )
            .optional()
            .map_err(|e| CliError::Usage(format!("fleet get_peer failed: {e}")))
    }

    pub fn list_peers(&self, include_killed: bool) -> Result<Vec<FleetPeer>, CliError> {
        let sql = if include_killed {
            "SELECT peer_id, role, harness, model, effort, cwd, worktree,
                    rex_session_id, rex_window_id, rex_block_id, director_id,
                    status, last_summary, created_at, updated_at
             FROM fleet_peers
             ORDER BY CASE status WHEN 'killed' THEN 2 WHEN 'done' THEN 1 ELSE 0 END, updated_at DESC"
        } else {
            "SELECT peer_id, role, harness, model, effort, cwd, worktree,
                    rex_session_id, rex_window_id, rex_block_id, director_id,
                    status, last_summary, created_at, updated_at
             FROM fleet_peers
             WHERE status != 'killed'
             ORDER BY CASE status WHEN 'waiting_user' THEN 0 WHEN 'working' THEN 1 WHEN 'idle' THEN 2 ELSE 3 END, updated_at DESC"
        };
        let mut stmt = self
            .conn
            .prepare(sql)
            .map_err(|e| CliError::Usage(format!("fleet list_peers prepare failed: {e}")))?;
        let rows = stmt
            .query_map([], row_to_peer)
            .map_err(|e| CliError::Usage(format!("fleet list_peers query failed: {e}")))?;
        let mut peers = Vec::new();
        for row in rows {
            peers.push(row.map_err(|e| CliError::Usage(format!("fleet row decode failed: {e}")))?);
        }
        Ok(peers)
    }

    pub fn post_message(
        &self,
        from_peer: &str,
        to_peer: &str,
        kind: &str,
        body: &str,
    ) -> Result<FleetMessage, CliError> {
        let from_norm = sanitize_peer_id(from_peer)?;
        let to_norm = if to_peer.trim() == "*" {
            "*".to_string()
        } else {
            sanitize_peer_id(to_peer)?
        };
        let now = now_iso8601();
        self.conn
            .execute(
                "INSERT INTO fleet_messages (from_peer, to_peer, kind, body, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                params![from_norm, to_norm, kind.trim(), body, now],
            )
            .map_err(|e| CliError::Usage(format!("fleet post_message failed: {e}")))?;
        let seq = self.conn.last_insert_rowid();
        Ok(FleetMessage {
            seq,
            from_peer: from_norm,
            to_peer: to_norm,
            kind: kind.trim().to_string(),
            body: body.to_string(),
            created_at: now,
        })
    }

    pub fn report_status(
        &self,
        peer_id: &str,
        status: &str,
        summary: &str,
        needs_user: bool,
        model: Option<&str>,
        effort: Option<&str>,
    ) -> Result<(FleetPeer, FleetMessage), CliError> {
        let norm = sanitize_peer_id(peer_id)?;
        let existing = self.get_peer(&norm)?;
        let director_id = existing
            .as_ref()
            .map(|p| p.director_id.clone())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| {
                env::var("FIRECLICK_DIRECTOR_ID")
                    .ok()
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or_else(|| "director".to_string())
            });
        let eff_status = if needs_user {
            "waiting_user"
        } else {
            status.trim()
        };
        let peer = self.register_peer(&RegisterPeerInput {
            peer_id: norm.clone(),
            role: existing
                .as_ref()
                .map_or_else(|| "orchestrator".to_string(), |p| p.role.clone()),
            harness: existing
                .as_ref()
                .map_or_else(|| "pi".to_string(), |p| p.harness.clone()),
            model: model.unwrap_or("").to_string(),
            effort: effort.unwrap_or("").to_string(),
            cwd: String::new(),
            worktree: String::new(),
            rex_session_id: String::new(),
            rex_window_id: String::new(),
            rex_block_id: env::var("REX_BLOCK").unwrap_or_default(),
            director_id: director_id.clone(),
            status: eff_status.to_string(),
            last_summary: summary.to_string(),
        })?;
        let kind = if needs_user || eff_status == "waiting_user" {
            "needs_user"
        } else if eff_status == "done" {
            "done"
        } else {
            "status"
        };
        let msg = self.post_message(&norm, &director_id, kind, summary)?;
        Ok((peer, msg))
    }

    pub fn recent_messages_for_peer(
        &self,
        peer_id: &str,
        limit: usize,
    ) -> Result<Vec<FleetMessage>, CliError> {
        let norm = sanitize_peer_id(peer_id)?;
        let mut stmt = self
            .conn
            .prepare(
                "SELECT seq, from_peer, to_peer, kind, body, created_at
                 FROM fleet_messages
                 WHERE from_peer = ?1 OR to_peer = ?1 OR to_peer = '*'
                 ORDER BY seq DESC
                 LIMIT ?2",
            )
            .map_err(|e| CliError::Usage(format!("fleet recent_messages prepare failed: {e}")))?;
        let rows = stmt
            .query_map(
                params![norm, i64::try_from(limit).unwrap_or(20)],
                row_to_message,
            )
            .map_err(|e| CliError::Usage(format!("fleet recent_messages query failed: {e}")))?;
        let mut msgs = Vec::new();
        for row in rows {
            msgs.push(row.map_err(|e| CliError::Usage(format!("fleet msg decode failed: {e}")))?);
        }
        msgs.reverse();
        Ok(msgs)
    }

    pub fn poll_messages(
        &self,
        subscriber_id: &str,
        is_director: bool,
        explicit_since: Option<i64>,
        mark_read: bool,
    ) -> Result<(Vec<FleetMessage>, i64), CliError> {
        let sub = sanitize_peer_id(subscriber_id)?;
        let since_seq = match explicit_since {
            Some(s) => s,
            None => self
                .conn
                .query_row(
                    "SELECT last_seq FROM fleet_cursors WHERE subscriber_id = ?1",
                    params![sub],
                    |row| row.get::<i64>(0),
                )
                .optional()
                .map_err(|e| CliError::Usage(format!("fleet cursor read failed: {e}")))?
                .unwrap_or(0),
        };

        let sql = if is_director || sub == "director" {
            "SELECT seq, from_peer, to_peer, kind, body, created_at
             FROM fleet_messages
             WHERE seq > ?1
               AND from_peer != ?2
               AND (to_peer = ?2 OR to_peer = 'director' OR to_peer = '*'
                    OR kind IN ('status', 'needs_user', 'done', 'spawn', 'killed'))
             ORDER BY seq ASC
             LIMIT 100"
        } else {
            "SELECT seq, from_peer, to_peer, kind, body, created_at
             FROM fleet_messages
             WHERE seq > ?1
               AND from_peer != ?2
               AND (to_peer = ?2 OR to_peer = '*')
             ORDER BY seq ASC
             LIMIT 100"
        };

        let mut stmt = self
            .conn
            .prepare(sql)
            .map_err(|e| CliError::Usage(format!("fleet poll prepare failed: {e}")))?;
        let rows = stmt
            .query_map(params![since_seq, sub], row_to_message)
            .map_err(|e| CliError::Usage(format!("fleet poll query failed: {e}")))?;
        let mut msgs = Vec::new();
        for row in rows {
            msgs.push(row.map_err(|e| CliError::Usage(format!("fleet msg decode failed: {e}")))?);
        }

        let new_cursor = msgs.last().map_or(since_seq, |m| m.seq);
        if mark_read && new_cursor > since_seq {
            let now = now_iso8601();
            self.conn
                .execute(
                    "INSERT INTO fleet_cursors (subscriber_id, last_seq, updated_at)
                     VALUES (?1, ?2, ?3)
                     ON CONFLICT(subscriber_id) DO UPDATE SET
                        last_seq = MAX(fleet_cursors.last_seq, excluded.last_seq),
                        updated_at = excluded.updated_at",
                    params![sub, new_cursor, now],
                )
                .map_err(|e| CliError::Usage(format!("fleet cursor update failed: {e}")))?;
        }
        Ok((msgs, new_cursor))
    }

    pub fn mark_killed(&self, peer_id: &str, reason: &str) -> Result<Option<FleetPeer>, CliError> {
        let norm = sanitize_peer_id(peer_id)?;
        let Some(existing) = self.get_peer(&norm)? else {
            return Ok(None);
        };
        let now = now_iso8601();
        self.conn
            .execute(
                "UPDATE fleet_peers SET status = 'killed', last_summary = ?2, updated_at = ?3 WHERE peer_id = ?1",
                params![norm, reason, now],
            )
            .map_err(|e| CliError::Usage(format!("fleet mark_killed failed: {e}")))?;
        let _ = self.post_message(&existing.director_id, &norm, "shutdown", reason);
        let _ = self.post_message(&norm, &existing.director_id, "killed", reason);
        self.get_peer(&norm)
    }
}

fn row_to_peer(row: &DbRow) -> DbResult<FleetPeer> {
    Ok(FleetPeer {
        peer_id: row.get(0)?,
        role: row.get(1)?,
        harness: row.get(2)?,
        model: row.get(3)?,
        effort: row.get(4)?,
        cwd: row.get(5)?,
        worktree: row.get(6)?,
        rex_session_id: row.get(7)?,
        rex_window_id: row.get(8)?,
        rex_block_id: row.get(9)?,
        director_id: row.get(10)?,
        status: row.get(11)?,
        last_summary: row.get(12)?,
        created_at: row.get(13)?,
        updated_at: row.get(14)?,
    })
}

fn row_to_message(row: &DbRow) -> DbResult<FleetMessage> {
    Ok(FleetMessage {
        seq: row.get(0)?,
        from_peer: row.get(1)?,
        to_peer: row.get(2)?,
        kind: row.get(3)?,
        body: row.get(4)?,
        created_at: row.get(5)?,
    })
}

pub fn sanitize_peer_id(raw: &str) -> Result<String, CliError> {
    let trimmed = raw.trim();
    if !trimmed.chars().any(|c| c.is_ascii_alphanumeric()) {
        return Err(CliError::Usage(format!("invalid peer identifier '{raw}'")));
    }
    let slug = sanitize_slug(trimmed);
    if slug.is_empty() {
        return Err(CliError::Usage(format!("invalid peer identifier '{raw}'")));
    }
    Ok(slug)
}

pub fn build_peer_launch_argv(
    harness: &str,
    model_arg: &str,
    effort: &str,
    peer_id: &str,
    prompt: &str,
) -> Vec<String> {
    match harness.trim().to_ascii_lowercase().as_str() {
        "pi" => {
            let mut argv = vec!["pi".to_string()];
            if !model_arg.is_empty() {
                argv.push("--model".to_string());
                argv.push(model_arg.to_string());
            }
            if !effort.is_empty() {
                argv.push("--thinking".to_string());
                argv.push(normalize_pi_thinking_level(effort).to_string());
            }
            argv.push("--name".to_string());
            argv.push(peer_id.to_string());
            if !prompt.trim().is_empty() {
                argv.push("--".to_string());
                argv.push(prompt.to_string());
            }
            argv
        }
        "claude" | "claude-code" | "claudecode" => {
            let mut argv = vec!["claude".to_string()];
            if !model_arg.is_empty() {
                argv.push("--model".to_string());
                argv.push(model_arg.to_string());
            }
            if !effort.is_empty() {
                argv.push("--effort".to_string());
                argv.push(effort.to_string());
            }
            if !prompt.trim().is_empty() {
                argv.push(prompt.to_string());
            }
            argv
        }
        "agy" | "antigravity" => {
            let mut argv = vec!["agy".to_string()];
            if !model_arg.is_empty() {
                argv.push("--model".to_string());
                argv.push(model_arg.to_string());
            }
            if !effort.is_empty() {
                argv.push("--effort".to_string());
                argv.push(effort.to_string());
            }
            if !prompt.trim().is_empty() {
                argv.push(prompt.to_string());
            }
            argv
        }
        "codex" => {
            let mut argv = vec!["codex".to_string()];
            if !model_arg.is_empty() {
                argv.push("-m".to_string());
                argv.push(model_arg.to_string());
            }
            if !effort.is_empty() {
                argv.push("-c".to_string());
                argv.push(format!("model_reasoning_effort={effort}"));
            }
            if !prompt.trim().is_empty() {
                argv.push(prompt.to_string());
            }
            argv
        }
        "grok" => {
            let mut argv = vec!["grok".to_string()];
            if !model_arg.is_empty() {
                argv.push("-m".to_string());
                argv.push(model_arg.to_string());
            }
            if !effort.is_empty() {
                argv.push("--effort".to_string());
                argv.push(effort.to_string());
            }
            if !prompt.trim().is_empty() {
                argv.push(prompt.to_string());
            }
            argv
        }
        "opencode" => {
            let mut argv = vec!["opencode".to_string()];
            if !model_arg.is_empty() {
                argv.push("-m".to_string());
                argv.push(model_arg.to_string());
            }
            argv
        }
        other => {
            let mut argv = vec![other.to_string()];
            if !prompt.trim().is_empty() {
                argv.push(prompt.to_string());
            }
            argv
        }
    }
}

fn find_binary_in_search_path(name: &str, path_var: &std::ffi::OsStr) -> Option<PathBuf> {
    for dir in env::split_paths(path_var) {
        let cand = dir.join(name);
        if !cand.is_file() {
            continue;
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let Ok(meta) = fs::metadata(&cand) else {
                continue;
            };
            if meta.permissions().mode() & 0o111 == 0 {
                continue;
            }
        }
        return Some(cand);
    }
    None
}

fn find_binary_in_path(name: &str) -> Option<PathBuf> {
    let path_var = env::var_os("PATH")?;
    find_binary_in_search_path(name, &path_var)
}

struct PeerWorktree {
    path: PathBuf,
    repo_root: PathBuf,
    branch: String,
    created: bool,
    created_branch: bool,
}

fn cleanup_peer_worktree(repo_root: &Path, wt_dir: &Path, branch_to_delete: Option<&str>) {
    let _ = Command::new("git")
        .args([
            "-C",
            &repo_root.to_string_lossy(),
            "worktree",
            "remove",
            "--force",
            &wt_dir.to_string_lossy(),
        ])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    if let Some(branch) = branch_to_delete {
        let _ = Command::new("git")
            .args(["-C", &repo_root.to_string_lossy(), "branch", "-D", branch])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
    let _ = Command::new("git")
        .args(["-C", &repo_root.to_string_lossy(), "worktree", "prune"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

fn ensure_peer_worktree(cwd: &Path, peer_id: &str) -> Result<PeerWorktree, CliError> {
    let top_out = Command::new("git")
        .args(["-C", &cwd.to_string_lossy(), "rev-parse", "--show-toplevel"])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .output()?;
    if !top_out.status.success() {
        return Err(CliError::Usage(format!(
            "--worktree requested, but '{}' is not inside a Git repository",
            cwd.display()
        )));
    }
    let repo_root = PathBuf::from(String::from_utf8_lossy(&top_out.stdout).trim());
    let repo_name = repo_root
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("repo");
    let parent = repo_root.parent().unwrap_or(&repo_root);
    let wt_dir = parent.join(format!("{repo_name}-{peer_id}"));
    let branch = format!("fleet/{peer_id}");
    if wt_dir.exists() {
        if wt_dir.join(".git").exists() {
            return Ok(PeerWorktree {
                path: wt_dir,
                repo_root,
                branch,
                created: false,
                created_branch: false,
            });
        }
        return Err(CliError::Usage(format!(
            "worktree path '{}' exists without a .git marker; remove or rename it before spawning '{peer_id}'",
            wt_dir.display()
        )));
    }
    let add_out = Command::new("git")
        .args([
            "-C",
            &repo_root.to_string_lossy(),
            "worktree",
            "add",
            "-b",
            &branch,
            &wt_dir.to_string_lossy(),
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()?;
    if !add_out.status.success() {
        // Fallback if branch already exists.
        let add_existing = Command::new("git")
            .args([
                "-C",
                &repo_root.to_string_lossy(),
                "worktree",
                "add",
                &wt_dir.to_string_lossy(),
                &branch,
            ])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .output()?;
        if !add_existing.status.success() {
            return Err(CliError::Usage(format!(
                "git worktree add failed: {}",
                String::from_utf8_lossy(&add_existing.stderr).trim()
            )));
        }
        return Ok(PeerWorktree {
            path: wt_dir,
            repo_root,
            branch,
            created: true,
            created_branch: false,
        });
    }
    Ok(PeerWorktree {
        path: wt_dir,
        repo_root,
        branch,
        created: true,
        created_branch: true,
    })
}

fn apply_fleet_route_recommendation(
    rec: &crate::model_routing::RouteRecommendation,
    desired_harness: &str,
    input: &SpawnPeerInput,
    chosen_model: &mut String,
    chosen_effort: &mut String,
) -> Result<(), CliError> {
    if let Some(ref cand) = rec.recommended {
        if let Some(opt) = cand
            .available_via
            .iter()
            .find(|o| o.cli.eq_ignore_ascii_case(desired_harness))
            .or_else(|| cand.available_via.first())
        {
            chosen_model.clone_from(&opt.model_arg);
        } else {
            chosen_model.clone_from(&cand.canonical_key);
        }
        if chosen_effort.trim().is_empty() {
            chosen_effort.clone_from(&cand.effort);
        }
        return Ok(());
    }
    if input.same_family || input.need_alt || rec.family_mode == "open-frontier-unavailable" {
        let constraint = if input.same_family {
            "--same-family"
        } else if input.need_alt {
            "--need-alt"
        } else {
            "auto_cheap_cap_per_1m"
        };
        let detail = rec
            .reasons
            .last()
            .cloned()
            .unwrap_or_else(|| "no eligible model available".to_string());
        return Err(CliError::Usage(format!(
            "fleet spawn refused to fail open under {constraint} ({}): {detail} (pass --model, --current-model, or adjust [model_routing].auto_cheap_cap_per_1m)",
            rec.family_mode
        )));
    }
    Ok(())
}

pub fn spawn_peer(
    home: &FireclickHome,
    config: &ResolvedConfig,
    input: &SpawnPeerInput,
) -> Result<SpawnPeerOutcome, CliError> {
    let store = FleetStore::open(home)?;
    let peer_id = sanitize_peer_id(&input.name)?;

    let desired_harness = match input.harness.trim().to_ascii_lowercase().as_str() {
        "" | "auto" => {
            if find_binary_in_path("pi").is_some() {
                "pi".to_string()
            } else if find_binary_in_path("claude").is_some() {
                "claude".to_string()
            } else if find_binary_in_path("codex").is_some() {
                "codex".to_string()
            } else {
                "pi".to_string()
            }
        }
        other => other.to_string(),
    };

    // Route dynamically using System-1 prompt signals + live Pareto bands whenever model isn't pinned.
    let mut chosen_model = input.model.clone().unwrap_or_default();
    let mut chosen_effort = input.effort.clone().unwrap_or_default();
    let mut routed_band: Option<String> = None;
    let mut routed_family_mode: Option<String> = None;

    if chosen_model.trim().is_empty() {
        let engine = resolve_decision_engine_from_config(config, home, false, None, None);
        let prompt_signals = if input.prompt.trim().is_empty() {
            None
        } else {
            classify_prompt_for_routing(&input.prompt, &*engine).ok()
        };
        if let Ok((cache, cache_hit, stale_fallback)) =
            load_or_refresh_model_bands(config, home, false)
        {
            let explicit_role = !input.role.trim().is_empty() && input.role != "orchestrator";
            let parsed_role = RoutingRole::parse(&input.role).unwrap_or(RoutingRole::Director);
            let provider_health = load_provider_health(home);
            let rec = recommend_route_with_context(
                &cache,
                &config.model_routing,
                &RouteRequest {
                    role: parsed_role,
                    explicit_role,
                    task: None,
                    current_model: input.current_model.clone(),
                    stuck_attempts: 0,
                    need_alt: input.need_alt,
                    same_family: input.same_family,
                    any_family: false,
                    cli_filter: Some(desired_harness.clone()),
                    provider_filter: None,
                    prompt_signals,
                },
                RouteContext {
                    health: Some(&provider_health),
                    active_harness: Some(desired_harness.as_str()),
                    cache_hit,
                    stale_fallback,
                    now_epoch_s: jiff::Timestamp::now().as_second(),
                    catalog_pool: false,
                    require_tools: true,
                },
            );
            routed_band = Some(rec.target_band.as_str().to_string());
            routed_family_mode = Some(rec.family_mode.clone());
            apply_fleet_route_recommendation(
                &rec,
                &desired_harness,
                input,
                &mut chosen_model,
                &mut chosen_effort,
            )?;
        }
    }

    let created_wt = if input.worktree && !input.dry_run {
        Some(ensure_peer_worktree(&input.cwd, &peer_id)?)
    } else {
        None
    };
    let (effective_cwd, worktree_str) = if let Some(ref wt) = created_wt {
        (wt.path.clone(), wt.path.display().to_string())
    } else {
        (input.cwd.clone(), String::new())
    };

    let launch_argv = build_peer_launch_argv(
        &desired_harness,
        &chosen_model,
        &chosen_effort,
        &peer_id,
        &input.prompt,
    );

    let mut rex_window_id = String::new();
    let mut rex_block_id = String::new();
    let mut launched_via = "dry-run".to_string();
    let mut rex_warning: Option<String> = None;
    let role_value = if input.role.trim().is_empty() {
        "orchestrator".to_string()
    } else {
        input.role.clone()
    };

    // Register peer in SQLite BEFORE launching Rex so failures before launch roll back cleanly
    // and an already-running Rex agent's worktree is never deleted out from under it.
    let mut peer = match store.register_peer(&RegisterPeerInput {
        peer_id: peer_id.clone(),
        role: role_value.clone(),
        harness: desired_harness.clone(),
        model: chosen_model.clone(),
        effort: chosen_effort.clone(),
        cwd: effective_cwd.display().to_string(),
        worktree: worktree_str.clone(),
        rex_session_id: String::new(),
        rex_window_id: String::new(),
        rex_block_id: String::new(),
        director_id: input.director_id.clone(),
        status: "starting".to_string(),
        last_summary: "Spawning peer".to_string(),
    }) {
        Ok(p) => p,
        Err(err) => {
            if let Some(ref wt) = created_wt
                && wt.created
            {
                let branch_del = wt.created_branch.then_some(wt.branch.as_str());
                cleanup_peer_worktree(&wt.repo_root, &wt.path, branch_del);
            }
            return Err(err);
        }
    };

    if !input.dry_run
        && !input.no_rex
        && let Some(rex_bin) = find_binary_in_path("rex")
    {
        let mut rex_args: Vec<String> = Vec::new();
        if let Some(ref dir) = input.split {
            rex_args.push("split".to_string());
            if let Ok(cur_block) = env::var("REX_BLOCK")
                && !cur_block.trim().is_empty()
            {
                rex_args.push("-b".to_string());
                rex_args.push(cur_block);
            }
            rex_args.push(format!("--split={dir}"));
            rex_args.push("--label".to_string());
            rex_args.push(peer_id.clone());
        } else {
            rex_args.push("window".to_string());
            rex_args.push("new".to_string());
            rex_args.push(peer_id.clone());
        }
        rex_args.push("-c".to_string());
        rex_args.push(effective_cwd.display().to_string());
        rex_args.push(format!("--focus={}", input.focus));
        rex_args.push("--env".to_string());
        rex_args.push(format!("FIRECLICK_PEER_ID={peer_id}"));
        rex_args.push("--env".to_string());
        rex_args.push(format!("FIRECLICK_DIRECTOR_ID={}", input.director_id));
        rex_args.push("--env".to_string());
        rex_args.push(format!("FIRECLICK_PEER_ROLE={}", input.role));
        rex_args.push("--json".to_string());
        rex_args.push("--".to_string());
        rex_args.extend(launch_argv.iter().cloned());

        match Command::new(&rex_bin)
            .args(&rex_args)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .output()
        {
            Ok(out) if out.status.success() => {
                let txt = String::from_utf8_lossy(&out.stdout);
                if let Ok(val) = serde_json::from_str::<Value>(txt.trim()) {
                    rex_window_id = val
                        .get("window_id")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    rex_block_id = val
                        .get("block_ids")
                        .and_then(Value::as_array)
                        .and_then(|arr| arr.first())
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                }
                launched_via = if input.split.is_some() {
                    "rex-split".to_string()
                } else {
                    "rex-window".to_string()
                };
            }
            Ok(out) => {
                let _ = store.mark_killed(&peer_id, "rex launch failed");
                if let Some(ref wt) = created_wt
                    && wt.created
                {
                    let branch_del = wt.created_branch.then_some(wt.branch.as_str());
                    cleanup_peer_worktree(&wt.repo_root, &wt.path, branch_del);
                }
                return Err(CliError::Usage(format!(
                    "rex spawn returned status {:?}: {}",
                    out.status.code(),
                    String::from_utf8_lossy(&out.stderr).trim()
                )));
            }
            Err(e) => {
                let _ = store.mark_killed(&peer_id, "rex execution failed");
                if let Some(ref wt) = created_wt
                    && wt.created
                {
                    let branch_del = wt.created_branch.then_some(wt.branch.as_str());
                    cleanup_peer_worktree(&wt.repo_root, &wt.path, branch_del);
                }
                return Err(CliError::Usage(format!("failed to execute rex: {e}")));
            }
        }
    } else if !input.dry_run {
        launched_via = "registered-only".to_string();
    }

    let final_status = if launched_via.starts_with("rex-") {
        "working".to_string()
    } else {
        "starting".to_string()
    };
    let final_summary = format!("Spawned via {launched_via}");
    match store.register_peer(&RegisterPeerInput {
        peer_id: peer_id.clone(),
        role: role_value,
        harness: desired_harness,
        model: chosen_model,
        effort: chosen_effort,
        cwd: effective_cwd.display().to_string(),
        worktree: worktree_str,
        rex_session_id: String::new(),
        rex_window_id: rex_window_id.clone(),
        rex_block_id: rex_block_id.clone(),
        director_id: input.director_id.clone(),
        status: final_status.clone(),
        last_summary: final_summary.clone(),
    }) {
        Ok(updated) => peer = updated,
        Err(err) => {
            // Never delete a running agent's worktree after Rex has already started.
            peer.rex_window_id = rex_window_id;
            peer.rex_block_id = rex_block_id;
            peer.status = final_status;
            peer.last_summary = final_summary;
            rex_warning = Some(format!(
                "peer launched via {launched_via}, but post-launch registry update failed: {err}"
            ));
        }
    }

    let msg = store.post_message(&input.director_id, &peer_id, "assign", &input.prompt)?;
    let _ = store.post_message(
        &peer_id,
        &input.director_id,
        "spawn",
        &format!(
            "Spawned {} ({}, model={}, effort={}) via {}",
            peer.peer_id, peer.harness, peer.model, peer.effort, launched_via
        ),
    );

    Ok(SpawnPeerOutcome {
        peer,
        routed_band,
        routed_family_mode,
        launch_argv,
        launched_via,
        rex_warning,
        assign_seq: msg.seq,
    })
}

pub fn send_to_peer(
    home: &FireclickHome,
    from_peer: &str,
    to_peer: &str,
    kind: &str,
    body: &str,
    force_pty: bool,
) -> Result<(FleetMessage, String), CliError> {
    let store = FleetStore::open(home)?;
    let msg = store.post_message(from_peer, to_peer, kind, body)?;
    let mut delivery = "fleet-bus".to_string();

    if let Some(peer) = store.get_peer(to_peer)? {
        let should_use_pty = force_pty || peer.harness != "pi";
        if should_use_pty
            && !peer.rex_block_id.is_empty()
            && let Some(rex_bin) = find_binary_in_path("rex")
        {
            let s1 = Command::new(&rex_bin)
                .args(["send", "-b", &peer.rex_block_id, body])
                .status();
            let s2 = Command::new(&rex_bin)
                .args(["send-key", "-b", &peer.rex_block_id, "enter"])
                .status();
            if s1.is_ok_and(|s| s.success()) && s2.is_ok_and(|s| s.success()) {
                delivery = "fleet-bus+rex-pty".to_string();
            }
        }
    }
    Ok((msg, delivery))
}

pub fn capture_rex_block(block_id: &str, max_lines: usize) -> Option<String> {
    if block_id.trim().is_empty() {
        return None;
    }
    let rex_bin = find_binary_in_path("rex")?;
    let out = Command::new(&rex_bin)
        .args(["capture", "-b", block_id, "--trim", "--unwrap"])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let lines: Vec<&str> = text.lines().collect();
    let start = lines.len().saturating_sub(max_lines);
    Some(lines[start..].join("\n"))
}

pub fn kill_peer(
    home: &FireclickHome,
    peer_id: &str,
    reason: &str,
    remove_worktree: bool,
) -> Result<Value, CliError> {
    let store = FleetStore::open(home)?;
    let existing = store.get_peer(peer_id)?;
    let mut rex_closed = false;
    let mut worktree_removed = false;
    let mut branch_removed = false;
    let mut branch_warning: Option<String> = None;

    if let Some(ref peer) = existing {
        let _ = store.mark_killed(&peer.peer_id, reason)?;
        if !peer.rex_block_id.is_empty()
            && let Some(rex_bin) = find_binary_in_path("rex")
        {
            let _ = Command::new(&rex_bin)
                .args(["send-key", "-b", &peer.rex_block_id, "ctrl+c"])
                .status();
            if let Ok(st) = Command::new(&rex_bin)
                .args(["block", "close", &peer.rex_block_id])
                .status()
            {
                rex_closed = st.success();
            }
        }
        if remove_worktree && !peer.worktree.is_empty() {
            let wt_path = Path::new(&peer.worktree);
            if wt_path.is_dir() {
                let common_git_dir = Command::new("git")
                    .args([
                        "-C",
                        &peer.worktree,
                        "rev-parse",
                        "--path-format=absolute",
                        "--git-common-dir",
                    ])
                    .stdout(Stdio::piped())
                    .stderr(Stdio::null())
                    .output()
                    .ok()
                    .filter(|o| o.status.success())
                    .map(|o| PathBuf::from(String::from_utf8_lossy(&o.stdout).trim()));
                let st = if let Some(ref gd) = common_git_dir {
                    Command::new("git")
                        .arg("--git-dir")
                        .arg(gd)
                        .args(["worktree", "remove", "--force", &peer.worktree])
                        .status()
                } else {
                    Command::new("git")
                        .args(["worktree", "remove", "--force", &peer.worktree])
                        .status()
                };
                if st.is_ok_and(|s| s.success()) {
                    worktree_removed = true;
                }
                if let Some(ref gd) = common_git_dir {
                    let _ = Command::new("git")
                        .arg("--git-dir")
                        .arg(gd)
                        .args(["worktree", "prune"])
                        .status();
                    let fleet_branch = format!("fleet/{}", peer.peer_id);
                    match Command::new("git")
                        .arg("--git-dir")
                        .arg(gd)
                        .args(["branch", "-d", &fleet_branch])
                        .output()
                    {
                        Ok(bout) if bout.status.success() => {
                            branch_removed = true;
                        }
                        Ok(bout) => {
                            let stderr = String::from_utf8_lossy(&bout.stderr).trim().to_string();
                            if !stderr.is_empty() && !stderr.contains("not found") {
                                branch_warning = Some(format!(
                                    "kept branch '{fleet_branch}' because safe delete (`git branch -d`) refused: {stderr}"
                                ));
                            }
                        }
                        Err(err) => {
                            branch_warning = Some(format!(
                                "could not run `git branch -d {fleet_branch}`: {err}"
                            ));
                        }
                    }
                }
            }
        }
    }

    Ok(json!({
        "peer_id": peer_id,
        "found": existing.is_some(),
        "status": "killed",
        "rex_closed": rex_closed,
        "worktree_removed": worktree_removed,
        "branch_removed": branch_removed,
        "branch_warning": branch_warning,
    }))
}

pub fn format_fleet_list_human(peers: &[FleetPeer]) -> String {
    if peers.is_empty() {
        return "No active fleet peers registered (start one via `fireclick fleet spawn --name <name> --prompt \"<goal>\"`).\n".to_string();
    }
    let mut out = String::new();
    out.push_str(&format!(
        "{:<18} {:<12} {:<8} {:<24} {:<8} {:<12} {}\n",
        "PEER", "STATUS", "HARNESS", "MODEL", "EFFORT", "REX_BLOCK", "SUMMARY"
    ));
    out.push_str(&"-".repeat(108));
    out.push('\n');
    for p in peers {
        let mut model = p.model.clone();
        if model.chars().count() > 23 {
            model = model.chars().take(22).collect::<String>() + "…";
        }
        let mut block = p.rex_block_id.clone();
        if block.chars().count() > 11 {
            block = block.chars().take(11).collect::<String>();
        }
        let mut summary = p.last_summary.replace('\n', " ");
        if summary.chars().count() > 48 {
            summary = summary.chars().take(47).collect::<String>() + "…";
        }
        out.push_str(&format!(
            "{:<18} {:<12} {:<8} {:<24} {:<8} {:<12} {}\n",
            p.peer_id,
            p.status,
            p.harness,
            if model.is_empty() { "-" } else { &model },
            if p.effort.is_empty() { "-" } else { &p.effort },
            if block.is_empty() { "-" } else { &block },
            summary
        ));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn fleet_store_lifecycle_director_subscription_and_peer_inbox_cursors() {
        let tmp = TempDir::new().expect("tempdir");
        let home = FireclickHome::from_path(tmp.path());
        let store = FleetStore::open(&home).expect("open fleet");

        let dir = store
            .register_peer(&RegisterPeerInput {
                peer_id: "director".to_string(),
                role: "director".to_string(),
                harness: "pi".to_string(),
                model: "google/gemini-4-neon".to_string(),
                effort: "high".to_string(),
                cwd: "/tmp/repo".to_string(),
                worktree: String::new(),
                rex_session_id: String::new(),
                rex_window_id: "win-1".to_string(),
                rex_block_id: "blk-dir".to_string(),
                director_id: "director".to_string(),
                status: "idle".to_string(),
                last_summary: "Ready".to_string(),
            })
            .expect("register director");
        assert_eq!(dir.peer_id, "director");

        let orch = store
            .register_peer(&RegisterPeerInput {
                peer_id: "auth-refactor".to_string(),
                role: "orchestrator".to_string(),
                harness: "pi".to_string(),
                model: "google/gemini-helium".to_string(),
                effort: "xhigh".to_string(),
                cwd: "/tmp/repo-auth".to_string(),
                worktree: "/tmp/repo-auth".to_string(),
                rex_session_id: String::new(),
                rex_window_id: "win-2".to_string(),
                rex_block_id: "blk-auth".to_string(),
                director_id: "director".to_string(),
                status: "working".to_string(),
                last_summary: "Starting auth refactor".to_string(),
            })
            .expect("register peer");
        assert_eq!(orch.peer_id, "auth-refactor");

        // Director assigns work -> peer receives it on poll; director does NOT echo its own message.
        let _ = store
            .post_message(
                "director",
                "auth-refactor",
                "steer",
                "Rebase onto master first",
            )
            .expect("post steer");

        let (peer_msgs, cursor1) = store
            .poll_messages("auth-refactor", false, None, true)
            .expect("peer poll");
        assert_eq!(peer_msgs.len(), 1);
        assert_eq!(peer_msgs[0].kind, "steer");
        assert!(cursor1 >= 1);

        // Second poll with mark_read returns empty.
        let (peer_msgs2, _) = store
            .poll_messages("auth-refactor", false, None, true)
            .expect("peer poll 2");
        assert!(peer_msgs2.is_empty());

        // Peer reports waiting_user -> Director subscription sees it automatically!
        let (updated_peer, _) = store
            .report_status(
                "auth-refactor",
                "waiting_user",
                "Needs you: choose JWT vs opaque session tokens",
                true,
                None,
                None,
            )
            .expect("report status");
        assert_eq!(updated_peer.status, "waiting_user");

        let (dir_msgs, _) = store
            .poll_messages("director", true, None, true)
            .expect("director poll");
        assert_eq!(dir_msgs.len(), 1);
        assert_eq!(dir_msgs[0].from_peer, "auth-refactor");
        assert_eq!(dir_msgs[0].kind, "needs_user");

        // Killing marks peer killed and notifies peer inbox with shutdown.
        let killed = store
            .mark_killed("auth-refactor", "Task complete")
            .expect("mark killed")
            .expect("peer exists");
        assert_eq!(killed.status, "killed");
        let (shutdown_msgs, _) = store
            .poll_messages("auth-refactor", false, None, true)
            .expect("shutdown poll");
        assert!(shutdown_msgs.iter().any(|m| m.kind == "shutdown"));

        // Default list excludes killed peers; include_killed returns both.
        assert_eq!(store.list_peers(false).expect("list active").len(), 1);
        assert_eq!(store.list_peers(true).expect("list all").len(), 2);
    }

    #[test]
    fn builds_clean_launch_argv_across_harnesses() {
        let pi_argv = build_peer_launch_argv(
            "pi",
            "google/gemini-helium",
            "max",
            "auth-refactor",
            "Refactor auth",
        );
        assert_eq!(
            pi_argv,
            vec![
                "pi",
                "--model",
                "google/gemini-helium",
                "--thinking",
                "max",
                "--name",
                "auth-refactor",
                "--",
                "Refactor auth"
            ]
        );
        let codex_argv =
            build_peer_launch_argv("codex", "gpt-6.3-astra", "max", "sec-audit", "Audit OAuth");
        assert_eq!(
            codex_argv,
            vec![
                "codex",
                "-m",
                "gpt-6.3-astra",
                "-c",
                "model_reasoning_effort=max",
                "Audit OAuth"
            ]
        );
        let claude_alias =
            build_peer_launch_argv("claude-code", "claude-sonnet-5-6", "high", "p1", "Review");
        assert_eq!(
            claude_alias,
            vec![
                "claude",
                "--model",
                "claude-sonnet-5-6",
                "--effort",
                "high",
                "Review"
            ]
        );
        let agy_alias =
            build_peer_launch_argv("antigravity", "gemini-4-neon", "medium", "p2", "Analyze");
        assert_eq!(
            agy_alias,
            vec![
                "agy",
                "--model",
                "gemini-4-neon",
                "--effort",
                "medium",
                "Analyze"
            ]
        );
    }

    #[cfg(unix)]
    #[test]
    fn find_binary_in_path_skips_non_executable_files() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::TempDir::new().expect("tempdir");
        let bin_dir = tmp.path().join("bin");
        fs::create_dir_all(&bin_dir).expect("mkdir");
        let non_exec = bin_dir.join("fc-dummy-tool");
        fs::write(&non_exec, "#!/bin/sh\necho hi\n").expect("write");
        fs::set_permissions(&non_exec, fs::Permissions::from_mode(0o644)).expect("chmod 644");

        let missed = find_binary_in_search_path("fc-dummy-tool", bin_dir.as_os_str());
        fs::set_permissions(&non_exec, fs::Permissions::from_mode(0o755)).expect("chmod 755");
        let found = find_binary_in_search_path("fc-dummy-tool", bin_dir.as_os_str());
        assert!(missed.is_none(), "non-executable file must be skipped");
        assert_eq!(found, Some(non_exec));
    }

    #[test]
    fn spawn_peer_fails_closed_when_open_frontier_cap_rejects_all_candidates() {
        let now_s = jiff::Timestamp::now().as_second();
        let cfg = fc_core::config::ModelRoutingConfig {
            auto_cheap_cap_per_1m: 0.0,
            ..fc_core::config::ModelRoutingConfig::default()
        };
        let cache = crate::model_routing::ModelBandsCache {
            schema_version: crate::model_routing::MODEL_BANDS_CACHE_SCHEMA_VERSION,
            fetched_at_epoch_s: now_s,
            cache_ttl_secs: 14_400,
            config_fingerprint: "test".to_string(),
            sources_status: std::collections::BTreeMap::new(),
            detected_clis: vec![crate::model_routing::DetectedCli {
                name: "pi".to_string(),
                binary_path: "/usr/local/bin/pi".to_string(),
                binary_mtime_secs: 1_000,
                allowed: true,
                discovery_source: "test".to_string(),
                models: vec![crate::model_routing::CliModelAccess {
                    cli: "pi".to_string(),
                    cli_model_id: "openrouter/anthropic/claude-sonnet-5.6".to_string(),
                    canonical_key: "claude-sonnet-5-6".to_string(),
                    supported_efforts: vec!["high".to_string()],
                    provider_prefix: Some("openrouter".to_string()),
                }],
            }],
            variants: vec![crate::model_routing::CatalogModelVariant {
                canonical_key: "claude-sonnet-5-6".to_string(),
                display_name: "Claude Sonnet 5.6".to_string(),
                family: "anthropic".to_string(),
                effort: "high".to_string(),
                scores: crate::model_routing::AxisScores {
                    coding: Some(88.0),
                    general: Some(88.0),
                    autonomy: Some(86.0),
                    writing: Some(86.0),
                },
                speed_tok_s: Some(120.0),
                input_per_1m: Some(3.0),
                output_per_1m: Some(15.0),
                cache_read_per_1m: Some(0.3),
                cache_write_per_1m: None,
                effective_cost_per_1m: Some(2.5),
                context_length: Some(200_000),
                created_epoch_s: Some(now_s - 86_400),
                supported_efforts: vec!["high".to_string()],
                sources: vec!["openrouter".to_string()],
                openrouter_id: Some("anthropic/claude-sonnet-5.6".to_string()),
                supports_tools: Some(true),
            }],
        };
        let rec = recommend_route_with_context(
            &cache,
            &cfg,
            &RouteRequest {
                role: RoutingRole::Executor,
                explicit_role: true,
                cli_filter: Some("pi".to_string()),
                ..RouteRequest::default()
            },
            RouteContext {
                active_harness: Some("pi"),
                cache_hit: true,
                now_epoch_s: now_s,
                require_tools: true,
                ..RouteContext::default()
            },
        );
        assert_eq!(rec.family_mode, "open-frontier-unavailable");
        assert!(rec.recommended.is_none());

        let input = SpawnPeerInput {
            name: "paid-leak-check".to_string(),
            prompt: "Implement parser".to_string(),
            role: "executor".to_string(),
            harness: "pi".to_string(),
            model: None,
            effort: None,
            cwd: PathBuf::from("/tmp/repo"),
            worktree: false,
            split: None,
            focus: false,
            director_id: "director".to_string(),
            current_model: None,
            need_alt: false,
            same_family: false,
            dry_run: true,
            no_rex: true,
        };
        let mut chosen_model = String::new();
        let mut chosen_effort = String::new();
        let err = apply_fleet_route_recommendation(
            &rec,
            "pi",
            &input,
            &mut chosen_model,
            &mut chosen_effort,
        )
        .expect_err("R3-M1: fleet spawn must fail closed on open-frontier-unavailable");
        assert!(
            err.to_string().contains("open-frontier-unavailable"),
            "unexpected error: {err}"
        );
        assert!(chosen_model.is_empty());
    }

    #[test]
    fn sanitize_peer_id_rejects_empty_and_punctuation_only_inputs() {
        for bad in ["", "   ", "---", "!!!", "@#$%"] {
            assert!(
                sanitize_peer_id(bad).is_err(),
                "expected Err for invalid peer id '{bad}'"
            );
        }
        assert_eq!(
            sanitize_peer_id("Auth Refactor 2").expect("valid"),
            "auth-refactor-2"
        );
    }

    #[test]
    fn kill_peer_preserves_unmerged_branch_and_deletes_merged_branch() {
        let tmp = tempfile::TempDir::new().expect("tempdir");
        let fc_home = FireclickHome::from_path(tmp.path().join("fc-home"));
        let repo = tmp.path().join("repo");
        fs::create_dir_all(&repo).expect("mkdir repo");

        let run_git = |cwd: &Path, args: &[&str]| {
            let st = Command::new("git")
                .arg("-C")
                .arg(cwd)
                .args(args)
                .env("GIT_AUTHOR_NAME", "Test")
                .env("GIT_AUTHOR_EMAIL", "test@example.com")
                .env("GIT_COMMITTER_NAME", "Test")
                .env("GIT_COMMITTER_EMAIL", "test@example.com")
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .expect("git command");
            assert!(st.success(), "git {args:?} failed in {}", cwd.display());
        };

        run_git(&repo, &["init", "-b", "master"]);
        fs::write(repo.join("README.md"), "base\n").expect("write readme");
        run_git(&repo, &["add", "README.md"]);
        run_git(&repo, &["commit", "-m", "initial"]);

        let store = FleetStore::open(&fc_home).expect("open store");

        // Case 1: unmerged commit must be preserved with a branch_warning.
        let unmerged_wt = ensure_peer_worktree(&repo, "unmerged-peer").expect("create wt");
        fs::write(unmerged_wt.path.join("work.txt"), "important\n").expect("write work");
        run_git(&unmerged_wt.path, &["add", "work.txt"]);
        run_git(&unmerged_wt.path, &["commit", "-m", "unmerged work"]);
        store
            .register_peer(&RegisterPeerInput {
                peer_id: "unmerged-peer".to_string(),
                role: "worker".to_string(),
                harness: "pi".to_string(),
                model: String::new(),
                effort: String::new(),
                cwd: unmerged_wt.path.display().to_string(),
                worktree: unmerged_wt.path.display().to_string(),
                rex_session_id: String::new(),
                rex_window_id: String::new(),
                rex_block_id: String::new(),
                director_id: "director".to_string(),
                status: "working".to_string(),
                last_summary: "working".to_string(),
            })
            .expect("register unmerged peer");

        let res_unmerged =
            kill_peer(&fc_home, "unmerged-peer", "done", true).expect("kill unmerged peer");
        assert_eq!(res_unmerged["worktree_removed"], true);
        assert_eq!(res_unmerged["branch_removed"], false);
        assert!(
            res_unmerged["branch_warning"]
                .as_str()
                .is_some_and(|w| w.contains("fleet/unmerged-peer")),
            "expected branch_warning, got: {res_unmerged}"
        );
        let branch_exists = Command::new("git")
            .args([
                "-C",
                &repo.to_string_lossy(),
                "rev-parse",
                "--verify",
                "fleet/unmerged-peer",
            ])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .expect("rev-parse")
            .success();
        assert!(branch_exists, "unmerged branch must remain intact");

        // Case 2: merged branch is safely deleted cleanly with no warning.
        let merged_wt = ensure_peer_worktree(&repo, "merged-peer").expect("create merged wt");
        store
            .register_peer(&RegisterPeerInput {
                peer_id: "merged-peer".to_string(),
                role: "worker".to_string(),
                harness: "pi".to_string(),
                model: String::new(),
                effort: String::new(),
                cwd: merged_wt.path.display().to_string(),
                worktree: merged_wt.path.display().to_string(),
                rex_session_id: String::new(),
                rex_window_id: String::new(),
                rex_block_id: String::new(),
                director_id: "director".to_string(),
                status: "working".to_string(),
                last_summary: "working".to_string(),
            })
            .expect("register merged peer");

        let res_merged =
            kill_peer(&fc_home, "merged-peer", "done", true).expect("kill merged peer");
        assert_eq!(res_merged["worktree_removed"], true);
        assert_eq!(res_merged["branch_removed"], true);
        assert!(res_merged["branch_warning"].is_null());
    }
}
