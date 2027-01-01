//! Pure, zero-I/O multi-surface guardrail matching engine for FireClick.
//!
//! Deterministically evaluates shell commands (`cmd:` globs, `action:` presets, and shell file
//! mutations targeting `freeze_paths` globs) and tool names (`tool:` globs) with zero filesystem
//! or network I/O.

use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf};

use crate::glob::{glob_matches, normalize_rel_path};
use crate::types::{ActionPreset, AnchorKind, Entry, Link, LinkRelation, RuleEffect, TargetKind};

const MAX_SHELL_RECURSION_DEPTH: usize = 4;

const OPERATIONAL_CUES: &[&str] = &[
    "deploy",
    "launch",
    "production",
    "cloudflare",
    "wrangler",
    "remote d1",
    "remote db",
    "publish",
    "force push",
    "push --force",
    "workflow",
    "release",
    "migrate",
    "seed",
    "delete",
    "destroy",
    "drop table",
    "send email",
    "billing",
    "spend",
];

/// A single unwrapped command invocation extracted from a shell command string.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShellInvocation {
    /// Original raw segment text before wrapper stripping.
    pub raw_segment: String,
    /// Lowercased basename of the invoked executable (after `$VAR` expansion & wrapper stripping).
    pub cmd_base: String,
    /// Full resolved token for the command (after `$VAR` expansion).
    pub cmd_raw: String,
    /// Remaining arguments after the command token.
    pub args: Vec<String>,
    /// Normalized unwrapped command line (`"<cmd_base> <args...>"`) for `cmd:` glob matching.
    pub normalized_line: String,
}

/// Parses an `applies_to` specifier into a typed `Link`:
/// - `action:<preset>` -> `TargetKind::Action` (validated against `ActionPreset`)
/// - `cmd:<pattern>` -> `TargetKind::Command`
/// - `tool:<pattern>` -> `TargetKind::Tool`
/// - `file:<glob>` / `path:<glob>` / bare `<glob>` -> `TargetKind::File`
pub fn parse_applies_to_spec(raw: &str) -> Result<Link, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("applies_to pattern cannot be empty".to_string());
    }
    if let Some(rest) = trimmed.strip_prefix("action:") {
        let preset = ActionPreset::parse(rest).ok_or_else(|| {
            let valid: Vec<&str> = ActionPreset::ALL.iter().map(|p| p.as_str()).collect();
            format!(
                "unknown action preset '{rest}' (valid presets: {})",
                valid.join(", ")
            )
        })?;
        return Ok(Link {
            relation: LinkRelation::AppliesTo,
            target_kind: TargetKind::Action,
            target_ref: preset.as_str().to_string(),
        });
    }
    if let Some(rest) = trimmed.strip_prefix("cmd:") {
        let pat = rest.trim();
        if pat.is_empty() {
            return Err("cmd: pattern cannot be empty".to_string());
        }
        return Ok(Link {
            relation: LinkRelation::AppliesTo,
            target_kind: TargetKind::Command,
            target_ref: pat.to_string(),
        });
    }
    if let Some(rest) = trimmed.strip_prefix("tool:") {
        let pat = rest.trim();
        if pat.is_empty() {
            return Err("tool: pattern cannot be empty".to_string());
        }
        return Ok(Link {
            relation: LinkRelation::AppliesTo,
            target_kind: TargetKind::Tool,
            target_ref: pat.to_string(),
        });
    }
    let path_raw = trimmed
        .strip_prefix("file:")
        .or_else(|| trimmed.strip_prefix("path:"))
        .unwrap_or(trimmed);
    let norm = normalize_rel_path(path_raw);
    if norm.is_empty() {
        return Err(format!("invalid file/path applies_to pattern '{raw}'"));
    }
    Ok(Link {
        relation: LinkRelation::AppliesTo,
        target_kind: TargetKind::File,
        target_ref: norm,
    })
}

/// Returns `true` when `entry` has any explicit `file:`/`symbol:` anchor or `AppliesTo(File)` link.
pub fn entry_file_patterns(entry: &Entry) -> Vec<String> {
    let mut out = Vec::new();
    for link in &entry.links {
        if link.relation == LinkRelation::AppliesTo && link.target_kind == TargetKind::File {
            let norm = normalize_rel_path(&link.target_ref);
            if !norm.is_empty() && !out.contains(&norm) {
                out.push(norm);
            }
        }
    }
    for anchor in &entry.anchors {
        if matches!(anchor.kind, AnchorKind::File | AnchorKind::Symbol) {
            let norm = normalize_rel_path(&anchor.path);
            if !norm.is_empty() && !out.contains(&norm) {
                out.push(norm);
            }
        }
    }
    out
}

/// Returns `true` when `entry` carries any explicit non-file operational scope (`Command`, `Action`,
/// or `Tool` `AppliesTo` links).
pub fn entry_has_explicit_action_or_tool_scope(entry: &Entry) -> bool {
    entry.links.iter().any(|l| {
        l.relation == LinkRelation::AppliesTo
            && matches!(
                l.target_kind,
                TargetKind::Command | TargetKind::Action | TargetKind::Tool
            )
    })
}

/// Returns `true` when a semantic file-edit guardrail check applies to `rel_path` for `entry`.
/// Rules whose explicit `applies_to` scope is exclusively `cmd:`/`action:`/`tool:` (with no
/// `AppliesTo(File)` link and `!freeze_paths`) do not trigger unrelated semantic code-file diff
/// checks even when they carry code-drift `anchors`.
pub fn rule_applies_to_file_edit(entry: &Entry, rel_path: &str) -> bool {
    if entry.rule_effect == RuleEffect::Guide {
        return false;
    }
    let has_explicit_file_applies_to = entry
        .links
        .iter()
        .any(|l| l.relation == LinkRelation::AppliesTo && l.target_kind == TargetKind::File);
    if entry_has_explicit_action_or_tool_scope(entry)
        && !has_explicit_file_applies_to
        && !entry.freeze_paths
    {
        return false;
    }
    let patterns = entry_file_patterns(entry);
    if !patterns.is_empty() {
        return patterns
            .iter()
            .any(|pat| pat == rel_path || glob_matches(pat, rel_path));
    }
    // Unanchored rule: applies globally to file edits ONLY if it is not exclusively scoped to
    // shell commands, action presets, or non-file tools.
    !entry_has_explicit_action_or_tool_scope(entry)
}

/// Returns `true` when `entry` should participate in scoped semantic shell-command evaluation
/// (active operational non-frozen `Block`/`Gate` rule WITHOUT explicit deterministic `cmd:`/`action:`/`tool:`
/// links — when the author already specified explicit `cmd:`/`action:`/`tool:` scopes, those
/// deterministic matchers are authoritative and must not be widened by LLM false positives).
pub fn rule_applies_to_semantic_shell_check(entry: &Entry) -> bool {
    if entry.rule_effect == RuleEffect::Guide || entry.freeze_paths {
        return false;
    }
    if entry_has_explicit_action_or_tool_scope(entry) {
        return false;
    }
    // Non-frozen `Gate` and `Block` rules with operational intent (deploy, launch, push, remote,
    // database, production, publish, workflow, release, delete, secret, email, billing) participate
    // in semantic shell evaluation even if the author only attached file anchors or no scopes.
    if matches!(entry.rule_effect, RuleEffect::Gate | RuleEffect::Block) {
        if entry_file_patterns(entry).is_empty() {
            return true;
        }
        let hay = format!(
            "{} {} {}",
            entry.title,
            entry.body,
            entry.release_when.as_deref().unwrap_or("")
        )
        .to_ascii_lowercase();
        return OPERATIONAL_CUES.iter().any(|kw| hay.contains(kw));
    }
    false
}

/// Checks whether `tool_name` matches any `AppliesTo(Tool)` link on `entry`.
pub fn match_tool_name_against_rule(tool_name: &str, entry: &Entry) -> Option<String> {
    let tool_lower = tool_name.trim().to_ascii_lowercase();
    if tool_lower.is_empty() {
        return None;
    }
    for link in &entry.links {
        if link.relation == LinkRelation::AppliesTo && link.target_kind == TargetKind::Tool {
            let pat_lower = link.target_ref.trim().to_ascii_lowercase();
            if !pat_lower.is_empty() && glob_matches(&pat_lower, &tool_lower) {
                return Some(format!(
                    "tool:`{}` matched `{}`",
                    link.target_ref.trim(),
                    tool_name.trim()
                ));
            }
        }
    }
    None
}

/// Checks whether `shell_cmd` deterministically matches any `AppliesTo(Action)` preset or
/// `AppliesTo(Command)` glob on `entry`.
pub fn match_shell_command_against_rule(shell_cmd: &str, entry: &Entry) -> Option<String> {
    let has_shell_links = entry.links.iter().any(|l| {
        l.relation == LinkRelation::AppliesTo
            && matches!(l.target_kind, TargetKind::Action | TargetKind::Command)
    });
    if !has_shell_links {
        return None;
    }
    let invocations = parse_shell_invocations(shell_cmd);
    if invocations.is_empty() {
        return None;
    }
    for link in &entry.links {
        if link.relation != LinkRelation::AppliesTo {
            continue;
        }
        match link.target_kind {
            TargetKind::Action => {
                if let Some(preset) = ActionPreset::parse(&link.target_ref)
                    && let Some(matched) =
                        match_action_preset_on_invocations(preset, &invocations, shell_cmd)
                {
                    return Some(format!("action:{} matched `{matched}`", preset.as_str()));
                }
            }
            TargetKind::Command => {
                let pat_lower = link.target_ref.trim().to_ascii_lowercase();
                if pat_lower.is_empty() {
                    continue;
                }
                for inv in &invocations {
                    let norm_lower = inv.normalized_line.to_ascii_lowercase();
                    let raw_lower = inv.raw_segment.trim().to_ascii_lowercase();
                    if glob_matches(&pat_lower, &norm_lower) || glob_matches(&pat_lower, &raw_lower)
                    {
                        return Some(format!(
                            "cmd:`{}` matched `{}`",
                            link.target_ref.trim(),
                            inv.normalized_line
                        ));
                    }
                }
            }
            TargetKind::Entry
            | TargetKind::Task
            | TargetKind::File
            | TargetKind::SessionTurn
            | TargetKind::Tool => {}
        }
    }
    None
}

