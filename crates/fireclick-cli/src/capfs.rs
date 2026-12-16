use std::fs;
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use serde_json::json;

use crate::code_mode::CODE_MODE_CORE_DTS;
use crate::runtime::{AppRuntime, CliError};

struct CapFsToolSpec {
    rel_path: &'static str,
    mcp_tool: &'static str,
    summary: &'static str,
    usage_example: &'static str,
}

const CAPFS_TOOLS: &[CapFsToolSpec] = &[
    CapFsToolSpec {
        rel_path: "tools/status",
        mcp_tool: "fc_status",
        summary: "Return project frontier (Needs you, Horizon, Stale, In progress, Ready, Blocked), drifted anchors, and active leases.",
        usage_example: "tools/status '{}'  # or tools/status '{\"task_id\":\"task-a\"}'",
    },
    CapFsToolSpec {
        rel_path: "tools/batch",
        mcp_tool: "fc_batch",
        summary: "Apply atomic multi-record L1/Decision/Task updates (entries -> supersedes -> decisions -> tasks -> transitions).",
        usage_example: "tools/batch '{\"entries\":[{\"kind\":\"fact\",\"title\":\"...\",\"body\":\"...\"}],\"tasks\":[...]}'",
    },
    CapFsToolSpec {
        rel_path: "tools/code",
        mcp_tool: "fc_code",
        summary: "Execute TypeScript/JS against the in-process `as` SDK inside an atomic SQLite SAVEPOINT.",
        usage_example: "tools/code '{\"code\":\"const s = fc.status(); return s.ready;\"}'",
    },
    CapFsToolSpec {
        rel_path: "tools/kb/brief",
        mcp_tool: "fc_kb_brief",
        summary: "Render a token-budgeted L0/L1 knowledge brief scoped to prompt, files, or role (director|worker|critic).",
        usage_example: "tools/kb/brief '{\"query\":\"auth\",\"role\":\"worker\"}'",
    },
    CapFsToolSpec {
        rel_path: "tools/kb/query",
        mcp_tool: "fc_kb_query",
        summary: "Hybrid FTS5 + embedding + cross-encoder search over active L1 facts, decisions, and rules.",
        usage_example: "tools/kb/query '{\"query\":\"wire framing\",\"limit\":5}'",
    },
    CapFsToolSpec {
        rel_path: "tools/kb/record",
        mcp_tool: "fc_kb_record",
        summary: "Record a durable L1 fact, decision, or rule with file/symbol anchors.",
        usage_example: "tools/kb/record '{\"kind\":\"fact\",\"title\":\"...\",\"body\":\"...\",\"anchors\":[\"file:src/app.ts\"]}'",
    },
    CapFsToolSpec {
        rel_path: "tools/kb/supersede",
        mcp_tool: "fc_kb_supersede",
        summary: "Supersede an outdated L1 entry and propagate transitive Uses staleness.",
        usage_example: "tools/kb/supersede '{\"id\":\"fact-old\",\"title\":\"...\",\"body\":\"...\"}'",
    },
    CapFsToolSpec {
        rel_path: "tools/kb/check",
        mcp_tool: "fc_kb_check",
        summary: "Check anchored L1 entries against Git HEAD and propagate task staleness.",
        usage_example: "tools/kb/check '{\"fix\":true}'",
    },
    CapFsToolSpec {
        rel_path: "tools/decisions/decide",
        mcp_tool: "fc_decide",
        summary: "Open a root/contingent human decision, record a Horizon pre-answer, answer, or list decisions.",
        usage_example: "tools/decisions/decide '{\"action\":\"open\",\"id\":\"dec-1\",\"title\":\"...\",\"recommended\":\"...\"}'",
    },
    CapFsToolSpec {
        rel_path: "tools/tasks/upsert",
        mcp_tool: "fc_task_upsert",
        summary: "Create or non-clobberingly update a dependency-gated task (`requires` and `uses` links).",
        usage_example: "tools/tasks/upsert '{\"id\":\"task-1\",\"title\":\"...\",\"done_when\":\"npm test\",\"uses\":[\"fact-1\"]}'",
    },
    CapFsToolSpec {
        rel_path: "tools/tasks/transition",
        mcp_tool: "fc_task_transition",
        summary: "Transition task state (start, block, recheck, done, cancel) enforcing blocker, staleness, and verification gates.",
        usage_example: "tools/tasks/transition '{\"id\":\"task-1\",\"status\":\"done\",\"verified_by\":\"npm test\"}'",
    },
    CapFsToolSpec {
        rel_path: "tools/tasks/claim",
        mcp_tool: "fc_task_claim",
        summary: "Soft-claim file globs on a task (and acquire an SQLite subtree lease when lease_ttl_secs is passed).",
        usage_example: "tools/tasks/claim '{\"id\":\"task-1\",\"paths\":[\"src/billing/**\"],\"lease_ttl_secs\":1800}'",
    },
    CapFsToolSpec {
        rel_path: "tools/sessions/search",
        mcp_tool: "fc_sessions_search",
        summary: "Search redacted L2 transcripts or structured failure/resolution episodes (`episodes_only: true`).",
        usage_example: "tools/sessions/search '{\"episodes_only\":true,\"unresolved_only\":true}'",
    },
    CapFsToolSpec {
        rel_path: "tools/sessions/read",
        mcp_tool: "fc_sessions_read",
        summary: "Read redacted turn contents from an archived L2 session.",
        usage_example: "tools/sessions/read '{\"session_id\":\"sess-1\",\"from_turn\":0,\"to_turn\":5}'",
    },
];

pub fn default_capfs_dir(runtime: &AppRuntime) -> PathBuf {
    runtime.config.workspace.store_dir.join("capfs")
}

/// Materializes a user-space `mcpfs`-style capability directory (`tools/*` `--help` executables,
/// `resources/{api.d.ts, frontier.json}`, and `skills/*/SKILL.md`) requiring zero kernel FUSE extensions.
pub fn materialize_capfs(
    runtime: &AppRuntime,
    explicit_dir: Option<&Path>,
) -> Result<PathBuf, CliError> {
    let root = explicit_dir.map_or_else(|| default_capfs_dir(runtime), Path::to_path_buf);
    fs::create_dir_all(root.join("resources"))?;
    fs::create_dir_all(root.join("skills"))?;

    let bin_exe = std::env::current_exe()
        .ok()
        .map(|p| p.to_string_lossy().to_string())
        .unwrap_or_else(|| "fireclick".to_string());
    let ws_root = runtime
        .config
        .workspace
        .workspace_root
        .to_string_lossy()
        .to_string();

    for spec in CAPFS_TOOLS {
        let script_path = root.join(spec.rel_path);
        if let Some(parent) = script_path.parent() {
            fs::create_dir_all(parent)?;
        }
        let script = format!(
            "#!/bin/sh\n\
             set -eu\n\
             if [ \"${{1:-}}\" = \"--help\" ] || [ \"${{1:-}}\" = \"-h\" ]; then\n\
               cat <<'AS_HELP_EOF'\n\
             {rel} ({mcp})\n\
             {summary}\n\n\
             Usage:\n\
               {example}\n\
               echo '{{...}}' | {rel}\n\
             AS_HELP_EOF\n\
               exit 0\n\
             fi\n\
             BIN=\"${{FIRECLICK_BIN:-{bin}}}\"\n\
             if [ \"$#\" -ge 1 ]; then\n\
               exec \"$BIN\" mcp-call --cwd {ws_q} {mcp} \"$1\"\n\
             elif [ ! -t 0 ]; then\n\
               PAYLOAD=\"$(cat)\"\n\
               exec \"$BIN\" mcp-call --cwd {ws_q} {mcp} \"${{PAYLOAD:-{{}}}}\"\n\
             else\n\
               exec \"$BIN\" mcp-call --cwd {ws_q} {mcp} '{{}}'\n\
             fi\n",
            rel = spec.rel_path,
            mcp = spec.mcp_tool,
            summary = spec.summary,
            example = spec.usage_example,
            bin = bin_exe,
            ws_q = shell_single_quote(&ws_root),
        );
        fs::write(&script_path, script)?;
        #[cfg(unix)]
        {
            let _ = fs::set_permissions(&script_path, fs::Permissions::from_mode(0o755));
        }
    }

    fs::write(
        root.join("resources").join("api.d.ts"),
        format!("{CODE_MODE_CORE_DTS}\n"),
    )?;
    if let Ok((_, frontier_val)) = runtime.frontier_status_json() {
        let pretty =
            serde_json::to_string_pretty(&frontier_val).unwrap_or_else(|_| json!({}).to_string());
        fs::write(root.join("resources").join("frontier.json"), pretty)?;
    }

    // Copy any workspace or plugin skills (`skills/*/SKILL.md` or `.agents/plugins/fireclick/skills/*/SKILL.md`)
    for candidate_base in [
        runtime.config.workspace.workspace_root.join("skills"),
        runtime
            .config
            .workspace
            .workspace_root
            .join(".agents/plugins/fireclick/skills"),
    ] {
        if let Ok(entries) = fs::read_dir(&candidate_base) {
            for ent in entries.flatten() {
                let skill_md = ent.path().join("SKILL.md");
                if skill_md.is_file() {
                    let name = ent.file_name();
                    let dst_dir = root.join("skills").join(name);
                    let _ = fs::create_dir_all(&dst_dir);
                    let _ = fs::copy(&skill_md, dst_dir.join("SKILL.md"));
                }
            }
        }
    }

    let mut readme = String::from(
        "# `fireclick` Capability Filesystem (User-Space `mcpfs`)\n\n\
         Discover tools, typed SDK contracts, live frontier resources, and skills via normal filesystem/shell tools (`ls`, `rg`, `--help`):\n\n\
         - `tools/status` — inspect project frontier (`Needs you`, `Stale`, `Ready`, `Blocked`, leases)\n\
         - `tools/code '{\"code\":\"...\"}'` — run multi-step TypeScript/JS queries + atomic SAVEPOINT mutations (`resources/api.d.ts`)\n\
         - `tools/batch '{...}'` — apply multi-record L1/Decision/Task batches in one call\n\
         - `tools/kb/{brief,query,record,supersede,check}` — L1 knowledge operations (`--help` for examples)\n\
         - `tools/tasks/{upsert,transition,claim}` — dependency-gated task operations\n\
         - `tools/decisions/decide` — open, pre-answer, answer, or list human decisions\n\
         - `tools/sessions/{search,read}` — query L2 session archive & failure/resolution episodes\n\
         - `resources/api.d.ts` & `resources/frontier.json` — typed SDK contract & live frontier snapshot\n\
         - `skills/*/SKILL.md` — active procedural skill guides\n",
    );
    readme.push('\n');
    fs::write(root.join("README.md"), readme)?;

    Ok(root)
}

fn shell_single_quote(raw: &str) -> String {
    format!("'{}'", raw.replace('\'', "'\"'\"'"))
}