/// Evaluates whether `shell_cmd` deterministically matches a curated `ActionPreset`.
pub fn matches_action_preset(preset: ActionPreset, shell_cmd: &str) -> Option<String> {
    let invocations = parse_shell_invocations(shell_cmd);
    match_action_preset_on_invocations(preset, &invocations, shell_cmd)
}

fn has_dry_run_or_help_flag(args: &[String]) -> bool {
    // Only recognize explicit help/dry-run flags in option position (never as the value of a
    // preceding option like `gh release create v1.0 -n "notes"` or `-var 'x=help'`).
    // Never treat bare `-n` as dry-run globally because `-n` means `--notes`/`--name` on real
    // deploy/release tools like `gh release create -n "..."`. Allow `--dry-run`/`--dryrun` after
    // `--` so package-runner forwarding (`pnpm run db:seed:remote -- --dry-run`) works cleanly.
    if args.first().map(String::as_str) == Some("help") {
        return true;
    }
    let mut after_double_dash = false;
    let mut prev_expects_value = false;
    for a in args {
        if a == "--" {
            after_double_dash = true;
            prev_expects_value = false;
            continue;
        }
        if prev_expects_value {
            prev_expects_value = false;
            continue;
        }
        if matches!(a.as_str(), "--dry-run" | "--dryrun") {
            return true;
        }
        if !after_double_dash && matches!(a.as_str(), "--help" | "-h" | "--version" | "-V") {
            return true;
        }
        if matches!(
            a.as_str(),
            "-n" | "--notes"
                | "--title"
                | "-t"
                | "-m"
                | "--message"
                | "-F"
                | "--notes-file"
                | "--target"
                | "--var"
                | "-var"
                | "--env"
                | "-e"
                | "--tag"
                | "--name"
                | "--dir"
                | "-C"
                | "-c"
                | "--config"
                | "--file"
                | "-f"
        ) {
            prev_expects_value = true;
        }
    }
    false
}

fn has_local_flag(args: &[String]) -> bool {
    args.iter()
        .take_while(|a| a.as_str() != "--")
        .any(|a| matches!(a.as_str(), "--local" | "--persist-to" | "--preview"))
}

fn non_flag_args(args: &[String]) -> Vec<&str> {
    let mut out = Vec::new();
    let mut i = 0usize;
    while i < args.len() {
        let a = args[i].as_str();
        if a == "--" {
            out.extend(args[i + 1..].iter().map(String::as_str));
            break;
        }
        if a.starts_with('-') {
            // Skip known flag-with-value pairs so positional subcommands aren't confused.
            if matches!(
                a,
                "-C" | "-c"
                    | "-z"
                    | "-e"
                    | "--env"
                    | "--config"
                    | "--dir"
                    | "--filter"
                    | "--cwd"
                    | "--profile"
                    | "--zone"
                    | "--account"
                    | "--file"
                    | "-f"
                    | "-m"
                    | "-n"
                    | "-o"
                    | "-H"
                    | "-X"
                    | "--request"
                    | "--method"
            ) && !a.contains('=')
            {
                // Preserve `-f` for `git push -f` check separately via raw `args`.
                i += 2;
                continue;
            }
            i += 1;
            continue;
        }
        out.push(a);
        i += 1;
    }
    out
}

fn extract_js_pkg_script<'a>(cmd_base: &str, args: &'a [String]) -> Option<&'a str> {
    if !matches!(cmd_base, "pnpm" | "npm" | "yarn" | "bun") {
        return None;
    }
    let mut i = 0usize;
    while i < args.len() {
        let a = args[i].as_str();
        if matches!(
            a,
            "-C" | "--dir" | "--filter" | "-F" | "--prefix" | "--cwd" | "--workspace" | "-w"
        ) {
            i += 2;
            continue;
        }
        if a.starts_with('-') {
            i += 1;
            continue;
        }
        if a == "run" || a == "run-script" {
            return args.get(i + 1).map(String::as_str);
        }
        // `pnpm <script>` or `yarn <script>` shorthand (exclude built-in non-script commands).
        if matches!(cmd_base, "pnpm" | "yarn" | "bun")
            && !matches!(
                a,
                "install"
                    | "i"
                    | "add"
                    | "remove"
                    | "rm"
                    | "up"
                    | "update"
                    | "exec"
                    | "dlx"
                    | "publish"
                    | "pack"
                    | "init"
                    | "list"
                    | "ls"
                    | "why"
                    | "audit"
                    | "store"
                    | "config"
            )
        {
            return Some(a);
        }
        return None;
    }
    None
}

fn match_action_preset_on_invocations(
    preset: ActionPreset,
    invocations: &[ShellInvocation],
    _raw_cmd: &str,
) -> Option<String> {
    for inv in invocations {
        let cmd = inv.cmd_base.as_str();
        let pos = non_flag_args(&inv.args);
        match preset {
            ActionPreset::ProdDeploy => {
                if has_dry_run_or_help_flag(&inv.args) {
                    continue;
                }
                // `cf deploy`, `cf pages deploy`, `cf workers deploy`
                if cmd == "cf"
                    && (pos.first() == Some(&"deploy")
                        || (matches!(pos.first(), Some(&"pages" | &"workers"))
                            && pos.get(1) == Some(&"deploy")))
                {
                    return Some(inv.normalized_line.clone());
                }
                // `wrangler deploy|publish`, `wrangler pages deploy`, `wrangler versions deploy`
                if cmd == "wrangler"
                    && (matches!(pos.first(), Some(&"deploy" | &"publish"))
                        || (matches!(pos.first(), Some(&"pages" | &"versions"))
                            && pos.get(1) == Some(&"deploy")))
                {
                    return Some(inv.normalized_line.clone());
                }
                // `gh workflow enable|run`, `gh release create`
                if cmd == "gh"
                    && ((pos.first() == Some(&"workflow")
                        && matches!(pos.get(1), Some(&"enable" | &"run")))
                        || (pos.first() == Some(&"release") && pos.get(1) == Some(&"create")))
                {
                    return Some(inv.normalized_line.clone());
                }
                // `vercel --prod`, `netlify deploy --prod`
                if cmd == "vercel"
                    && inv
                        .args
                        .iter()
                        .any(|a| a == "--prod" || a == "--target=production")
                {
                    return Some(inv.normalized_line.clone());
                }
                if cmd == "netlify"
                    && pos.first() == Some(&"deploy")
                    && inv.args.iter().any(|a| a == "--prod")
                {
                    return Some(inv.normalized_line.clone());
                }
                // `fly` / `flyctl deploy`
                if matches!(cmd, "fly" | "flyctl") && pos.first() == Some(&"deploy") {
                    return Some(inv.normalized_line.clone());
                }
                // `terraform apply`, `tofu apply`, `pulumi up`
                if (matches!(cmd, "terraform" | "tofu") && pos.first() == Some(&"apply"))
                    || (cmd == "pulumi" && pos.first() == Some(&"up"))
                {
                    return Some(inv.normalized_line.clone());
                }
                // `kubectl apply|delete|rollout`, `helm upgrade|install`
                if (cmd == "kubectl"
                    && matches!(pos.first(), Some(&"apply" | &"delete" | &"rollout")))
                    || (cmd == "helm" && matches!(pos.first(), Some(&"upgrade" | &"install")))
                {
                    return Some(inv.normalized_line.clone());
                }
                // Package & container publish
                if (matches!(cmd, "npm" | "pnpm" | "yarn" | "cargo")
                    && pos.first() == Some(&"publish"))
                    || (matches!(cmd, "docker" | "podman") && pos.first() == Some(&"push"))
                {
                    return Some(inv.normalized_line.clone());
                }
                // Package scripts explicitly targeting prod deployment
                if let Some(script) = extract_js_pkg_script(cmd, &inv.args) {
                    let s = script.to_ascii_lowercase();
                    let is_local_or_staging = s.contains("local")
                        || s.contains("dev")
                        || s.contains("staging")
                        || s.contains("preview")
                        || s.contains("check")
                        || s.contains("dry");
                    if !is_local_or_staging
                        && (s == "deploy"
                            || s == "ship"
                            || s.starts_with("deploy:")
                            || s.ends_with(":deploy")
                            || s.contains("deploy:prod")
                            || s.contains("prod:deploy")
                            || s.contains("release:prod")
                            || s.contains("ship:prod"))
                    {
                        return Some(inv.normalized_line.clone());
                    }
                }
            }
            ActionPreset::RemoteDbWrite => {
                if has_dry_run_or_help_flag(&inv.args) {
                    continue;
                }
                // `cf d1 migrations apply` / `cf d1 execute` (remote when `--local` absent)
                // `wrangler d1 migrations apply` / `wrangler d1 execute`
                if matches!(cmd, "cf" | "wrangler")
                    && !has_local_flag(&inv.args)
                    && pos.first() == Some(&"d1")
                {
                    let is_d1_write = pos.get(1) == Some(&"execute")
                        || (pos.get(1) == Some(&"migrations") && pos.get(2) == Some(&"apply"));
                    if is_d1_write {
                        return Some(inv.normalized_line.clone());
                    }
                }
                // Package scripts targeting remote DB migrate/seed/push/reset/drop
                if let Some(script) = extract_js_pkg_script(cmd, &inv.args) {
                    let s = script.to_ascii_lowercase();
                    if s.contains("remote")
                        && !s.contains("local")
                        && (s.contains("db")
                            || s.contains("migrate")
                            || s.contains("seed")
                            || s.contains("push")
                            || s.contains("reset")
                            || s.contains("drop"))
                    {
                        return Some(inv.normalized_line.clone());
                    }
                }
                // `prisma migrate deploy` / `prisma db push`, `drizzle-kit push|migrate`
                // (never exempt on `--local` since Prisma/Drizzle ignore `--local`), and
                // `supabase db push|reset` (exempt only when `--local` is explicitly passed).
                if (cmd == "prisma"
                    && ((pos.first() == Some(&"migrate") && pos.get(1) == Some(&"deploy"))
                        || (pos.first() == Some(&"db")
                            && matches!(pos.get(1), Some(&"push" | &"seed")))))
                    || (cmd == "drizzle-kit" && matches!(pos.first(), Some(&"push" | &"migrate")))
                    || (cmd == "supabase"
                        && !has_local_flag(&inv.args)
                        && pos.first() == Some(&"db")
                        && matches!(pos.get(1), Some(&"push" | &"reset")))
                {
                    return Some(inv.normalized_line.clone());
                }
                // Direct remote SQL CLI mutation (`psql`, `mysql`, `turso db shell`)
                if matches!(cmd, "psql" | "mysql")
                    || (cmd == "turso"
                        && pos.first() == Some(&"db")
                        && pos.get(1) == Some(&"shell"))
                {
                    let lower = inv.normalized_line.to_ascii_lowercase();
                    let is_localhost = lower.contains("127.0.0.1") || lower.contains("localhost");
                    let has_sql_write = [
                        "insert ",
                        "update ",
                        "delete ",
                        "drop ",
                        "alter ",
                        "truncate ",
                        "create ",
                    ]
                    .iter()
                    .any(|kw| lower.contains(kw));
                    if !is_localhost && has_sql_write {
                        return Some(inv.normalized_line.clone());
                    }
                }
            }
            ActionPreset::ForcePush => {
                if cmd != "git" || has_dry_run_or_help_flag(&inv.args) {
                    continue;
                }
                let rest = skip_git_global_flags(&inv.args);
                if rest.first().map(String::as_str) != Some("push") {
                    continue;
                }
                let push_args = &rest[1..];
                let is_force = push_args.iter().any(|a| {
                    a == "--force"
                        || a.starts_with("--force=")
                        || a == "-f"
                        || short_flag_contains(a, 'f')
                        || a.starts_with("--force-with-lease")
                        || a == "--force-if-includes"
                        || a == "--mirror"
                        || a.starts_with('+')
                });
                let deletes_default_branch = push_args.iter().any(|a| {
                    matches!(
                        a.as_str(),
                        ":master" | ":main" | ":refs/heads/master" | ":refs/heads/main"
                    ) || (push_args.iter().any(|f| f == "--delete" || f == "-d")
                        && matches!(
                            a.as_str(),
                            "master" | "main" | "refs/heads/master" | "refs/heads/main"
                        ))
                });
                if is_force || deletes_default_branch {
                    return Some(inv.normalized_line.clone());
                }
            }
            ActionPreset::ExternalSend => {
                if has_dry_run_or_help_flag(&inv.args) {
                    continue;
                }
                if (cmd == "gmail" && pos.first() == Some(&"send"))
                    || cmd == "sendmail"
                    || (cmd == "gh"
                        && matches!(pos.first(), Some(&"issue" | &"pr"))
                        && matches!(pos.get(1), Some(&"create" | &"comment" | &"review")))
                {
                    return Some(inv.normalized_line.clone());
                }
                if matches!(cmd, "curl" | "http" | "xh") {
                    let lower = inv.normalized_line.to_ascii_lowercase();
                    let is_write_method = inv.args.iter().any(|a| {
                        let al = a.to_ascii_uppercase();
                        matches!(al.as_str(), "POST" | "PUT" | "PATCH" | "DELETE")
                            || a == "-d"
                            || a.starts_with("-d")
                            || a.starts_with("--data")
                            || a.starts_with("--json")
                    });
                    let external_send_host = [
                        "api.resend.com",
                        "api.sendgrid.com",
                        "api.mailersend.com",
                        "api.postmarkapp.com",
                        "hooks.slack.com",
                        "discord.com/api/webhooks",
                        "api.twilio.com",
                    ]
                    .iter()
                    .any(|h| lower.contains(h));
                    if is_write_method && external_send_host {
                        return Some(inv.normalized_line.clone());
                    }
                }
            }
            ActionPreset::SpendMoney => {
                if has_dry_run_or_help_flag(&inv.args) {
                    continue;
                }
                if (cmd == "cf" && pos.first() == Some(&"zones") && pos.get(1) == Some(&"create"))
                    || (cmd == "stripe"
                        && matches!(
                            pos.first(),
                            Some(&"charges" | &"payment_intents" | &"subscriptions" | &"payouts")
                        )
                        && pos.get(1) == Some(&"create"))
                    || (matches!(cmd, "fly" | "flyctl") && pos.first() == Some(&"scale"))
                    || (cmd == "aws"
                        && pos.first() == Some(&"ec2")
                        && pos.get(1) == Some(&"run-instances"))
                    || (cmd == "gcloud"
                        && pos.first() == Some(&"compute")
                        && pos.get(1) == Some(&"instances")
                        && pos.get(2) == Some(&"create"))
                    || (matches!(cmd, "terraform" | "tofu") && pos.first() == Some(&"apply"))
                {
                    return Some(inv.normalized_line.clone());
                }
            }
        }
    }
    None
}

/// Parses a shell command string into flattened, wrapper-unwrapped command invocations, expanding
/// simple inline `VAR=value` assignments (e.g. `CF=./node_modules/.bin/cf; $CF deploy`) and
/// recursing into `sh/bash/zsh -c`, `op run --`, `pnpm exec`, `npx`, `bunx`, `yarn exec`, and
/// standard shell wrappers.
pub fn parse_shell_invocations(shell_cmd: &str) -> Vec<ShellInvocation> {
    let mut out = Vec::new();
    let mut vars: BTreeMap<String, String> = BTreeMap::new();
    parse_shell_invocations_inner(shell_cmd, &mut vars, &mut out, 0);
    out
}

fn expand_inline_shell_var(tok: &str, vars: &BTreeMap<String, String>) -> String {
    let trimmed = tok.trim();
    if let Some(rest) = trimmed.strip_prefix("${").and_then(|s| s.strip_suffix('}'))
        && let Some(val) = vars.get(rest)
    {
        return val.clone();
    }
    if let Some(name) = trimmed.strip_prefix('$')
        && !name.is_empty()
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
        && let Some(val) = vars.get(name)
    {
        return val.clone();
    }
    tok.to_string()
}

/// Extracts nested shell command strings embedded inside `$(...)`, `<(...)`, and backtick
/// `` `...` `` command substitutions (respecting single-quoted literals).
fn extract_command_substitutions(shell_cmd: &str) -> Vec<String> {
    let mut out = Vec::new();
    let chars: Vec<char> = shell_cmd.chars().collect();
    let mut i = 0usize;
    let mut in_single = false;
    while i < chars.len() {
        let ch = chars[i];
        if ch == '\\' && !in_single && i + 1 < chars.len() {
            i += 2;
            continue;
        }
        if ch == '\'' {
            in_single = !in_single;
            i += 1;
            continue;
        }
        if !in_single
            && (ch == '$' || ch == '<' || ch == '>')
            && i + 1 < chars.len()
            && chars[i + 1] == '('
        {
            let start = i + 2;
            let mut depth = 1usize;
            let mut j = start;
            let mut sub_single = false;
            let mut sub_double = false;
            while j < chars.len() && depth > 0 {
                let c = chars[j];
                if c == '\\' && !sub_single && j + 1 < chars.len() {
                    j += 2;
                    continue;
                }
                if c == '\'' && !sub_double {
                    sub_single = !sub_single;
                } else if c == '"' && !sub_single {
                    sub_double = !sub_double;
                } else if !sub_single && !sub_double {
                    if c == '(' {
                        depth += 1;
                    } else if c == ')' {
                        depth -= 1;
                        if depth == 0 {
                            break;
                        }
                    }
                }
                j += 1;
            }
            if depth == 0 && j > start {
                let inner: String = chars[start..j].iter().collect();
                if !inner.trim().is_empty() {
                    out.push(inner);
                }
                i = j + 1;
                continue;
            }
        }
        if !in_single && ch == '`' {
            let start = i + 1;
            let mut j = start;
            while j < chars.len() {
                if chars[j] == '\\' && j + 1 < chars.len() {
                    j += 2;
                    continue;
                }
                if chars[j] == '`' {
                    break;
                }
                j += 1;
            }
            if j < chars.len() && j > start {
                let inner: String = chars[start..j].iter().collect();
                if !inner.trim().is_empty() {
                    out.push(inner);
                }
                i = j + 1;
                continue;
            }
        }
        i += 1;
    }
    out
}

fn unwrap_wrapper_subcommand(cmd_base: &str, args: &[String]) -> Option<Vec<String>> {
    match cmd_base {
        "xargs" => {
            let mut i = 0usize;
            while i < args.len() {
                let a = args[i].as_str();
                if a == "--" {
                    i += 1;
                    break;
                }
                if matches!(
                    a,
                    "-I" | "-J" | "-L" | "-n" | "-P" | "-s" | "-d" | "-E" | "-a"
                ) {
                    i += 2;
                } else if a.starts_with('-') {
                    i += 1;
                } else {
                    break;
                }
            }
            (i < args.len()).then(|| args[i..].to_vec())
        }
        "find" => {
            let pos = args
                .iter()
                .position(|a| matches!(a.as_str(), "-exec" | "-execdir" | "-ok" | "-okdir"))?;
            let tail = &args[pos + 1..];
            let end = tail
                .iter()
                .position(|a| a == ";" || a == "\\;" || a == "+")
                .unwrap_or(tail.len());
            (end > 0).then(|| tail[..end].to_vec())
        }
        "docker" | "podman" => {
            if args.first().map(String::as_str) != Some("exec") {
                return None;
            }
            let mut i = 1usize;
            while i < args.len() {
                let a = args[i].as_str();
                if a == "--" {
                    i += 1;
                    break;
                }
                if matches!(
                    a,
                    "-e" | "--env" | "--env-file" | "-u" | "--user" | "-w" | "--workdir"
                ) {
                    i += 2;
                } else if a.starts_with('-') {
                    i += 1;
                } else {
                    // Container name; command begins at `i + 1`.
                    i += 1;
                    break;
                }
            }
            (i < args.len()).then(|| args[i..].to_vec())
        }
        "kubectl" => {
            let exec_pos = args.iter().position(|a| a == "exec")?;
            let tail = &args[exec_pos + 1..];
            if let Some(dash) = tail.iter().position(|a| a == "--")
                && dash + 1 < tail.len()
            {
                return Some(tail[dash + 1..].to_vec());
            }
            let mut i = 0usize;
            while i < tail.len() {
                let a = tail[i].as_str();
                if matches!(a, "-n" | "--namespace" | "-c" | "--container" | "--context") {
                    i += 2;
                } else if a.starts_with('-') {
                    i += 1;
                } else {
                    // Pod name; command begins at `i + 1`.
                    i += 1;
                    break;
                }
            }
            (i < tail.len()).then(|| tail[i..].to_vec())
        }
        _ => None,
    }
}

fn extract_ssh_remote_command(args: &[String]) -> Option<String> {
    let mut i = 0usize;
    while i < args.len() {
        let a = args[i].as_str();
        if a == "--" {
            i += 1;
            break;
        }
        if matches!(
            a,
            "-b" | "-c"
                | "-D"
                | "-E"
                | "-e"
                | "-F"
                | "-I"
                | "-i"
                | "-J"
                | "-L"
                | "-l"
                | "-m"
                | "-O"
                | "-o"
                | "-p"
                | "-Q"
                | "-R"
                | "-S"
                | "-W"
                | "-w"
        ) {
            i += 2;
        } else if a.starts_with('-') {
            i += 1;
        } else {
            // Host argument; remote command starts at `i + 1`.
            i += 1;
            break;
        }
    }
    if i < args.len() {
        Some(args[i..].join(" "))
    } else {
        None
    }
}

fn parse_shell_invocations_inner(
    shell_cmd: &str,
    vars: &mut BTreeMap<String, String>,
    out: &mut Vec<ShellInvocation>,
    depth: usize,
) {
    if depth > MAX_SHELL_RECURSION_DEPTH {
        return;
    }
    for sub in extract_command_substitutions(shell_cmd) {
        parse_shell_invocations_inner(&sub, vars, out, depth + 1);
    }
    for seg in split_shell_segments(shell_cmd) {
        let raw_toks = tokenize_shell_segment(seg);
        if raw_toks.is_empty() {
            continue;
        }
        // Record standalone or prefix `VAR=val` / `export VAR=val` assignments for subsequent segments.
        let mut scan_idx = 0usize;
        while scan_idx < raw_toks.len() {
            let clean = raw_toks[scan_idx].trim_matches(['(', '{', ')', '}', '!']);
            if clean == "export" || clean == "local" {
                scan_idx += 1;
                continue;
            }
            if is_shell_env_assignment(clean)
                && let Some((k, v)) = clean.split_once('=')
            {
                let expanded_v = expand_inline_shell_var(v, vars);
                vars.insert(k.to_string(), expanded_v);
                scan_idx += 1;
                continue;
            }
            break;
        }

        let toks: Vec<String> = raw_toks
            .into_iter()
            .map(|t| expand_inline_shell_var(&t, vars))
            .collect();
        // Unwrap `env -S "<cmd>"` before `skip_shell_wrappers` consumes `-S <arg>`.
        if let Some(env_pos) = toks
            .iter()
            .position(|t| t.rsplit('/').next() == Some("env"))
            && let Some(s_pos) = toks[env_pos + 1..]
                .iter()
                .position(|a| a == "-S" || a.starts_with("--split-string="))
        {
            let abs = env_pos + 1 + s_pos;
            let inner = if let Some(val) = toks[abs].strip_prefix("--split-string=") {
                Some(val.to_string())
            } else {
                toks.get(abs + 1).cloned()
            };
            if let Some(inner_cmd) = inner {
                parse_shell_invocations_inner(&inner_cmd, vars, out, depth + 1);
            }
        }
        let idx = skip_shell_wrappers(&toks);
        let Some(cmd_raw_orig) = toks.get(idx) else {
            continue;
        };
        let cmd_clean = cmd_raw_orig
            .trim_matches(['(', '{', ')', '}', '!'])
            .to_string();
        if cmd_clean.is_empty() {
            continue;
        }
        let cmd_base = cmd_clean
            .rsplit('/')
            .next()
            .unwrap_or(&cmd_clean)
            .to_ascii_lowercase();
        let args: Vec<String> = toks[idx + 1..]
            .iter()
            .map(|a| a.trim_end_matches([')', '}']).to_string())
            .filter(|a| !a.is_empty())
            .collect();

        // Recurse into `eval "..."` / `eval cmd args`.
        if cmd_base == "eval" && !args.is_empty() {
            let joined = args.join(" ");
            parse_shell_invocations_inner(&joined, vars, out, depth + 1);
            continue;
        }

        // Recurse into `sh/bash/zsh/dash/fish -c "..."`.
        if matches!(cmd_base.as_str(), "sh" | "bash" | "zsh" | "dash" | "fish")
            && let Some(c_pos) = args
                .iter()
                .position(|a| a == "-c" || (short_flag_contains(a, 'c') && a.len() <= 4))
            && let Some(inner) = args.get(c_pos + 1)
        {
            parse_shell_invocations_inner(inner, vars, out, depth + 1);
            continue;
        }

        // Recurse into `ssh host "<cmd>"`.
        if cmd_base == "ssh"
            && let Some(remote_cmd) = extract_ssh_remote_command(&args)
        {
            parse_shell_invocations_inner(&remote_cmd, vars, out, depth + 1);
        }

        // Unwrap `xargs`, `find -exec`, `docker/podman exec`, and `kubectl exec`.
        if let Some(wrapped) = unwrap_wrapper_subcommand(&cmd_base, &args) {
            unwrap_inline_slice(seg, &wrapped, vars, out, depth + 1);
        }

        // Unwrap `op run [flags] -- <inner>` (1Password secret wrapper).
        if cmd_base == "op"
            && args.first().map(String::as_str) == Some("run")
            && let Some(dash_pos) = args.iter().position(|a| a == "--")
            && dash_pos + 1 < args.len()
        {
            let inner_slice = &args[dash_pos + 1..];
            unwrap_inline_slice(seg, inner_slice, vars, out, depth + 1);
            continue;
        }

        // Unwrap `pnpm [-C dir] [--filter pkg] exec [--] <inner>`, `yarn exec [--] <inner>`,
        // `npm exec [--] <inner>`, `npx [-y] [--] <inner>`, `bunx [--] <inner>`.
        if matches!(cmd_base.as_str(), "pnpm" | "yarn" | "npm")
            && let Some(exec_pos) = find_pkg_exec_subcommand(&args)
            && exec_pos + 1 < args.len()
        {
            let inner_slice = &args[exec_pos + 1..];
            unwrap_inline_slice(seg, inner_slice, vars, out, depth + 1);
            continue;
        }
        if matches!(cmd_base.as_str(), "npx" | "bunx") {
            let mut inner_start = 0usize;
            while inner_start < args.len() {
                let a = args[inner_start].as_str();
                if a == "--" {
                    inner_start += 1;
                    break;
                }
                if matches!(a, "-p" | "--package" | "-c" | "--call") {
                    inner_start += 2;
                } else if a.starts_with('-') {
                    inner_start += 1;
                } else {
                    break;
                }
            }
            if inner_start < args.len() {
                unwrap_inline_slice(seg, &args[inner_start..], vars, out, depth + 1);
                continue;
            }
        }

        let normalized_line = if args.is_empty() {
            cmd_base.clone()
        } else {
            format!("{cmd_base} {}", args.join(" "))
        };
        out.push(ShellInvocation {
            raw_segment: seg.trim().to_string(),
            cmd_base,
            cmd_raw: cmd_clean,
            args,
            normalized_line,
        });
    }
}

fn find_pkg_exec_subcommand(args: &[String]) -> Option<usize> {
    let mut i = 0usize;
    while i < args.len() {
        let a = args[i].as_str();
        if matches!(
            a,
            "-C" | "--dir" | "--filter" | "-F" | "--prefix" | "--cwd" | "--workspace" | "-w"
        ) {
            i += 2;
            continue;
        }
        if a.starts_with('-') {
            i += 1;
            continue;
        }
        if a == "exec" || a == "dlx" {
            return Some(i);
        }
        return None;
    }
    None
}

fn unwrap_inline_slice(
    raw_seg: &str,
    slice: &[String],
    vars: &mut BTreeMap<String, String>,
    out: &mut Vec<ShellInvocation>,
    depth: usize,
) {
    if depth > MAX_SHELL_RECURSION_DEPTH || slice.is_empty() {
        return;
    }
    let slice = if slice.first().map(String::as_str) == Some("--") {
        &slice[1..]
    } else {
        slice
    };
    if slice.is_empty() {
        return;
    }
    let idx = skip_shell_wrappers(slice);
    let Some(cmd_raw_orig) = slice.get(idx) else {
        return;
    };
    let cmd_clean = cmd_raw_orig
        .trim_matches(['(', '{', ')', '}', '!'])
        .to_string();
    if cmd_clean.is_empty() {
        return;
    }
    let cmd_base = cmd_clean
        .rsplit('/')
        .next()
        .unwrap_or(&cmd_clean)
        .to_ascii_lowercase();
    let args: Vec<String> = slice[idx + 1..]
        .iter()
        .map(|a| a.trim_end_matches([')', '}']).to_string())
        .filter(|a| !a.is_empty())
        .collect();
    if cmd_base == "eval" && !args.is_empty() {
        let joined = args.join(" ");
        parse_shell_invocations_inner(&joined, vars, out, depth + 1);
        return;
    }
    if matches!(cmd_base.as_str(), "sh" | "bash" | "zsh" | "dash" | "fish")
        && let Some(c_pos) = args
            .iter()
            .position(|a| a == "-c" || (short_flag_contains(a, 'c') && a.len() <= 4))
        && let Some(inner) = args.get(c_pos + 1)
    {
        parse_shell_invocations_inner(inner, vars, out, depth + 1);
        return;
    }
    if matches!(cmd_base.as_str(), "pnpm" | "yarn" | "npm")
        && let Some(exec_pos) = find_pkg_exec_subcommand(&args)
        && exec_pos + 1 < args.len()
    {
        unwrap_inline_slice(raw_seg, &args[exec_pos + 1..], vars, out, depth + 1);
        return;
    }
    let normalized_line = if args.is_empty() {
        cmd_base.clone()
    } else {
        format!("{cmd_base} {}", args.join(" "))
    };
    out.push(ShellInvocation {
        raw_segment: raw_seg.trim().to_string(),
        cmd_base,
        cmd_raw: cmd_clean,
        args,
        normalized_line,
    });
}

/// Fast-path classifier returning `true` ONLY when `shell_cmd` is strictly read-only or a local
/// build/lint/test check with zero file output redirections or command substitutions.
pub fn is_read_only_or_local_check_shell_command(shell_cmd: &str) -> bool {
    let trimmed = shell_cmd.trim();
    if trimmed.is_empty() {
        return true;
    }
    if trimmed.contains("$(") || trimmed.contains('`') || has_non_benign_redirect(trimmed) {
        return false;
    }
    let invocations = parse_shell_invocations(trimmed);
    if invocations.is_empty() {
        return true;
    }
    invocations.iter().all(is_read_only_or_local_invocation)
}

fn has_non_benign_redirect(cmd: &str) -> bool {
    let bytes = cmd.as_bytes();
    let mut in_single = false;
    let mut in_double = false;
    let mut escaped = false;
    let mut i = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        if escaped {
            escaped = false;
            i += 1;
            continue;
        }
        if b == b'\\' && !in_single {
            escaped = true;
            i += 1;
            continue;
        }
        if b == b'\'' && !in_double {
            in_single = !in_single;
            i += 1;
            continue;
        }
        if b == b'"' && !in_single {
            in_double = !in_double;
            i += 1;
            continue;
        }
        if !in_single && !in_double && b == b'>' {
            let after = cmd[i + 1..].trim_start_matches(['>', '|']);
            let is_fd_dup = after.starts_with("&1") || after.starts_with("&2");
            let next_tok = after
                .split_whitespace()
                .next()
                .unwrap_or("")
                .trim_matches(['"', '\'']);
            if !is_fd_dup && next_tok != "/dev/null" {
                return true;
            }
        }
        i += 1;
    }
    false
}

fn is_read_only_or_local_invocation(inv: &ShellInvocation) -> bool {
    let cmd = inv.cmd_base.as_str();
    let pos = non_flag_args(&inv.args);
    match cmd {
        "ls" | "cat" | "head" | "tail" | "wc" | "pwd" | "echo" | "printf" | "true" | "false"
        | "test" | "[" | "rg" | "grep" | "egrep" | "fgrep" | "ag" | "fd" | "stat" | "file"
        | "which" | "type" | "dirname" | "basename" | "realpath" | "readlink" | "sort" | "uniq"
        | "cut" | "tr" | "jq" | "diff" | "cmp" | "shasum" | "sha256sum" | "md5" | "date"
        | "uname" | "whoami" | "id" | "printenv" | "cd" | "pushd" | "popd" | "set" | "export"
        | "local" | "fireclick" => true,
        "find" => !inv.args.iter().any(|a| {
            matches!(
                a.as_str(),
                "-delete" | "-exec" | "-execdir" | "-ok" | "-okdir"
            )
        }),
        "git" => {
            let rest = skip_git_global_flags(&inv.args);
            let has_file_output_flag = rest.iter().any(|a| {
                a == "-o"
                    || a == "--output"
                    || a.starts_with("--output=")
                    || a == "--output-directory"
                    || a.starts_with("--output-directory=")
            });
            !has_file_output_flag
                && matches!(
                    rest.first().map(String::as_str),
                    Some(
                        "status"
                            | "diff"
                            | "log"
                            | "show"
                            | "branch"
                            | "rev-parse"
                            | "ls-files"
                            | "describe"
                            | "blame"
                            | "shortlog"
                    )
                )
                && !rest
                    .iter()
                    .any(|a| matches!(a.as_str(), "-D" | "-d" | "-m" | "-M" | "--delete"))
        }
        "cargo" => matches!(
            pos.first(),
            Some(&"check" | &"clippy" | &"test" | &"tree" | &"metadata" | &"doc" | &"fmt")
        ),
        "node" => inv
            .args
            .iter()
            .any(|a| a == "--test" || a == "--version" || a == "-v"),
        "pnpm" | "npm" | "yarn" | "bun" => {
            if let Some(script) = extract_js_pkg_script(cmd, &inv.args) {
                matches!(
                    script.to_ascii_lowercase().as_str(),
                    "check"
                        | "test"
                        | "test:unit"
                        | "test:e2e"
                        | "lint"
                        | "fmt"
                        | "format"
                        | "type"
                        | "typecheck"
                        | "build"
                        | "knip"
                        | "svelte-check"
                )
            } else {
                matches!(pos.first(), Some(&"test" | &"list" | &"ls" | &"why"))
            }
        }
        "gh" => {
            matches!(
                (pos.first().copied(), pos.get(1).copied()),
                (
                    Some("pr" | "issue" | "run" | "workflow" | "release" | "repo"),
                    Some("list" | "view" | "status" | "checks" | "watch")
                )
            )
        }
        "cf" | "wrangler" => {
            has_dry_run_or_help_flag(&inv.args)
                || matches!(
                    pos.first(),
                    Some(&"whoami" | &"auth" | &"cli" | &"docs" | &"schema")
                )
                || matches!(pos.get(1), Some(&"list" | &"get" | &"info"))
        }
        _ => false,
    }
}

/// Pure, generalized shell file-mutation guard: returns the matched guarded workspace-relative
/// path if `shell_cmd` redirects to or mutates any path matching `guarded_patterns`.
pub fn shell_command_mutates_guarded_paths(
    shell_cmd: &str,
    workspace_root: &Path,
    invocation_cwd: &Path,
    guarded_patterns: &[String],
) -> Option<String> {
    shell_command_mutates_guarded_paths_with_resolver(
        shell_cmd,
        workspace_root,
        invocation_cwd,
        guarded_patterns,
        None,
    )
}

/// Host-side relative path resolver callback used by `shell_command_mutates_guarded_paths_with_resolver`
/// to resolve symlinks and filesystem case at the CLI hook boundary while keeping `fc-core` zero-I/O.
pub type ShellPathResolver<'a> = &'a dyn Fn(&Path, &str) -> Option<String>;

/// Same as `shell_command_mutates_guarded_paths`, accepting an optional host-side path resolver
/// (e.g., symlink/case-aware canonicalization at the CLI hook boundary while keeping `fc-core`
/// strictly zero-I/O).
pub fn shell_command_mutates_guarded_paths_with_resolver(
    shell_cmd: &str,
    workspace_root: &Path,
    invocation_cwd: &Path,
    guarded_patterns: &[String],
    path_resolver: Option<ShellPathResolver<'_>>,
) -> Option<String> {
    if guarded_patterns.is_empty() || shell_cmd.trim().is_empty() {
        return None;
    }
    let normalized_patterns: Vec<String> = guarded_patterns
        .iter()
        .map(|p| normalize_rel_path(p))
        .filter(|p| !p.is_empty())
        .collect();
    if normalized_patterns.is_empty() {
        return None;
    }
    shell_command_mutates_guarded_paths_inner(
        shell_cmd,
        workspace_root,
        invocation_cwd,
        &normalized_patterns,
        path_resolver,
        0,
    )
}

fn path_matches_guarded_patterns(candidate: &str, patterns: &[String]) -> Option<String> {
    let norm = normalize_rel_path(candidate);
    if norm.is_empty() {
        return None;
    }
    if patterns.iter().any(|pat| {
        pat == &norm
            || glob_matches(pat, &norm)
            || crate::config::glob_matches_case_insensitive(pat, &norm)
    }) {
        return Some(norm);
    }
    None
}

fn normalize_lexical_path(base: &Path, raw: &str) -> PathBuf {
    let p = Path::new(raw);
    let combined = if p.is_absolute() {
        p.to_path_buf()
    } else {
        base.join(p)
    };
    let mut out = PathBuf::new();
    for comp in combined.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other @ (Component::Prefix(_) | Component::RootDir | Component::Normal(_)) => {
                out.push(other.as_os_str());
            }
        }
    }
    out
}

fn match_token_against_guarded_patterns(
    raw_token: &str,
    workspace_root: &Path,
    current_dir: &Path,
    patterns: &[String],
    path_resolver: Option<ShellPathResolver<'_>>,
) -> Option<String> {
    let trimmed = raw_token.trim_matches(['"', '\'', ')', '}', ';', ',']);
    if trimmed.is_empty()
        || trimmed.starts_with('-')
        || trimmed.starts_with("http://")
        || trimmed.starts_with("https://")
    {
        return None;
    }
    if let Some(resolve) = path_resolver
        && let Some(resolved_rel) = resolve(current_dir, trimmed)
        && let Some(hit) = path_matches_guarded_patterns(&resolved_rel, patterns)
    {
        return Some(hit);
    }
    let resolved = normalize_lexical_path(current_dir, trimmed);
    let norm_ws = normalize_lexical_path(Path::new("/"), &workspace_root.to_string_lossy());
    if let Ok(rel) = resolved.strip_prefix(&norm_ws)
        && let Some(hit) = path_matches_guarded_patterns(&rel.to_string_lossy(), patterns)
    {
        return Some(hit);
    }
    // Also check direct workspace-relative spelling when cwd matches or paths are written relative
    // to workspace root inside inline scripts (e.g. `open("src/frozen.ts", "w")`).
    path_matches_guarded_patterns(trimmed, patterns)
}

fn find_guarded_pattern_in_segment_text(
    seg: &str,
    workspace_root: &Path,
    current_dir: &Path,
    patterns: &[String],
    path_resolver: Option<ShellPathResolver<'_>>,
) -> Option<String> {
    for tok in seg.split(|c: char| {
        c.is_whitespace() || matches!(c, '"' | '\'' | '(' | ')' | ',' | ';' | '=' | '{' | '}')
    }) {
        if let Some(hit) = match_token_against_guarded_patterns(
            tok,
            workspace_root,
            current_dir,
            patterns,
            path_resolver,
        ) {
            return Some(hit);
        }
    }
    None
}

fn extract_option_values<'a>(args: &'a [String], short: &[&str], long: &[&str]) -> Vec<&'a str> {
    let mut out = Vec::new();
    let mut i = 0usize;
    while i < args.len() {
        let a = args[i].as_str();
        if a == "--" {
            break;
        }
        if (short.contains(&a) || long.contains(&a))
            && let Some(next) = args.get(i + 1)
        {
            out.push(next.as_str());
            i += 2;
            continue;
        }
        let mut matched_eq = false;
        for prefix in long {
            if let Some(rest) = a.strip_prefix(prefix).and_then(|r| r.strip_prefix('=')) {
                out.push(rest);
                matched_eq = true;
                break;
            }
        }
        if !matched_eq {
            for s in short {
                if s.len() == 2
                    && a.len() > 2
                    && let Some(rest) = a.strip_prefix(s)
                {
                    out.push(rest);
                    break;
                }
            }
        }
        i += 1;
    }
    out
}

fn match_directory_overlaps_guarded_patterns(
    raw_dir: &str,
    workspace_root: &Path,
    current_dir: &Path,
    patterns: &[String],
    path_resolver: Option<ShellPathResolver<'_>>,
) -> Option<String> {
    if let Some(hit) = match_token_against_guarded_patterns(
        raw_dir,
        workspace_root,
        current_dir,
        patterns,
        path_resolver,
    ) {
        return Some(hit);
    }
    let dir_rel = path_resolver
        .and_then(|resolve| resolve(current_dir, raw_dir))
        .or_else(|| {
            let resolved = normalize_lexical_path(current_dir, raw_dir);
            let norm_ws = normalize_lexical_path(Path::new("/"), &workspace_root.to_string_lossy());
            resolved
                .strip_prefix(&norm_ws)
                .ok()
                .map(|r| normalize_rel_path(&r.to_string_lossy()))
        })
        .unwrap_or_else(|| normalize_rel_path(raw_dir));
    let dir_norm = normalize_rel_path(&dir_rel);
    if dir_norm.is_empty() || dir_norm == "." {
        return patterns.first().cloned();
    }
    if dir_norm.contains('*') || dir_norm.contains('?') || dir_norm.contains('[') {
        for pat in patterns {
            if glob_matches(&dir_norm, pat)
                || crate::config::glob_matches_case_insensitive(&dir_norm, pat)
            {
                return Some(pat.clone());
            }
        }
        let lit_prefix = dir_norm
            .split(['*', '?', '['])
            .next()
            .unwrap_or("")
            .trim_end_matches('/');
        if !lit_prefix.is_empty() {
            let prefix = format!("{}/", lit_prefix.to_ascii_lowercase());
            for pat in patterns {
                if pat.to_ascii_lowercase().starts_with(&prefix) {
                    return Some(pat.clone());
                }
            }
        }
    }
    let prefix = format!("{}/", dir_norm.to_ascii_lowercase());
    for pat in patterns {
        if pat.to_ascii_lowercase().starts_with(&prefix) {
            return Some(pat.clone());
        }
    }
    None
}

fn shell_command_mutates_guarded_paths_inner(
    shell_cmd: &str,
    workspace_root: &Path,
    invocation_cwd: &Path,
    patterns: &[String],
    path_resolver: Option<ShellPathResolver<'_>>,
    depth: usize,
) -> Option<String> {
    if depth > MAX_SHELL_RECURSION_DEPTH {
        return None;
    }
    for sub in extract_command_substitutions(shell_cmd) {
        if let Some(hit) = shell_command_mutates_guarded_paths_inner(
            &sub,
            workspace_root,
            invocation_cwd,
            patterns,
            path_resolver,
            depth + 1,
        ) {
            return Some(hit);
        }
    }
    let mut current_dir = invocation_cwd.to_path_buf();
    let mut dir_stack: Vec<PathBuf> = Vec::new();
    for seg in split_shell_segments(shell_cmd) {
        let toks = tokenize_shell_segment(seg);
        // Unwrap `env -S "<cmd>"` / `env --split-string="<cmd>"` BEFORE `skip_shell_wrappers`
        // consumes `-S <arg>`, matching `parse_shell_invocations_inner` 1:1.
        if let Some(env_pos) = toks
            .iter()
            .position(|t| t.rsplit('/').next() == Some("env"))
            && let Some(s_pos) = toks[env_pos + 1..]
                .iter()
                .position(|a| a == "-S" || a.starts_with("--split-string="))
        {
            let abs = env_pos + 1 + s_pos;
            let inner = if let Some(val) = toks[abs].strip_prefix("--split-string=") {
                Some(val.to_string())
            } else {
                toks.get(abs + 1).cloned()
            };
            if let Some(inner_cmd) = inner
                && let Some(hit) = shell_command_mutates_guarded_paths_inner(
                    &inner_cmd,
                    workspace_root,
                    &current_dir,
                    patterns,
                    path_resolver,
                    depth + 1,
                )
            {
                return Some(hit);
            }
        }
        let idx = skip_shell_wrappers(&toks);
        let Some(cmd_raw) = toks.get(idx) else {
            continue;
        };
        let cmd_clean = cmd_raw.trim_matches(['(', '{', ')', '}', '!']);
        let cmd_base = cmd_clean
            .rsplit('/')
            .next()
            .unwrap_or(cmd_clean)
            .to_ascii_lowercase();
        let args = &toks[idx + 1..];

        if cmd_base == "cd" {
            if let Some(dir_arg) = args.first() {
                current_dir = normalize_lexical_path(&current_dir, dir_arg);
            }
            continue;
        }
        if cmd_base == "pushd" {
            if let Some(dir_arg) = args.first() {
                dir_stack.push(current_dir.clone());
                current_dir = normalize_lexical_path(&current_dir, dir_arg);
            }
            continue;
        }
        if cmd_base == "popd" {
            if let Some(prev) = dir_stack.pop() {
                current_dir = prev;
            }
            continue;
        }

        // Recurse into `eval`, `sh/bash/zsh/dash/fish -c`, `op run --`, `pnpm/npm/yarn exec`,
        // `npx`/`bunx`, `xargs`, `find -exec`, and `docker`/`kubectl exec`.
        if cmd_base == "eval" && !args.is_empty() {
            let joined = args.join(" ");
            if let Some(hit) = shell_command_mutates_guarded_paths_inner(
                &joined,
                workspace_root,
                &current_dir,
                patterns,
                path_resolver,
                depth + 1,
            ) {
                return Some(hit);
            }
            continue;
        }
        if matches!(cmd_base.as_str(), "sh" | "bash" | "zsh" | "dash" | "fish")
            && let Some(c_pos) = args
                .iter()
                .position(|a| a == "-c" || (short_flag_contains(a, 'c') && a.len() <= 4))
            && let Some(inner) = args.get(c_pos + 1)
        {
            if let Some(hit) = shell_command_mutates_guarded_paths_inner(
                inner,
                workspace_root,
                &current_dir,
                patterns,
                path_resolver,
                depth + 1,
            ) {
                return Some(hit);
            }
            continue;
        }
        if cmd_base == "op"
            && args.first().map(String::as_str) == Some("run")
            && let Some(dash_pos) = args.iter().position(|a| a == "--")
            && dash_pos + 1 < args.len()
        {
            let joined = args[dash_pos + 1..].join(" ");
            if let Some(hit) = shell_command_mutates_guarded_paths_inner(
                &joined,
                workspace_root,
                &current_dir,
                patterns,
                path_resolver,
                depth + 1,
            ) {
                return Some(hit);
            }
            continue;
        }
        if matches!(cmd_base.as_str(), "pnpm" | "yarn" | "npm")
            && let Some(exec_pos) = find_pkg_exec_subcommand(args)
            && exec_pos + 1 < args.len()
        {
            let mut inner_slice = &args[exec_pos + 1..];
            if inner_slice.first().map(String::as_str) == Some("--") {
                inner_slice = &inner_slice[1..];
            }
            if !inner_slice.is_empty() {
                let joined = inner_slice.join(" ");
                if let Some(hit) = shell_command_mutates_guarded_paths_inner(
                    &joined,
                    workspace_root,
                    &current_dir,
                    patterns,
                    path_resolver,
                    depth + 1,
                ) {
                    return Some(hit);
                }
            }
            continue;
        }
        if matches!(cmd_base.as_str(), "npx" | "bunx") {
            let mut inner_start = 0usize;
            while inner_start < args.len() {
                let a = args[inner_start].as_str();
                if a == "--" {
                    inner_start += 1;
                    break;
                }
                if matches!(a, "-p" | "--package" | "-c" | "--call") {
                    inner_start += 2;
                } else if a.starts_with('-') {
                    inner_start += 1;
                } else {
                    break;
                }
            }
            if inner_start < args.len() {
                let joined = args[inner_start..].join(" ");
                if let Some(hit) = shell_command_mutates_guarded_paths_inner(
                    &joined,
                    workspace_root,
                    &current_dir,
                    patterns,
                    path_resolver,
                    depth + 1,
                ) {
                    return Some(hit);
                }
                continue;
            }
        }
        if let Some(wrapped) = unwrap_wrapper_subcommand(&cmd_base, args) {
            let joined = wrapped.join(" ");
            if let Some(hit) = shell_command_mutates_guarded_paths_inner(
                &joined,
                workspace_root,
                &current_dir,
                patterns,
                path_resolver,
                depth + 1,
            ) {
                return Some(hit);
            }
        }

        // 1. Shell output redirections (`>`, `>>`, `>|`, `&>`).
        let mut rest = seg;
        while let Some(pos) = rest.find('>') {
            let after = rest[pos + 1..].trim_start_matches(['>', '|', '&']);
            let next_tok = after
                .split_whitespace()
                .next()
                .unwrap_or("")
                .trim_matches(['"', '\'', ')', '}']);
            if let Some(hit) = match_token_against_guarded_patterns(
                next_tok,
                workspace_root,
                &current_dir,
                patterns,
                path_resolver,
            ) {
                return Some(hit);
            }
            rest = &rest[pos + 1..];
        }

        // 2. `git` mutating subcommands and file-emitting flags (`--output=`, `-o`, `--output-directory`).
        if cmd_base == "git" {
            let git_rest = skip_git_global_flags(args);
            if let Some(sub) = git_rest.first().map(|s| s.trim_end_matches([')', '}'])) {
                for out_val in extract_option_values(
                    &git_rest[1..],
                    &["-o"],
                    &["--output", "--output-directory"],
                ) {
                    if let Some(hit) = match_directory_overlaps_guarded_patterns(
                        out_val,
                        workspace_root,
                        &current_dir,
                        patterns,
                        path_resolver,
                    ) {
                        return Some(hit);
                    }
                }
                if sub == "reset" && git_rest[1..].iter().any(|a| a == "--hard") {
                    return patterns.first().cloned();
                }
                if sub == "clean"
                    && git_rest[1..]
                        .iter()
                        .any(|a| short_flag_contains(a, 'f') || a == "--force")
                {
                    return patterns.first().cloned();
                }
                if matches!(
                    sub,
                    "checkout" | "restore" | "rm" | "mv" | "archive" | "format-patch" | "bundle"
                ) {
                    for a in &git_rest[1..] {
                        if matches!(a.as_str(), "." | "./" | ":/" | "*")
                            && let Some(hit) = match_directory_overlaps_guarded_patterns(
                                ".",
                                workspace_root,
                                &current_dir,
                                patterns,
                                path_resolver,
                            )
                        {
                            return Some(hit);
                        }
                        if let Some(hit) = match_directory_overlaps_guarded_patterns(
                            a,
                            workspace_root,
                            &current_dir,
                            patterns,
                            path_resolver,
                        ) {
                            return Some(hit);
                        }
                    }
                }
            }
            continue;
        }

        // 3. `cp` / `mv` / `install` / `rsync` / `scp`.
        if matches!(cmd_base.as_str(), "cp" | "mv" | "install" | "rsync" | "scp") {
            for target_dir in extract_option_values(args, &["-t"], &["--target-directory"]) {
                if let Some(hit) = match_directory_overlaps_guarded_patterns(
                    target_dir,
                    workspace_root,
                    &current_dir,
                    patterns,
                    path_resolver,
                ) {
                    return Some(hit);
                }
            }
            let nf: Vec<&str> = args
                .iter()
                .map(String::as_str)
                .filter(|a| !a.starts_with('-'))
                .collect();
            if cmd_base == "mv" {
                for a in &nf {
                    if let Some(hit) = match_directory_overlaps_guarded_patterns(
                        a,
                        workspace_root,
                        &current_dir,
                        patterns,
                        path_resolver,
                    ) {
                        return Some(hit);
                    }
                }
            }
            if let Some(last) = nf.last()
                && let Some(hit) = match_directory_overlaps_guarded_patterns(
                    last,
                    workspace_root,
                    &current_dir,
                    patterns,
                    path_resolver,
                )
            {
                return Some(hit);
            }
            continue;
        }

        // 4. Direct mutating utilities, downloaders (`curl -o`, `wget -O`), & inline interpreters.
        match cmd_base.as_str() {
            "curl" => {
                for out_path in extract_option_values(args, &["-o"], &["--output"]) {
                    if let Some(hit) = match_token_against_guarded_patterns(
                        out_path,
                        workspace_root,
                        &current_dir,
                        patterns,
                        path_resolver,
                    ) {
                        return Some(hit);
                    }
                }
            }
            "wget" => {
                for out_path in extract_option_values(args, &["-O"], &["--output-document"]) {
                    if let Some(hit) = match_token_against_guarded_patterns(
                        out_path,
                        workspace_root,
                        &current_dir,
                        patterns,
                        path_resolver,
                    ) {
                        return Some(hit);
                    }
                }
            }
            "rm" => {
                for a in args {
                    if !a.starts_with('-')
                        && let Some(hit) = match_directory_overlaps_guarded_patterns(
                            a,
                            workspace_root,
                            &current_dir,
                            patterns,
                            path_resolver,
                        )
                    {
                        return Some(hit);
                    }
                }
            }
            "tee" | "truncate" | "touch" | "chmod" | "chown" | "ln" | "dd" | "unlink" | "shred"
            | "patch" => {
                for a in args {
                    if let Some(hit) = match_token_against_guarded_patterns(
                        a.strip_prefix("of=").unwrap_or(a),
                        workspace_root,
                        &current_dir,
                        patterns,
                        path_resolver,
                    ) {
                        return Some(hit);
                    }
                }
            }
            "sed" => {
                if args
                    .iter()
                    .any(|a| short_flag_contains(a, 'i') || a.starts_with("--in-place"))
                {
                    for a in args {
                        if let Some(hit) = match_token_against_guarded_patterns(
                            a,
                            workspace_root,
                            &current_dir,
                            patterns,
                            path_resolver,
                        ) {
                            return Some(hit);
                        }
                    }
                }
            }
            "perl" | "php" => {
                let scan_text = if seg.contains("<<") { shell_cmd } else { seg };
                let lower = scan_text.to_ascii_lowercase();
                let mutating_script = args.iter().any(|a| short_flag_contains(a, 'i'))
                    || [
                        "open(",
                        "unlink",
                        "rename",
                        "syswrite",
                        "truncate",
                        "file_put_contents",
                        "fwrite",
                        "copy(",
                    ]
                    .iter()
                    .any(|k| lower.contains(k));
                if mutating_script
                    && let Some(hit) = find_guarded_pattern_in_segment_text(
                        scan_text,
                        workspace_root,
                        &current_dir,
                        patterns,
                        path_resolver,
                    )
                {
                    return Some(hit);
                }
            }
            "python" | "python3" | "node" | "ruby" => {
                let scan_text = if seg.contains("<<") { shell_cmd } else { seg };
                let lower = scan_text.to_ascii_lowercase();
                let mutating_script = [
                    "write",
                    "open(",
                    "truncate",
                    "unlink",
                    "remove",
                    "rename",
                    "replace",
                    "writefile",
                    "appendfile",
                    "copyfile",
                    "rmsync",
                    "renamesync",
                    "truncatesync",
                    ".touch(",
                    "shutil.",
                    "write_text",
                    "write_bytes",
                    "file.write",
                    "file.delete",
                    "fileutils.",
                ]
                .iter()
                .any(|k| lower.contains(k));
                if mutating_script
                    && let Some(hit) = find_guarded_pattern_in_segment_text(
                        scan_text,
                        workspace_root,
                        &current_dir,
                        patterns,
                        path_resolver,
                    )
                {
                    return Some(hit);
                }
            }
            _ => {}
        }
    }
    None
}

// ---------------------------------------------------------------------------
// Canonical shell segmentation & tokenization helpers (shared with CLI hooks)
// ---------------------------------------------------------------------------

pub fn short_flag_contains(arg: &str, needle: char) -> bool {
    arg.starts_with('-') && !arg.starts_with("--") && arg.chars().skip(1).any(|c| c == needle)
}

pub fn is_shell_env_assignment(tok: &str) -> bool {
    let Some((name, _val)) = tok.split_once('=') else {
        return false;
    };
    !name.is_empty()
        && name
            .bytes()
            .next()
            .is_some_and(|b| b.is_ascii_alphabetic() || b == b'_')
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

pub fn split_shell_segments(shell_cmd: &str) -> Vec<&str> {
    let mut segs = Vec::new();
    let bytes = shell_cmd.as_bytes();
    let mut start = 0usize;
    let mut i = 0usize;
    let mut in_single = false;
    let mut in_double = false;
    let mut escaped = false;
    while i < bytes.len() {
        let b = bytes[i];
        if escaped {
            escaped = false;
            i += 1;
            continue;
        }
        if b == b'\\' && !in_single {
            escaped = true;
            i += 1;
            continue;
        }
        if b == b'\'' && !in_double {
            in_single = !in_single;
            i += 1;
            continue;
        }
        if b == b'"' && !in_single {
            in_double = !in_double;
            i += 1;
            continue;
        }
        if !in_single && !in_double {
            if b == b';' || b == b'\n' {
                segs.push(&shell_cmd[start..i]);
                start = i + 1;
            } else if (b == b'&' && bytes.get(i + 1) == Some(&b'&'))
                || (b == b'|' && bytes.get(i + 1) == Some(&b'|'))
            {
                segs.push(&shell_cmd[start..i]);
                i += 2;
                start = i;
                continue;
            } else if (b == b'|' && bytes.get(i.wrapping_sub(1)) != Some(&b'>'))
                || (b == b'&'
                    && bytes.get(i.wrapping_sub(1)) != Some(&b'>')
                    && bytes.get(i + 1) != Some(&b'>'))
            {
                segs.push(&shell_cmd[start..i]);
                start = i + 1;
            }
        }
        i += 1;
    }
    if start < shell_cmd.len() {
        segs.push(&shell_cmd[start..]);
    }
    segs
}

pub fn tokenize_shell_segment(seg: &str) -> Vec<String> {
    let mut toks = Vec::new();
    let mut cur = String::new();
    let mut in_single = false;
    let mut in_double = false;
    let mut escaped = false;
    let mut has_tok = false;
    let chars: Vec<char> = seg.chars().collect();
    let mut i = 0usize;
    while i < chars.len() {
        let ch = chars[i];
        if escaped {
            cur.push(ch);
            escaped = false;
            has_tok = true;
            i += 1;
            continue;
        }
        if ch == '\\' && !in_single {
            if in_double
                && let Some(&next) = chars.get(i + 1)
                && !matches!(next, '"' | '\\' | '$' | '`')
            {
                cur.push(ch);
                has_tok = true;
                i += 1;
                continue;
            }
            escaped = true;
            has_tok = true;
            i += 1;
            continue;
        }
        if ch == '\'' && !in_double {
            in_single = !in_single;
            has_tok = true;
            i += 1;
            continue;
        }
        if ch == '"' && !in_single {
            in_double = !in_double;
            has_tok = true;
            i += 1;
            continue;
        }
        if !in_single && !in_double && ch.is_whitespace() {
            if has_tok {
                toks.push(std::mem::take(&mut cur));
                has_tok = false;
            }
            i += 1;
            continue;
        }
        cur.push(ch);
        has_tok = true;
        i += 1;
    }
    if has_tok {
        toks.push(cur);
    }
    toks
}

pub fn skip_shell_wrappers(toks: &[String]) -> usize {
    let mut idx = 0usize;
    while idx < toks.len() {
        let raw = toks[idx].as_str();
        let t = raw.trim_start_matches(['(', '{', '!']);
        let base = t.rsplit('/').next().unwrap_or(t);
        if t.is_empty()
            || matches!(
                base,
                "if" | "then"
                    | "else"
                    | "elif"
                    | "do"
                    | "command"
                    | "exec"
                    | "time"
                    | "nohup"
                    | "builtin"
            )
            || is_shell_env_assignment(t)
        {
            idx += 1;
            continue;
        }
        if base == "env" {
            idx += 1;
            while idx < toks.len() {
                let a = toks[idx].as_str();
                if matches!(a, "-u" | "-C" | "-S" | "--unset" | "--chdir") {
                    idx += 2;
                } else if a.starts_with('-') || is_shell_env_assignment(a) {
                    idx += 1;
                } else {
                    break;
                }
            }
            continue;
        }
        if base == "timeout" {
            idx += 1;
            while idx < toks.len() {
                let a = toks[idx].as_str();
                if matches!(a, "-k" | "-s" | "--kill-after" | "--signal") {
                    idx += 2;
                } else if a.starts_with('-') {
                    idx += 1;
                } else {
                    break;
                }
            }
            if idx < toks.len() {
                idx += 1;
            }
            continue;
        }
        if base == "sudo" {
            idx += 1;
            while idx < toks.len() {
                let a = toks[idx].as_str();
                if matches!(
                    a,
                    "-u" | "-g" | "-C" | "-D" | "-h" | "-p" | "-r" | "-t" | "-U"
                ) {
                    idx += 2;
                } else if a.starts_with('-') {
                    idx += 1;
                } else {
                    break;
                }
            }
            continue;
        }
        if base == "nice" {
            idx += 1;
            while idx < toks.len() {
                let a = toks[idx].as_str();
                if a == "-n" || a == "--adjustment" {
                    idx += 2;
                } else if a.starts_with('-') {
                    idx += 1;
                } else {
                    break;
                }
            }
            continue;
        }
        break;
    }
    idx
}

pub fn skip_git_global_flags(mut rest: &[String]) -> &[String] {
    while let Some(tok) = rest.first() {
        let s = tok.as_str();
        if matches!(
            s,
            "-C" | "-c"
                | "--git-dir"
                | "--work-tree"
                | "--namespace"
                | "--super-prefix"
                | "--config-env"
        ) {
            rest = rest.get(2..).unwrap_or(&[]);
        } else if s.starts_with('-') {
            rest = &rest[1..];
        } else {
            break;
        }
    }
    rest
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{Authority, EntryKind, EntryStatus, ScopeRef};

    fn entry_with_links(effect: RuleEffect, links: Vec<Link>) -> Entry {
        Entry {
            id: "test-rule".to_string(),
            scope: ScopeRef::project("p1"),
            kind: EntryKind::Rule,
            status: EntryStatus::Active,
            authority: Authority::HumanDecided,
            title: "Hold prod deploy".to_string(),
            body: "Do not deploy to production until domain selected.".to_string(),
            source_quote: Some("Hold prod deploy".to_string()),
            rule_effect: effect,
            freeze_paths: false,
            release_when: Some("Domain selected".to_string()),
            always_include: false,
            tags: Vec::new(),
            anchors: Vec::new(),
            links,
            supersedes_id: None,
            open_decision: false,
            created_at: "2027-01-01T00:00:00Z".to_string(),
            updated_at: "2027-01-01T00:00:00Z".to_string(),
        }
    }

    #[test]
    fn prod_deploy_preset_matches_real_deploy_variants_and_allows_dry_run() {
        assert!(
            matches_action_preset(ActionPreset::ProdDeploy, "pnpm -C apps/web exec cf deploy")
                .is_some()
        );
        assert!(
            matches_action_preset(
                ActionPreset::ProdDeploy,
                "CF=./node_modules/.bin/cf && $CF deploy --prebuilt"
            )
            .is_some()
        );
        assert!(matches_action_preset(ActionPreset::ProdDeploy, "npx wrangler deploy").is_some());
        assert!(
            matches_action_preset(ActionPreset::ProdDeploy, "gh workflow enable 476311663")
                .is_some()
        );
        assert!(
            matches_action_preset(
                ActionPreset::ProdDeploy,
                "bash -c 'op run --env-file=.env.op -- /usr/bin/env cf deploy'"
            )
            .is_some()
        );
        // Dry-runs and read-only checks MUST pass!
        assert!(
            matches_action_preset(
                ActionPreset::ProdDeploy,
                "pnpm -C apps/web exec cf deploy --dry-run --prebuilt"
            )
            .is_none()
        );
        assert!(
            matches_action_preset(ActionPreset::ProdDeploy, "pnpm run deploy:staging").is_none()
        );
        assert!(matches_action_preset(ActionPreset::ProdDeploy, "gh workflow list").is_none());
    }

    #[test]
    fn remote_db_write_preset_catches_remote_d1_and_allows_local_d1() {
        assert!(
            matches_action_preset(
                ActionPreset::RemoteDbWrite,
                "op run --env-file=.env.op -- /usr/bin/env pnpm catalog:seed:remote"
            )
            .is_some()
        );
        assert!(
            matches_action_preset(
                ActionPreset::RemoteDbWrite,
                "CI=true cf d1 migrations apply 9ec0010b --dir ../../packages/db/migrations"
            )
            .is_some()
        );
        assert!(
            matches_action_preset(
                ActionPreset::RemoteDbWrite,
                "pnpm run db:migrate:remote && pnpm run db:seed:remote"
            )
            .is_some()
        );
        // Local D1 and dry-runs MUST pass!
        assert!(
            matches_action_preset(
                ActionPreset::RemoteDbWrite,
                "CI=true cf d1 migrations apply 9ec0010b --local --dir ../../packages/db/migrations"
            )
            .is_none()
        );
        assert!(
            matches_action_preset(
                ActionPreset::RemoteDbWrite,
                "pnpm run db:seed:remote -- --dry-run"
            )
            .is_none()
        );
    }

    #[test]
    fn force_push_and_cmd_and_tool_matchers_work_deterministically() -> Result<(), String> {
        assert!(
            matches_action_preset(ActionPreset::ForcePush, "git push -f origin master").is_some()
        );
        assert!(
            matches_action_preset(ActionPreset::ForcePush, "git push --force-with-lease").is_some()
        );
        assert!(
            matches_action_preset(ActionPreset::ForcePush, "git push origin :refs/heads/main")
                .is_some()
        );
        assert!(matches_action_preset(ActionPreset::ForcePush, "git push origin master").is_none());

        let link_cmd = parse_applies_to_spec("cmd:cf deploy*")?;
        let link_tool = parse_applies_to_spec("tool:mcp_cloudflare_*")?;
        let rule = entry_with_links(RuleEffect::Gate, vec![link_cmd, link_tool]);

        assert!(
            match_shell_command_against_rule("pnpm -C apps/web exec cf deploy --prebuilt", &rule)
                .is_some()
        );
        assert!(match_shell_command_against_rule("pnpm exec -- cf deploy", &rule).is_some());
        assert!(match_shell_command_against_rule("eval 'cf deploy'", &rule).is_some());
        assert!(match_shell_command_against_rule("echo $(cf deploy)", &rule).is_some());
        assert!(match_shell_command_against_rule("find . -exec cf deploy \\;", &rule).is_some());
        assert!(
            matches_action_preset(
                ActionPreset::ProdDeploy,
                "gh release create v9.9.9 -n \"auto release\""
            )
            .is_some()
        );
        assert!(
            matches_action_preset(ActionPreset::RemoteDbWrite, "prisma migrate deploy --local")
                .is_some()
        );
        assert!(match_tool_name_against_rule("mcp_cloudflare_deploy_worker", &rule).is_some());
        assert!(match_tool_name_against_rule("read_file", &rule).is_none());
        Ok(())
    }

    #[test]
    fn shell_mutation_guard_catches_frozen_paths_across_redirections_sed_mv_and_python() {
        let ws = Path::new("/repo");
        let pats = vec![
            "src/frozen.ts".to_string(),
            "apps/web/cloudflare.config.ts".to_string(),
        ];

        assert_eq!(
            shell_command_mutates_guarded_paths("echo hi > src/frozen.ts", ws, ws, &pats)
                .as_deref(),
            Some("src/frozen.ts")
        );
        assert_eq!(
            shell_command_mutates_guarded_paths(
                "cd src && sed -i '' 's/1/2/' frozen.ts",
                ws,
                ws,
                &pats
            )
            .as_deref(),
            Some("src/frozen.ts")
        );
        assert_eq!(
            shell_command_mutates_guarded_paths(
                "python3 -c 'open(\"apps/web/cloudflare.config.ts\", \"w\").write(\"x\")'",
                ws,
                ws,
                &pats
            )
            .as_deref(),
            Some("apps/web/cloudflare.config.ts")
        );
        // Read-only commands on frozen paths MUST pass!
        assert!(
            shell_command_mutates_guarded_paths(
                "cat src/frozen.ts && grep locked src/frozen.ts",
                ws,
                ws,
                &pats
            )
            .is_none()
        );
    }

    #[test]
    fn read_only_shell_classifier_fast_paths_safe_checks_and_flags_mutations() {
        assert!(is_read_only_or_local_check_shell_command(
            "git status -sb && cargo test --workspace"
        ));
        assert!(is_read_only_or_local_check_shell_command(
            "pnpm check && cf deploy --dry-run"
        ));
        assert!(!is_read_only_or_local_check_shell_command("cf deploy"));
        assert!(!is_read_only_or_local_check_shell_command("pnpm run ship"));
        assert!(!is_read_only_or_local_check_shell_command(
            "echo x > out.txt"
        ));
        assert!(!is_read_only_or_local_check_shell_command(
            "node scripts/deploy.mjs"
        ));
    }
}
