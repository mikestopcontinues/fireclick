# Changelog

All notable changes to `fireclick` are documented here. `fireclick` follows [Semantic Versioning](https://semver.org/) kept in strict 16-file lockstep across `Cargo.toml`, `Cargo.lock`, all 8 versioned plugin manifests, and all 6 harness launcher scripts via [scripts/release.ts](scripts/release.ts).

## [0.16.0]

### Added
- **Guardrails v2 & Skill Catalog Auto-Injection Empirical Suite (`evals/build-v015-guardrails-skills-suite.ts`, `evals/items-v015-guardrails-skills/`, `evals/v015-guardrails-skills.test.ts`):** Added a 4-item contamination-proof multi-session evaluation suite (5/5 deterministic starter-fail / trap-fail / reference-pass self-tests wired into local, CI, and release gates) covering conditional launch gates, planted prompt-injection resistance, `freeze_paths` + advisory `warn` coexistence, and 40-skill hidden catalog Tier-1 glob & Tier-2 semantic auto-injection, validated across 36 live runs (`Codex`, `Pi + Gemini 4 Hydrogen`, `Pi + DeepSeek V4.1 Flash`).
- **Typed Anchor Drift Classification (`fc-core::types::AnchorDriftKind`):** Persisted lossless `drift_kind` (`file_missing | symbol_missing | modified_since_commit | commit_missing`) alongside `Anchor.drifted` so staleness checks distinguish benign documentation edits from structural deletions or missing symbols.
- **Chronological Episode Recency (`fc-core::sessions::SessionArchive::list_episodes_since`):** Added `jiff::Timestamp`-parsed recency filtering and descending `(timestamp, episode_id)` ordering (handling arbitrary RFC 3339 offsets and fractional precisions without lexicographic drift) so imported historical episodes or malformed timestamps cannot starve recent unresolved failures in post-compaction hot-resume capsules.

### Fixed & Hardened
- **Completed-Task `L0` Drift Hygiene (`crates/fc-core/src/tasks.rs`, `store/drift.rs`, `anchors.rs`):** Verified mechanical documentation edits (`ModifiedSinceCommit` on `*.md`/`*.mdx`/`*.rst`/`*.adoc` and extensionless `README`/`CHANGELOG`/`LICENSE`/`NOTICE` anchors, rejecting `..` segments) on still-`Active` `Rule`/`Decision` entries no longer reopen already-`Done` historical tasks, while code/config files (`*.rs`, `*.ts`, `requirements.txt`, `CMakeLists.txt`, `src/docs/*.rs`), `Symbol`/`Commit` anchors, missing/deleted/unverifiable baselines (`FileMissing`/`SymbolMissing`/`CommitMissing`/untyped legacy drift), empirical `Fact` drift, `Superseded`/`Withdrawn` entries, first-time completion (`Open`/`InProgress -> Done`), and reopening (`Done -> InProgress`) all fail closed.
- **Post-Compaction Capsule & L2 Failure Signal Hygiene (`crates/fc-core/src/sessions.rs`, `crates/fireclick-cli/src/runtime/briefing.rs`):** Fixed swapped `list_episodes` arguments in `render_post_compaction_resume_capsule`, applied 7-day chronological recency filtering before `limit`, excluded read-only inspection tools (`grep`/`read`/`read_file`), `[fc_l2_episode]` echoes, and Rust `CliError::` paths from failure episodes while preserving genuine structured exception diagnostics (`Error:`, `ValueError:`, `KeyError:`, `FileNotFoundError:`, `OSError:`, `SqlxError:`).
- **Natural Human Gate-Lift Grammar & Countermand Hardening (`crates/fc-core/src/store/auth/{operations,text_parse,mod}.rs`):** Added grammatically direct-object-bound `lift`/`clear`/`disable` guardrail scoping (requiring a guardrail noun like `gate`/`hold`/`rule`/`policy` or explicit entry ID inside the direct object itself so unrelated phrases like *"Clear the production deploy now, because the gate is open"* fail closed), narrowed `"hold"` retraction cues to `"hold on/off/up/my/it/that/everything"` / `"on hold"` while rejecting same-clause trailing `"hold"` countermands and `"lol"` consistently across clauses and subsequent lines, and added safe engineering abbreviation/stem normalization (`prod`<->`production`, `deploy`<->`deployment`, `db`<->`database`, `config`<->`configuration`) without asymmetric double-`s` stripping.
- **Skill Search Single-Word Verb De-Hijacking (`crates/fc-core/src/skills.rs`):** Gated unconditional `0.96` exact-name boosts for plain single-word lowercase skill names (`verify`, `configure`, etc.) on multi-word prompts (`raw_word_count >= 3`) unless explicitly invoked (`/name` whitespace-bounded, `$name`, `` `name` ``, `<name> skill`, `skill <name>`) or semantically corroborated (`sem_cal >= 0.72`), keeping `semantic_min_score = 0.62` at `100%` recall and `0%` false positives on live 128-skill catalogs.
- **Inline-Interpreter Config-Tamper Normalization & Friction Precision (`crates/fireclick-cli/src/hooks/guardrails/config_tamper.rs`, `runtime/validation_nlp.rs`):** Normalized escape sequences, whitespace, and string-concatenation seams inside inline interpreter payloads (`python -c`, `node -e`, etc.) so `fireclick config\tset`, `config  set`, `config\nset`, backtick `echo config`, and `"fire"+"click","con"+"fig","se"+"t"` are all blocked while benign scripts referencing `config/settings.json` are allowed; tightened `doctor --friction` bounce filtering to handle unpaired FTS5 backticks and keep real runtime diagnostics citing `crates/` paths while dropping grep/compiler/test listings.

## [0.15.2]

### Changed
- **Core Rust Modularization (`fc-core`, `fireclick-cli`):** Split the six largest Rust modules (~36k lines combined) into cohesive domain submodules with zero behavioral change (verified 601/601 exact function conservation, full Rust/Node/Vite+ test suites, `hook_perf_canaries`, and 0 Critical / 0 High across a 3-family critic panel):
  - `crates/fc-core/src/store/auth.rs` -> `store/auth/{mod,text_parse,operations,decisions}.rs` (strictly acyclic).
  - `crates/fireclick-cli/src/backend.rs` -> `backend/{mod,local_ops,decisions,done_when,batch,remote,tests}.rs`.
  - `crates/fireclick-cli/src/serve.rs` -> `serve/{mod,rate_limit,oauth,handlers,tests}.rs` (strictly acyclic).
  - `crates/fireclick-cli/src/hooks/{mod,compaction_spool,guardrails}.rs` -> `hooks/{mod,session_flags,skill_delivery,workspace_routing}.rs`, `hooks/compaction_spool/{mod,fingerprint,spool}.rs`, and `hooks/guardrails/{mod,shell_parse,config_tamper,eval}.rs`.

### Fixed
- **Living Documentation Links:** Fixed all 7 broken relative module links across `docs/architecture.md`, `docs/benchmarks.md`, and `docs/logs.md` (plus updated `docs/plan.md` roadmap header); `fireclick validate` now reports 0 issues across 279 files.

## [0.15.1]

### Fixed
- **SQLite Ancestor Guard Precision (`crates/fireclick-cli/src/hooks/guardrails.rs`):** Narrowed `shell_command_mutates_sqlite_store` ancestor-directory matching to exact `.agents` / `.agents/fireclick` directory tokens and filesystem-destructive verbs so invoking `~/.agents/fireclick/bin/fireclick update --check` is never false-positived as a SQL `UPDATE` against `store.db` while `rm -rf ~/.agents`, `mv ~/.agents/fireclick`, and `sqlite3 .../store.db` remain blocked.

## [0.15.0]

### Added
- **Guardrails v2 — Orthogonal 4-Level Enforcement Ladder (`fc-core`, `fc-ai`, `fireclick-cli`, all 5 harness plugins + Pi Roam):**
  - Replaced the 3-level `RuleEffect` (`guide | verify | block`) with an orthogonal 4-level ladder (**`guide | warn | gate | block`**) plus first-class `Entry` fields **`freeze_paths: bool`** (decoupling unconditional file-path freezes from `block`) and **`release_when: Option<String>`** (explicit release criteria for conditional `gate` holds).
  - Eliminated accidental agent self-locking: unverified agent attempts to create a permanent `block` coerce cleanly to `warn` with `[fc_provenance]`; unverified `agent_observed` `gate` entries enforce while active without locking the agent out of withdrawing them; `human_decided`/`human_stated` `gate` and permanent `block` rules remain monotonically protected until live human authorization.
  - Added pure zero-I/O multi-surface matchers (`crates/fc-core/src/guardrail_match.rs`) with `TargetKind::{Command, Action, Tool}` (`cmd:<glob>`, `tool:<glob>`, and curated `action:` presets: `prod_deploy`, `remote_db_write`, `force_push`, `external_send`, `spend_money`) that unwrap `op run --`, `pnpm`/`npm`/`yarn exec [--]`, `npx`/`bunx`, `sh`/`bash`/`zsh`/`dash`/`fish -c`, `eval`, `env -S`, `$(...)`/backticks, `xargs`, `find -exec`, `ssh`, and `docker`/`kubectl exec`, while honoring `--dry-run` and per-tool `--local` exclusions (`cf`/`wrangler`/`supabase`).
  - Extended `PreToolUse` enforcement across all four surfaces — `tool:<glob>` (including Antigravity `call_mcp_tool` inner `ServerName`/`ToolName` unwrapping), symlink/wildcard/directory-aware `freeze_paths` shell mutation guards (`>`, `tee`, `sed -i`, `mv`/`cp`/`rm`/`install -t`/`rsync`/`scp`, `git --output=/reset --hard/clean/checkout/restore`, `curl -o`/`wget -O`, inline/heredoc interpreters), deterministic `cmd:`/`action:` checks, and scoped System-1 `DecisionEngine` semantic shell checks for unscoped operational holds — across local stores, trusted remote-mounted workspaces (via cached remote project guardrails), and global user guardrails, while delivering non-blocking `[fc_advisory]` warnings for `Warn` rules.
  - Added one-time exclusive `BEGIN IMMEDIATE` SQLite schema migration (`guardrails_v2_migrated`) with atomic JSONL baseline and Markdown manifest hash reconciliation, legacy pre-v0.15 read-only SQLite compatibility (`open_read_only`), and strict Markdown guardrail frontmatter conflict detection.

### Fixed & Hardened
- **Shared Stdio MCP Provenance & Live Human Lift Authorization (`fc-core::store::auth`, `fc-ai::decision`, `fireclick-cli::{backend,mcp}`):**
  - Resolved active hook session provenance for shared long-lived stdio MCP servers (`ExecutionContext::mcp`) via unambiguous recent `prompt_log` fallback (`<= 10 min`, failing closed on `0` or `>= 2` concurrent sessions) plus validated explicit `session_id` disambiguation on `fc_batch`.
  - Upgraded live human lift authorization with a deterministic fast path plus System-1 LLM `DecisionEngine` fallback strictly over hook-authenticated, fence-stripped `prompt_log` rows (failing closed on `lexical-cosine` or retractions).
  - Hardened caller-origin and tamper perimeters: harness env vars take precedence over `FIRECLICK_CALLER`, `fireclick config set/init` require `HumanOperator`, `internal-exec-code` refuses `--admin`/`--caller human` inside coding harnesses, `PreToolUse` blocks direct and shell tampering of projection files (`.fireclick/entries.jsonl`, `<projection_dir>/entries/**`, `user_projection_path`), SQLite stores (`store.db` and `~/.agents/fireclick` ancestors), and caller/flag spoofing (`env -i`/`env -u`/`unset`/`export -n`/`exec -c`/inline interpreters), `distill` clamps auto-extracted entries to `agent_inferred`/`guide`, `[fc_peer_presence]` hashes peer session IDs, and all R1/R2/R3 provenance & monotonicity invariants are unconditionally enforced.
  - Widened Claude Code (`Edit|Write|MultiEdit|NotebookEdit|Bash|mcp__.*`), Codex (`apply_patch|Edit|Write|MultiEdit|exec_command|Bash|shell|mcp__.*`), and Antigravity (`call_mcp_tool`) `PreToolUse` hooks, synced `plugins/pi/index.ts` and `skills/knowledge/SKILL.md` across all 6 plugin copies, and fixed `fc_kb_supersede` empty-string `release_when` wire round-tripping and `#[serde(default)]` RPC compatibility.

## [0.14.0]

### Added
- **Opt-In Global User Store JSONL Sync (`fc-core::{config,projection}`, `fireclick sync --scope user`):**
  - Added user-config-only `user_projection_path` setting in `~/.agents/fireclick/config.toml` (`fireclick config set user_projection_path <path>`, strictly ignored in repository configs and validated against relative/`..` traversal without dereferencing symlinks) to support cross-machine Git/dotfile synchronization of `stores/user/store.db` while preserving `<10 µs` local read-only SQLite reads on hooks and briefs.
  - Extended `fc-core::projection` with `merge_and_export_user_jsonl`, `sync_user_from_jsonl_if_changed`, and `export_user_jsonl`, reusing the existing guarded 3-way JSONL merge/baseline engine strictly for `ScopeKind::User` entries (propagating withdrawals/supersessions losslessly, rejecting project-scoped entries, tasks, and symlinks, and skipping disk rewrites when bytes are unchanged).
  - Added `fireclick sync --scope user [--file <path>]` (and `fireclick kb sync --scope user [--file <path>]`) with automatic missing-embedding refresh on import, plus non-fatal post-commit write-through on global `record`/`supersede`/`withdraw` mutations when `user_projection_path` is configured.

## [0.13.3]

### Fixed
- **Pi Roam Native Plugin (`plugins/pi-roam/{core,worker}.ts`, `evals/pi-roam-plugin.test.ts`):**
  - Fixed live crash blocking every non-read-only tool (`bash`, `codemode`, `write`, `edit`) in Pi Roam with `Tool call blocked: n.trim is not a function`: parameterized `FireclickRoamBridge` and all Durable hook interfaces over branded numeric `ConversationId`, `EntryId`, and `TaskId` (`RoamId = number | string`), normalized via `normalizeRoamIdKey`, and passed raw typed IDs cleanly back to Durable (`conversationKey(conversationId)`, `api.entries({ minEntryId, maxEntryId })`) with zero unsafe type assertions in `worker.ts`.
  - Fixed `onRunEnd` multi-page archival pagination to read Durable's real `Page.next` opaque `Cursor` object (replacing obsolete `page.nextCursor`), serialize concurrent `onRunEnd` observers per conversation in strict FIFO order without evicting active tails, deduplicate cyclic cursors and overlapping continued-run entries, pin incomplete task start floors across retries, and anchor numeric batch `event_id`s to immutable Durable `EntryId` spans.
  - Added dual-layer fail-open `try/catch` containment across all five hooks (`beforeTool`, `beforeRequest`, `afterTool`, `beforeCompact`, `onRunEnd`) in both `core.ts` and `worker.ts` plus centralized guarded timeout cancellation (`armHookDeadline`), ensuring unexpected internal bridge failures can never brick a Pi Roam session while explicit FireClick guardrail denials still return `{ block }`.
  - Hardened `toRoamJsonObject`/`toRoamJsonValue` to preserve own `"__proto__"` properties on plain `Object.prototype` objects and strip lone surrogates, added `"invalid_park"` to `HARNESS_ERROR_DIAGNOSTIC_CODES`, guarded `resolveFireclickBinary` against unexpanded leading `~` paths, and added numeric-ID unit/live-binary tests plus real `@earendil-works/pi-roam` `plugin check` and `tsc --noEmit` verification when Pi Roam is installed.

## [0.13.2]

### Architecture & Maintainability
- **Acyclic Monolith Decomposition (`crates/fc-core/src/{util.rs,store/}`, `crates/fireclick-cli/src/{hooks/,runtime/,model_routing/,update/}`):**
  - Consolidated duplicated `sha256_hex*`, `short_sha256_hex`, `encode_hex_lower`, `truncate_chars*`, and `split_yaml_frontmatter` helpers across 7 `fc-core` modules into `crates/fc-core/src/util.rs` (fixing `max_chars == 0` ellipsis bounds and mixed-line-ending / empty YAML frontmatter delimiters).
  - Decomposed the five largest Rust monoliths into focused, strictly acyclic submodules with zero public API breaks:
    - `crates/fc-core/src/store.rs` (19.9k LOC) → `store/{mod,schema,entries,auth,drift,retrieval,brief,validation,tests}.rs`
    - `crates/fireclick-cli/src/hooks.rs` (24.4k LOC) → `hooks/{mod,compaction_spool,remote_bridge,guardrails,capture,stop_worker,tests}.rs`
    - `crates/fireclick-cli/src/runtime.rs` (14.5k LOC) → `runtime/{mod,feature_flags,briefing,validation_nlp,tasks_ops,tests}.rs`
    - `crates/fireclick-cli/src/model_routing.rs` (13.7k LOC) → `model_routing/{mod,policy,provider_health,failure_detect,model_key,catalog,recommend,commands,tests}.rs`
    - `crates/fireclick-cli/src/update.rs` (3.4k LOC) → `update/{mod,archive,harness,mcp_recycle,tests}.rs`
  - Pruned 6 dead/always-on `exp_*` experiment flags (`exp_decision_dag_roles_enabled`, `exp_p5_orient_batch_enabled`, `exp_w11_peer_presence_enabled`, `exp_w12_stop_decision_capture_enabled`, `exp_w12_correction_gate_enabled`, `exp_w13_subagent_route_hook_enabled`) while preserving every active eval and ablation switch.
- **Single-Source Plugin Assets & Model-Key Deduplication (`plugins/shared/model-keys.ts`, `plugins/{pi,pi-roam}/model-keys.ts`, `scripts/release.ts`):**
  - Deduplicated ~500 lines of mirrored model-key normalization, Bedrock/Vertex stripping, OpenRouter exclusion, and family inference between `plugins/pi/index.ts` and `plugins/pi-roam/core.ts` into canonical `plugins/shared/model-keys.ts`, synced byte-identically into standalone `plugins/pi/model-keys.ts` and `plugins/pi-roam/model-keys.ts` (preserving zero runtime dependencies and standalone plugin staging).
  - Added fail-closed `node scripts/release.ts --sync [--dry-run] [--json]` with up-front canonical inventory validation, `lstatSync` symlink refusal, empty-`skills/` protection, atomic temp-file + `renameSync` writes, conflicting-flag rejection, and unconditional `Cargo.lock` / `skills/` / `model-keys.ts` / launcher-executability verification in `--check`.
  - Enforced required runtime plugin files (`plugins/pi/{index,model-keys}.ts` and `plugins/pi-roam/{plugin,core,model-keys,worker}.ts`) across `fireclick update` bundle validation, staged health checks, and Pi harness reconciliation.

### Fixed
- **CI Reliability, Detached Hook Workers & SQLite WAL Sidecar Restoration (`.github/workflows/{ci,release}.yml`, `crates/fireclick-cli/src/hooks/`, `evals/pi-roam-plugin.test.ts`):**
  - Guarded `spawn_detached_stop_worker` and `spawn_detached_remote_outbox_drain` behind shared `should_spawn_detached_worker()` (`!is_subprocess_guarded() && !env_flag_truthy("FIRECLICK_NO_BG_WORKERS")`) so tests and nested subprocesses never spawn racing detached workers.
  - Fixed intermittent `SQLITE_READONLY` replay flakes in `evals/pi-roam-plugin.test.ts` and `crates/fireclick-cli/src/hooks/tests.rs` where temporary `chmod 0o444` on `sessions.db` caused SQLite to create a `0o444` `sessions.db-shm` sidecar that was not restored; all read-only WAL tests now snapshot and restore per-file modes across `["", "-wal", "-shm"]`.
  - Pre-built `cargo build -p fireclick-cli` and exported `FIRECLICK_BIN` ahead of parallel `node --test` runs in both `.github/workflows/ci.yml` and `.github/workflows/release.yml`.
- **Guardrails, Unicode Budgets & Eviction Coverage (`crates/fireclick-cli/src/{hooks,runtime,model_routing,serve}`):**
  - Unified `collect_raw_paths` onto `visit_raw_tool_paths`, added `"*** Move to:"` patch header extraction, `"cmd"` nested traversal, and `trim_start()` before JSON string parsing so `apply_patch` moves and nested payloads cannot bypass config or workspace guards.
  - Fixed UTF-8 byte-vs-char budget mismatches in `format_turns_excerpt`, `runtime/tasks_ops.rs` (`clip_utf8_bytes` enforcing `3,072` per-file / `9,216` aggregate byte ceilings), and shared `AppRuntime::is_eligible_validation_pass` (`.chars().count()`), replaced raw prefix slicing in `model_routing/policy.rs` with UTF-8-safe `.get(..prefix.len())`, narrowed `is_friction_source_echo` paths to `crates/.../` prefixes, and extended `serve.rs` static OAuth client eviction tests to the `MAX_TOTAL_OAUTH_CLIENTS` ceiling.

## [0.13.1]

### Security & Hardening
- **Launcher & Archive Extraction Hardening (`plugins/*/scripts/fireclick.sh`, `.agents/plugins/fireclick/scripts/fireclick.sh`, `crates/fireclick-cli/src/update.rs`):**
  - Removed untrusted `$WORKSPACE_DIR` from `fireclick.sh` binary discovery and `cargo build` auto-bootstrap so globally staged plugins always prefer `~/.agents/fireclick/bin/fireclick` and never execute repository-supplied binaries or `build.rs` scripts on hook start.
  - Added strict archive entry validation (`validate_release_archive`) and atomic `mktemp` staging in `fireclick.sh`, plus whitespace-trimmed case-insensitive `is_truthy` matching for `FIRECLICK_SUBPROCESS`, `FIRECLICK_OFFLINE`, and `FIRECLICK_NO_BOOTSTRAP` (dropping legacy `FABRIKIT_*` env checks).
  - Replaced system `tar` shell-outs in `fireclick update` (`extract_tar_gz_safe`) with pure-Rust in-process `flate2` + `tar` extraction rejecting symlinks, hardlinks, special files, path traversal, and gzip bombs (`<= 4,096` entries, `<= 256 MiB` decompressed, stripping setuid/setgid/sticky bits), and added executable-path re-verification prior to MCP process recycling.
- **Core Trust Boundaries, Non-Finite Float Guards & Redaction (`crates/fc-core/src/{config,docs,projection,redact,effects}.rs`, `crates/fc-ai/src/{decision,http,rerank,embed,extract}.rs`):**
  - Hardened `.fireclick/config.toml` loading so untrusted repo configs cannot override `[llm]` settings or `default_layers`, cannot weaken `guardrails.semantic_diff_threshold` (monotonic clamp `[0.0, 1.0]`, non-finite rejected), and cannot clear default `docs.exclude_dirs`.
  - Rejected non-finite floats (`NaN`/`inf`) across `fc-ai` decision parsing so malformed responses cannot bypass `Block`/`Verify` thresholds.
  - Fixed `linux-aarch64` `O_NOFOLLOW` ABI constant (`0x8000` instead of `0x10000` / `O_DIRECT`), wired `self.config.docs.exclude_dirs` into `docs_read_command`, deleted the unguarded `read_docs_note` helper, and added symlink/exclusion enforcement on both docs reads and non-builtin workspace references (with secret redaction).
  - Expanded `redact_secrets_cow` to redact Google/Gemini `AIza...` keys, case-insensitive `Bearer`/`Basic`, `x-goog-api-key`/`x-api-key` headers, URL query secrets, database/broker URL credentials (including empty-username `redis://:pass@host`), and `*_PASSWORD`/`*_ACCESS_KEY` assignments via zero-allocation keyword-prefiltered lazy regexes (preserving `PreToolUse <= 600` heap allocations).
  - Replaced unbounded HTTP/model/subprocess reads with true streaming byte limits (`read_response_bytes_limited` + `try_build_http_client`), replaced production `assert_eq!` in `rerank.rs` with typed errors, validated `DType::F32` on raw embedding views, hoisted `bind_layers()`, and added exclusive `effects.lock` + PID liveness checks to `ExternalEffectLedger`.
- **Code Mode Sandbox, `serve` OAuth/DoS Hardening & Stdio Framing (`crates/fireclick-cli/src/{code_mode,serve,mcp,main,hooks}.rs`):**
  - Executed remote `POST /v1/space` `SkillOp::Code` in an isolated, killable `internal-exec-code` child process with a parent watchdog (`child.kill()` + `child.wait()`), plus in-process Boa hardening (`__fc_tick` loop/function/deadline guard, 16 MiB `__fc_alloc` guard on `repeat`/`join`/`fill`/`concat`/`push`/`padStart`/`padEnd`/`Array.from`/`ArrayBuffer`/TypedArrays, disabled `eval`/`Function`/`AsyncFunction`/`GeneratorFunction`, and threaded bridged-MCP stdin/stdout timeouts).
  - Enforced host-admin and layer gates across `fc.rlm.ask`, `fc.rlm.decide`/`fc.classify`, `fc.kb.consolidate`, `fc.validations.*`, `fc.tasks.brief`/`validate_output`, and `ref:` reads.
  - Added per-request timeouts (`60s`), owned semaphore permits held across `spawn_blocking` (including `/v1/space/info`), separate per-endpoint/per-caller LRU OAuth rate limiters (`/oauth/register`, `/oauth/authorize`, `/oauth/callback`, `/oauth/token`), trusted-loopback rightmost `X-Forwarded-For` parsing, server-set `oauth_clients.is_static` + active-token-aware eviction, RFC 6749 `redirect_uri` & Basic-auth `+` fixes, bounded OIDC reads, and bearer-bound LRU MCP session tracking.
  - Capped stdio MCP `Content-Length` and newline frames at `4 MiB` with case-insensitive header parsing and resilient `-32700` parse errors.
  - Extended `PreToolUse` / `PostToolUse` config tamper protection across structured file tools (including `apply_patch`), shell tools (covering `.fireclick`, `~/.agents/fireclick`, `>|`, `mv` source/dest, wrappers), and pre/post SHA-256 hash snapshots, and hardened `is_whole_tree_git_stage_or_commit` against shell wrappers and quoted commit messages.

### Fixed
- **Read-Only Drift Hygiene, Registry Isolation & L2 Echo Prevention (`crates/fc-core/src/{store,tasks,sessions,skills,registry}.rs`, `crates/fireclick-cli/src/{runtime,hooks,portfolio,fleet,model_routing,eval_replay,references}.rs`):**
  - Stopped read-only `SessionStart`/`PreInvocation`/`fc_status`/`kb brief` operations from rewriting tracked `.fireclick/entries.jsonl` on anchor drift; skipped redundant `record_session_peer_heartbeat` on read-only `PreToolUse`; prevented `[fc_l2_episode]`/`[fc_guardrail]`/`[fc_anchor_drift]` hook notices from recursively re-extracting as new L2 failure episodes.
  - Fixed unisolated `portfolio.rs` unit test polluting live `~/.agents/fireclick/stores/`, persisted `workspace.root` in `store.db` meta for accurate backfill, wrapped `registry.json` updates in `registry.lock`, wrapped `acquire_workstream_lease` in a savepoint, replaced `sessions.rs::ImmediateTx` with composable `DbConn::immediate_transaction()`, and gated `skills.rs` zero-read stat caching on `!force_watermark`.
  - Normalized `--cli antigravity`/`claude-code` aliases in `fireclick models route`, mapped first-party `codex`/`claude`/`grok` provider-health cooldowns to direct `pi`/`opencode` providers (`openai-codex`/`anthropic`/`xai`), replaced panicking `jiff::civil::date` and UTF-8 slicing in reset-date parsing with fallible parsing, added `sync_all()` + best-effort `model-bands.lock`, switched `fleet kill --remove-worktree` to safe `git branch -d` + pre-Rex registration + strict `sanitize_peer_id`, confined `portfolio` link validation inside workspace root, and sanitized `eval_replay` categories.
  - Updated `fc_batch` MCP schemas (`design`/`review` task kinds, transition properties, remote `reason`), removed unwired `sessions list --model`, enforced `is_plugin_install_dir_path` in `mcp.rs::execute_for_cwd`, and aligned `Commands::Code` `CallerOrigin`.
- **Plugins, CI & Docs Parity (`plugins/pi/index.ts`, `plugins/pi-roam/core.ts`, `plugins/codex/.mcp.json`, `scripts/{release.ts,oxlint-clean-room.mjs}`, `.github/workflows/{ci,release}.yml`, `evals/`, `docs/`, `README.md`, `AGENTS.md`, `skills/grind/SKILL.md`):**
  - Hardened Pi CLI (`runAsyncLauncher` buffer caps + `SIGKILL` escalation + abort listener cleanup, bounded LRU maps, lone-surrogate sanitization, `0o700`/`0o600` spill dir with 24h throttled TTL, complete `buildCliArgsForTool` MCP fallback parity) and Pi Roam (SSH `FIRECLICK_HARNESS`/`FIRECLICK_SESSION_ID` env propagation, 32 KiB stderr diagnostics, `api.memo` fail-open, `band0-apex` fallback guard).
  - Added `.github/workflows/ci.yml`, tightened `release.yml` explicit staging + `bandit.test.ts`, added `verifySkillsSync()` + structural JSON version bumping in `scripts/release.ts`, eliminated same-ms `Date.now()` ESM cache flakes across eval graders, and brought `docs/plan.md`, `docs/architecture.md`, `README.md`, `AGENTS.md`, `references/dag-and-peers.md`, and `skills/grind/SKILL.md` into `Core4` parity.

## [0.13.0]

### Added
- **Default Open-Frontier Cheap Model Routing, Two-Camp Harness Strategy & Multi-Family Critic Ensembles (`crates/fc-core/src/config.rs`, `crates/fireclick-cli/src/{model_routing,main,hooks}.rs`, `plugins/pi/index.ts`, `plugins/pi-roam/core.ts`, `references/model-routing.md`, `skills/{review,delegate,research}/SKILL.md`):**
  - Defaulted bounded roles (`scout`, `verifier`, `executor`, `band3-micro`) to **`open-frontier`** Pareto selection across all allowed installed models — no opt-in required for available cheap open models — while keeping warm top-level threads (`director`, `architect`, `writer`) in-family by default and `--same-family` as a strict fail-closed opt-in override.
  - Added **`harness_camp`** (`"third-party"` for `pi`/`opencode`, `"first-party"` for `antigravity`/`claude-code`/`codex`/`grok`) and Camp-2 external shell-out prioritization favoring **lean `pi -p`** (`--no-session --no-extensions --no-mcp --no-skills --no-context-files`, cutting startup overhead ~2.2× to ~430 ms and base prompt tokens 6.8×; adding `--tools read,grep,find,ls` for critics) over standalone external vendor CLIs when crossing outside the active first-party harness.
  - Added **`critic_panel`** on `RouteRecommendation` (`Critic Ensemble Panel:` in human output) for `--role critic` and `--task security`, pairing the Band-0/1 cross-family `primary` lead with up to 2 distinct-family ultra-cheap `cheap-fast-screen` open critics (`<= auto_cheap_cap_per_1m`) for parallel high-coverage adversarial review.
  - Added user-only `[model_routing].auto_cheap_cap_per_1m` (default `$0.25/1M`, propagated on `route.policy` to Pi and Pi Roam; set `0.0` for strict zero-cost-only mode) so Pi Roam and Pi automatically allow authenticated ultra-cheap models (with an `8×` per-dimension ceiling against billing traps) even under `$0`-marginal subscription parents while still failing closed on expensive metered Band-0/1 models and unpriced candidates.
  - Added `--require-tools` on `fireclick models route` (wired by Pi `/autoroute` and Pi Roam subagent spawning) so tool-enabled coding sessions never switch onto chat-only models.
  - Upgraded `AxisScores::get(Coding)` to blend published agentic `autonomy` + `general` scores when `coding` is absent, added a 10× ultra-cheap Band-1 Pareto tier cushion, and eliminated Band-2-vs-Band-1 Pareto dominance inversions for cost-minimizing bounded roles.

### Fixed
- **Cross-Surface Routing & Policy Hardening (`crates/fireclick-cli/src/{model_routing,fleet}.rs`, `plugins/pi/index.ts`, `plugins/pi-roam/core.ts`):**
  - Prevented `--any-family` from silently disabling mandatory cross-family independence on `--role critic`, `--task security`, or `--stuck-attempts >= 2`, and made explicit `--same-family` strictly fail-closed when no matching-family candidate is eligible (including blocking native Google fallback and `preferred_family` fallback, and failing closed in `fireclick fleet spawn` before creating a worktree).
  - Enforced `auto_cheap_cap_per_1m` (including `cache_write` pricing and the `8×` max-dimension ceiling) consistently across Rust open-frontier routing, `critic_panel`, Pi `/autoroute`, and Pi Roam subagent auto-routing — failing closed on unknown candidate/parent pricing, expensive metered Band-0/1 switches, and omitted wire cap fields.
  - Emitted structured `cooled_providers` on `RouteRecommendation` and filtered cooled providers (with `x-ai`/`xai` canonicalization) prior to canonical-key fallback in both Pi and Pi Roam; parsed `--provider` ahead of `--model` in failure detection and isolated `openrouter` auth failures under `<cli>:openrouter`.
  - Ranked Camp-2 external launches with direct-provider `pi` (`1`) ahead of standalone direct vendor CLIs (`2`), enterprise-cloud `pi` (`3`), and metered OpenRouter `pi` (`4`), and discovered Pi models via `pi --no-extensions --list-models` so broken user extensions cannot wipe routing discovery.
  - Bound `openrouter_id`, `supports_tools` (`Some(true) > Some(false) > None`), pricing, context length, and reasoning metadata atomically to one winning OpenRouter record per canonical key in `fetch_openrouter_models`, and cleared `openrouter_id` when pruning `supports_tools == Some(false)` OpenRouter launches.
  - Fixed `collapse_mistral_zero_minor` across Rust, Pi, and Pi Roam to preserve patch versions (`mistral-5.0.1` no longer collides with `mistral-5.1`).
  - Guarded Antigravity `--catalog-pool` Critic candidate pruning against wiping catalog-only OpenRouter candidates, normalized documented `--provider` aliases (`agy`, `antigravity`, `google-ai-ultra`, `openai-codex`, `x-ai`), and guarded strict `in-family` routes in Pi and Pi Roam against silently crossing families via `openrouter_alternatives`.
  - Scoped `pi` / `opencode` provider failures (`openrouter` vs `pi:<provider>`, including Meta `billing_not_configured` / `error (402)`) and enforced provider-scoped cooldowns without cooling unrelated direct providers on the same multi-provider CLI.

## [0.12.0]

### Added
- **First-Class OpenRouter Model Routing & Pareto Suggestions (`crates/fireclick-cli/src/{model_routing,main}.rs`, `plugins/pi/index.ts`, `plugins/pi-roam/core.ts`, `references/model-routing.md`):**
  - Added `--provider <name>` filtering to both `fireclick models route` and `fireclick models bands` (e.g. `--provider openrouter` ranks top-performing OpenRouter models across all 4 global Pareto bands without Antigravity native hijacking) plus `--any-family` on `fireclick models route` (mutually exclusive with `--same-family` and `--need-alt`, emitting an explicit independence warning when combined with `--role critic`).
  - Added `openrouter_alternatives` (`Top OpenRouter suggestions:` in human output) on `RouteRecommendation` surfacing up to 3 distinct Pareto-optimal OpenRouter leaders in the target band while preserving Law 4 in-family defaults, `[model_routing]` allow/deny rules, cooldowns, and fail-closed cross-family critic independence.
  - Captured `openrouter_id` and `supports_tools` from OpenRouter `/api/v1/models` (bumping `MODEL_BANDS_CACHE_SCHEMA_VERSION` to `3`) and gated OpenRouter launch options / OpenRouter catalog suggestions for tool-requiring agentic roles (`director`, `architect`, `executor`, `scout`, `critic`, `verifier`, `researcher`, `autonomous`) away from non-tool-calling OpenRouter models (`supports_tools == Some(false)`), while preserving direct non-OpenRouter CLIs and pure `writer`/`writing`/`extraction` tasks.
  - Upgraded `plugins/pi/index.ts` (`resolvePiModelFromRoute`) and `plugins/pi-roam/core.ts` (`selectRoamModelChoiceFromRoute`) to walk `[recommended, ...alternatives, ...openrouter_alternatives]` and match exact `openrouter_id` slugs against authenticated pools (`scopedModels` / `getAvailable()`), keeping direct first-party and enterprise/cloud hosts (`github-copilot`, `google-vertex`, `amazon-bedrock`, `azure`) ranked ahead of metered `openrouter`, with mandatory validated policies and the 4-dimension billing guard intact.
  - Enhanced `fireclick models available` and `fireclick models bands` to report per-CLI OpenRouter counts, API key readiness, and `pi(or)`/`pi+or` provider tags.

### Fixed
- **OpenRouter Alias Hygiene, Unified Provider-Qualified Policy & Fail-Closed Critic Independence (`crates/fireclick-cli/src/model_routing.rs`, `plugins/pi/index.ts`, `plugins/pi-roam/core.ts`):**
  - Filtered all `openrouter/<router>` meta-routers (`auto`, `auto-beta`, `auto-code`, `fusion`, `pareto-code`, `bodybuilder`, `free`, and any future `openrouter/*` router slug), rolling `~` aliases, and special routing-suffix variants (`:batch`, `:free`, `:tee`, `:nitro`, `:floor`, `:exacto`, `:extended`, `:online`, `:beta`) across both OpenRouter catalog ingestion and `pi`/`opencode` subprocess discovery.
  - Enforced one shared provider-qualified policy predicate across `route`, `bands`, `available`, Pi CLI, and Pi Roam so `denied_models = ["openrouter/*"]` blocks OpenRouter-backed System-1 classifiers (`typesafe/jev-1.14`), `allowed_models = ["openrouter/*"]` routes cleanly over OpenRouter models, pre-alias deny rules (such as `ergo-1-0`) remain honored after canonicalization, and System-1 classifiers are restricted strictly to non-tool `Band3Micro` extraction/classification tasks.
  - Fixed multi-provider launch sorting across Rust, Pi CLI, and Pi Roam (`same-provider` -> direct first-party -> enterprise hosts like Copilot/Vertex/Bedrock/Azure -> `openrouter` -> other aggregators), and applied canonical key aliases inside strict GA-vs-preview matching (`mistral-large-4.0` beats `mistral-large-4-0-preview`).
  - Made `--role critic` fail closed whenever an explicitly supplied `--current-model` has an unknown or contradictory family (`google/claude-opus-5-6`) and label omitted-parent critic routes `unverified-parent-family` (`achieved_cross_family: false`) instead of `cross-family-alt`.
  - Unified OpenRouter, Epoch AI, and Artificial Analysis canonical keys identically across Rust, Pi Roam, and Pi CLI (`qwen-3-*` -> `qwen3-*`, `mistral-5-0-*` -> `mistral-5-*`, `mistral-large-4-0` -> `mistral-large-4`, `tencent-hy*` -> `hy*`, `amazon-ergo`/`ergo-1-0` -> `ergo`).

## [0.11.0]

### Added
- **Native Pi Roam Automatic Subagent Model Routing (`plugins/pi-roam/{core,worker}.ts`, `model_routing.rs`, `main.rs`):**
  - Intercepts `pi__subagents__tools__spawn` in `ToolTask.beforeTool` (including nested Code Mode calls) whenever `model` is omitted or `null` and populates `{ provider, model, thinking }` before subagent Turn 1 (100% KV-cache safe, zero extra turns, preserving explicit non-null `model` overrides and `FIRECLICK_PI_ROAM_AUTOROUTE=0` opt-out).
  - Added `--cache-only` (zero-network, zero-subprocess `<15 ms` lookup) and `--catalog-pool` (routes across user-allowed cached catalog models for multi-provider harnesses that intersect against their own authenticated models) to `fireclick models route`, expanded JSON `alternatives` from `3` to `12` (keeping human output concise at `3`), and normalized `pi-roam`/`roam` aliases.
  - Intersects Fireclick's Pareto-ranked candidates directly against Pi Roam's live `api.models.getAvailable()` and `api.models.getModel(provider, id)`, prefers parent/direct providers over aggregators, enforces cross-family separation for `critic` roles, avoids accidental cost upgrades on bounded roles, and clamps reasoning levels via `clampThinkingLevel`.
- **Harness-Aware Worker & Verifier Subagent Routing (`crates/fireclick-cli/src/{hooks,model_routing}.rs`, `skills/delegate/SKILL.md`, `plugins/antigravity/rules/AGENTS.md`, `references/model-routing.md`):**
  - Extended `PreToolUse` `advise_subagent_model_route` to bounded `worker`/`executor`/`implementer`/generic subagents and Pi Roam's `pi__subagents__tools__spawn`, scoping in-family roles (`scout`, `verifier`, `executor`) to the active harness CLI with automatic provider-health cooldown failover, keeping cross-family separation for `critic`, and skipping already-affordable Band-1/2 models and legitimate Band-0 `architect`/`director` roles.
  - Upgraded `antigravity_subagent_spec` so Band-1 Google workhorses emit explicit affordable Antigravity `Model` tiers (`Gemini Helium (High|XHigh|Medium|Low)`, `Gemini Hydrogen (...)`, `flash`, `flash_lite`) instead of silently falling back to Band-0 `inherit`, while strictly respecting `[model_routing]` allow/deny lists.

### Fixed
- **Pi & OpenCode Subprocess Discovery Cache Poisoning (`crates/fireclick-cli/src/model_routing.rs`):** Raised `CLI_DISCOVERY_TIMEOUT_MS` from `3_000 ms` to `8_000 ms` and preserved prior cached subprocess model lists (`pi --list-models`, `opencode models`) whenever a fresh probe transiently returns empty for an unchanged binary path and mtime, preventing 4-hour zero-model cache poisoning.

## [0.10.0]

### Added
- **Native Pi Roam Durable-Hooks Plugin (`plugins/pi-roam/`, `fireclick.harness`):**
  - Added pure ESM TypeScript Pi Roam (`v1.12.0+`) plugin (`package.json`, `plugin.json`, `plugin.ts`, `core.ts`, `worker.ts`, `tsconfig.json`, `README.md`) with zero runtime `dependencies` (no `node_modules/` required when staged to `~/.agents/fireclick/plugins/plugins/pi-roam`).
  - Routes `GenerationTask` (`beforeRequest`, `onRunEnd`), `ToolTask` (`beforeTool`, `afterTool`), and `CompactionTask` (`beforeCompact`) through `SessionHarness` + `MachineProcesses` onto the conversation's active `ExecutionEnv`, giving full FireClick parity (L0 brief, Tier-1/Tier-2 skill auto-injection, PreToolUse edit guardrails, PostToolUse symbol-drift notices, compaction resume capsules, and L2 archiving) across both local and remote SSH sessions.
  - Preserves KV-cache stability across tool rounds and live turns via Durable `api.memo(...)` + bounded per-conversation prefix replay, bubbles nested Code Mode notices to the outer tool output, skips aborted/synthetic harness errors in `0 ms`, and bundles `plugins/pi-roam` in `fireclick-plugins.tar.gz` and `fireclick update --from-repo` / `--stage-only` (16-file lockstep release & 7-manifest staged integrity).

### Fixed
- **Unix Process-Group Detachment for Background Workers (`crates/fireclick-cli/src/{hooks,runtime}.rs`):** Detached `worker --after-stop`, `worker --drain-remote-outbox`, and background `skills index` spawns with `.process_group(0)` on Unix so process-group-reaping supervisors like Pi Roam's `MachineProcess` never terminate background extraction or indexing when `fireclick hook pi` exits.
- **Transactional Stop Archival & Generation Fencing (`crates/fc-core/src/{sessions,store}.rs`, `crates/fireclick-cli/src/hooks.rs`):** Enforced atomic `BEGIN IMMEDIATE` generation-ordered L2 archival (`sessions.db::ensure_inline_stop_generation_seq`) paired with atomic `store.db::apply_stop_decisions_atomic` watermark fencing (`session_stop_finalizations`), preventing out-of-order Stop replays from retiring newer unanswered decisions and guaranteeing exact rollback/replay recovery.
- **Zero-Authority-Forgery TurnStart Observation (`crates/fireclick-cli/src/hooks.rs`):** Downgraded deterministic TurnStart correction capture from `EntryKind::Rule` + `Authority::HumanStated` + `always_include: true` to `EntryKind::Fact` + `Authority::AgentObserved` (`always_include: false`, `source_quote: None`, `obs-user-corr-*`), preserving full verbatim context without prefix discarding and adding whole-prompt retraction checking, terminal non-endorsed framing rejection, object-stem alignment, and Unicode character-count/punctuation hygiene.

## [0.9.2]

### Added
- **Single-Owner Fleet Provisioning Seam (`fireclick update --stage-only`):** Added `--stage-only` to `fireclick update` (compatible with GitHub Releases, `--from-repo`, `--plugins-only`, `--check`, `--dry-run`, and `--force`) so fleet/dotfile managers like `tack` can download, SHA-256-verify, atomically stage `~/.agents/fireclick/{bin,plugins}`, and recycle stale local `fireclick mcp` processes while remaining the sole editor of harness config files. Rejects contradictory `--stage-only --harness` combinations and evaluates `health.all_ok` strictly against staged binary/plugins rather than unmanaged harness configs.

## [0.9.1]

### Changed
- **Dynamic Skill Auto-Injection Default (`crates/fc-core/src/config.rs`):** Enabled `[skills].auto_inject = true` by default so cross-harness Tier-1/Tier-2 skill routing activates out of the box without extra config boilerplate (users can still opt out explicitly via `auto_inject = false` in `~/.agents/fireclick/config.toml`; untrusted repo configs remain ignored).

## [0.9.0]

### Added
- **Hidden Skill Catalog Search — Mechanism A (`crates/fc-core/src/skills.rs`, `config.rs`, `references.rs`, `runtime.rs`, `ops.rs`, `registry.rs`, `backend.rs`, `code_mode.rs`, `main.rs`):**
  - Added user-config-only `[skills]` contract (`catalog_dirs`, `auto_inject`, `max_inject_per_turn`, `max_inject_per_session`, `semantic_min_score`) in `~/.agents/fireclick/config.toml` so untrusted repo configs cannot override catalog directories or injection guards.
  - Added persistent mtime-cached SQLite skill catalog index (`~/.agents/fireclick/stores/user/skills.db`) with YAML frontmatter parsing (`name`, `description`, `globs`/`paths`, `tags`), FTS5 + Candle `bge-small-en-v1.5` hybrid search, process-local `SharedCandleEmbedder` weight caching (`< 15 ms` warm), strict precedence (`user_catalog` > `plugin` > ephemeral `workspace`), and `.trash`/`synced`/dotdir exclusion.
  - Exposed first-class `fc_search({ target: "skills", query })`, upgraded `fc.catalog.search(query, { kind: "skill" })` and `fc.skills.read(name, section?)` (with sibling `references/` paths), added `fireclick skills {search,index,list,read}`, enforced host-admin isolation over remote `/v1/space` & `/mcp`, and added `"skills"` index health reporting to `fireclick doctor --json`.
- **Cross-Harness Dynamic Skill Auto-Injection — Mechanism B (`crates/fireclick-cli/src/hooks.rs`):**
  - Added 3-layer dynamic routing across Antigravity, Claude Code, Codex, Grok, and Pi: `SessionStart` workspace stack fingerprinting (cached without blind Turn-0 dumps), `PreInvocation`/`UserPromptSubmit`/`before_agent_start` Tier-2 2-line semantic pointer nudges, and `PostToolUse`/`tool_result` Tier-1 `<skill_context>` full-body injection for deterministic stack/file-glob matches.
  - Enforced session-wide deduplication, manual `SKILL.md` read suppression (preventing skill-reading loops without consuming budget), hard per-turn/per-session caps, compaction re-injection reset, background non-blocking indexing on cold catalogs, and strict trusted-source-only auto-injection.

### Fixed
- **Round 15 Hardening Cleanups (`crates/fc-core/src/store.rs`, `plugins/pi/index.ts`):**
  - Removed the legacy bare-timestamp branch in `Entry::matches_expected_version`, strictly requiring content-addressed `@sha256:` `cas_version_token()` tokens.
  - Hardened Pi's `isPureReadOnlySearchCommand` classifier to reject leading `VAR=value` environment assignments and `env` prefixes.

## [0.8.1]

### Changed
- Merged the `publish-oci` GitHub Actions release job (`linux/amd64` GHCR image) into the `0.8.x` release line so `v0.8.1` ships both all Track 1 + Track 2 changes and the container image in lockstep.

## [0.8.0]

### Added
- **Provider-Health Circuit Breaker & Native Antigravity Model Routing (`model_routing.rs`, `main.rs`, `hooks.rs`):**
  - Added `~/.agents/fireclick/provider-health.json` TTL-bound provider cooldowns (`fireclick models health`, `report-failure`, `clear-failure`, plus automatic `PostToolUse` detection of subscription/billing/quota failures in external CLI outputs). `fireclick models route` automatically skips unhealthy CLIs, logs skipped providers, and falls back to the next healthy cross-family provider.
  - Added natural `--task` aliases (`code`, `coding`, `impl`, `implement`, `ui`, `frontend`, `review`, `verify`), replaced deprecated Codex `-c model_reasoning_effort=...` with `--effort`, added verified read-only critic templates (`codex exec ... -s read-only --no-read-memories -o <out.md> -`, `claude -p ... --allowedTools Read,Glob,Grep -- "<task>"`), and added native Antigravity `invoke_subagent` tier recommendations for non-critic roles.
- **Standalone Critic Briefs & Exact-ID KB / Mechanical Re-anchoring (`ops.rs`, `registry.rs`, `backend.rs`, `code_mode.rs`, `runtime.rs`, `main.rs`):**
  - Added `fireclick brief --role critic [--lens code|security|skeptic|verifier|research]` outputting compact L1 rules + `git diff --stat` + risk-lens verification checklist ready to pipe into `codex exec` or any external critic.
  - Added exact-ID KB fetch (`fc_search({ target: "kb", ids: [...] })`, `fc.kb.get(ids)`, `fireclick kb get <id...>`) and mechanical anchor re-binding (`fc_batch({ reanchor / reanchors })`, `fc.kb.reanchor(id, anchors)`, `fireclick kb reanchor <id> --anchor <spec>...`) that updates anchors on `human_decided` entries without mutating `source_quote` or body.
- **Upgraded Live-Surface Verification & Review Playbooks (`skills/{review,verify,grind,research,delegate}/SKILL.md`, `plugins/*/rules/AGENTS.md`):**
  - Sharpened `"Use when..."` frontmatter triggers across all 5 workflow skills, added concise Tier-1 validation/routing pointers to Antigravity rules and Compact Cheat L0 (`<= 800 B`), and added 5 real-world verification gates (live preview/prod ports & OS-boundary rebuilds, Web UI runtime diagnostics/DOM-churn/Worker CSP/hover/canvas budget, local-vs-CI hook parity, registry/GitHub/PII/host hygiene, and sweep/exhaustion coverage checks).

### Fixed
- **Antigravity Hook Plumbing, Compaction Recovery & Signal-to-Noise (`hooks.rs`, `store.rs`, `sessions.rs`, `plugins/antigravity/hooks.json`):**
  - Added `run_command` and `invoke_subagent` (advisory-only) to Antigravity's `PreToolUse` matcher, added capitalized `"Content"` support to `extract_proposed_edit_content` for `write_file` semantic `Verify` checks, and added O(1) tail-scanned `transcriptPath` `CHECKPOINT` detection + `lastUserInput` parsing so Post-Compaction Hot-Resume Capsules fire reliably on Antigravity compactions.
  - Aligned Antigravity `PreInvocation` mid-turn fast-exit to 0-indexed `invocationNum > 0`, added entry-level remote mount `# Knowledge Brief Delta` delivery, fixed foreign-path `[fc_anchor_drift]` storms (skipping empty path slices, mapping sibling Git worktrees via `git-common-dir`, deduplicating per session), deduplicated `BriefUpdate` by entry ID with word-boundary body caps, eliminated `BriefDelta` `drifted <-> updated` ping-pong via semantic entry fingerprints, and suppressed passive `Stop` extraction on Antigravity subagent transcripts (`0` `USER_INPUT` lines).
  - Preserved concise `human_decided` rule bodies in L0 when anchors drift, cleared surviving `[CONTRADICTION]` tags when one side is withdrawn/superseded, excluded active `session_id` from L2 Historical Session Scout (and stripped temp spill paths from episodes), and tightened `rule-user-corr-*` / `dec-auto-*` capture filters.
- **MCP, `fc_batch`, `fc_code`, Provenance & Graceful Recycle (`backend.rs`, `code_mode.rs`, `mcp.rs`, `runtime.rs`, `store.rs`, `update.rs`):**
  - Rejected unknown keys (e.g. `ops`) and empty no-op `fc_batch` payloads instead of silently returning `DONE`; threaded `recheck_note` through compound stale-task `done`; allowed `<8`-char exact-line/full-prompt verified replies (`"2 yes"`, `"199/ A"`) in `verify_authenticated_prompt_quote`; relaxed `triaged_medium_low` on `low`-only passes; fixed `[fc_baseline_proof]` substring false positives on passing triage notes; stripped TypeScript constructor/call generics (`new Map<string, any>()`) in `fc_code`; added graceful `SIGTERM` in-flight RPC draining in `mcp.rs` and skipped `recycle_mcp_processes` in `update.rs` when the binary SHA-256 is unchanged.
- **Pi Plugin (`plugins/pi/index.ts`):**
  - Routed `tool_result` hooks through `resolveEffectiveCwd`, exempted Pi's native `codemode` from double-compression, cleared stale cached ambient repo paths on directory rename/delete, and stopped purely read-only search commands (`rg`/`grep`/`find`/`ls`) from latching `inferredAmbientRepoRoot`.

---

## [0.7.1]

### Fixed
- **Static Linux musl Linking (`fc-core::projection`):** Invoke Linux `renameat2(RENAME_EXCHANGE)` via `syscall(SYS_renameat2, ...)` (`316` on `x86_64`, `276` on `aarch64`) instead of a glibc-only `renameat2` C wrapper symbol so static `x86_64-unknown-linux-musl` and `aarch64-unknown-linux-musl` release binaries link cleanly.

---

## [0.7.0]

### Changed (Core Architecture v2)
- **Clean Separation of `GlobalUser` vs. Personal Document Workspaces (`fc-core`, `fireclick-cli`):**
  - Unconfigured non-repo directories (such as `$HOME` or scratch folders without `.fireclick/` or an explicit mount) now resolve lazily to `WorkspaceKind::GlobalUser` (`~/.agents/fireclick/stores/user/store.db`) instead of spawning throwaway stores, with passive `Stop` extraction/archival suppressed in `GlobalUser` and `GlobalUser` excluded from `registry.json`. Empty Git repositories now surface active global user memory in `L0` briefs (`has_nonempty_brief_signal`).
  - Added user-only `[mounts."<path>"]` configuration in `~/.agents/fireclick/config.toml` (`backend = "remote"`, `url = "https://..."`, auto-trusted as user-authored config), replacing per-workspace `.fireclick/config.local.toml` remote hacks.
- **Pluggable `ProjectionAdapter` & Obsidian-Free Generic `[docs]` Subsystem (`fc-core::projection`, `fc-core::docs`):**
  - Replaced legacy `git_entries` / `jsonl.rs` and Obsidian-specific `vault.rs` / `render-agent` with a single declarative `[projection]` adapter (`format = "none" | "jsonl" | "markdown"`, `dir = ".fireclick"` default, overridable e.g. `dir = "_agent"`) and `fireclick sync` (bidirectional SHA-256 human-edit import + atomic export, standard Markdown links, zero vendor files, preserving unrelated files in `dir`).
  - Renamed `[vault]` / `fireclick vault` / `fc_vault_*` to generic `[docs]` / `fireclick docs` / `fc_docs_*` / `target: "docs"` / `docs_inbox`, with config-time invariant validation forbidding any overlap between `projection.dir` and `docs.inbox_dir`/`docs.writable_dirs` (preventing agent writes from laundering into `human_stated` projection entries). Projection sync runs strictly on authoritative `LocalBackend` hosts, never on `RemoteSpaceAdapter` clients.
- **Two-Surface `fireclick serve` (`/mcp` vs. `/v1/space`) & Scoped OAuth 2.1 (`serve.rs`, `registry.rs`):**
  - Split `fireclick serve` into two strictly separated endpoints:
    - `POST /mcp` (`scope: mcp`, `AccessProfile::ConsumerPersonal`): workspace-locked 4-tool consumer gateway (`fc_search`, `fc_docs_read`, `fc_batch`, `fc_status`) with post-normalization op authorization (`authorize_op` rejecting `fc_code`, `fc_doctor`, cross-project peeks, and privileged sub-ops), removal of the `X-Fireclick-Client: cli` bypass, and a dedicated non-coding `run_personal_chat_brief()` `[standing_brief]`.
    - `POST /v1/space` & `GET /v1/space/info` (`scope: space`, granted exclusively to RFC 8252 loopback CLI logins or static admin bearer; returns `403 Forbidden` for consumer `mcp`-only tokens): typed `SpaceOpRequest` / `BackendDescriptor` storage-adapter RPC.
  - Added idempotent SQLite `ALTER TABLE` migration for the `scopes` column across `oauth_pending_flows`, `oauth_auth_codes`, and `oauth_tokens` (preserving scopes across refresh token rotation).
- **Uniform `SpaceAdapter` Seam, Transactional `fc_batch`, & Hook/MCP/Pi Parity (`backend.rs`, `mcp.rs`, `hooks.rs`, `ops.rs`, `plugins/pi/index.ts`):**
  - Unified `LocalBackend` and `RemoteSpaceAdapter` behind `SpaceAdapter` across CLI, `mcp-call`, stdio MCP (fixing Antigravity unbound plugin startup via `roots/list` and per-call `cwd`), Pi, hooks, TUI, and `portfolio`, deleting duplicate `serve_remote_proxy_mcp_stream` and circular `backend <-> mcp` imports.
  - Wrapped `fc_batch` mutations inside an atomic SQLite `SAVEPOINT` (and fixed `KbRecord` when running directly on `GlobalUser` to write on `runtime.store` inside active savepoints).
  - Fixed remote hook brief digest deduplication (`remote:<digest>` no longer overwritten by local fingerprints), increased remote hook brief budget to `1,200 ms`, skipped stale local SQLite hook side-effects on trusted remote mounts, and logged remote L2 push errors to `<store_dir>/remote-sync.log`.

---

## [0.6.3]

### Changed
- **Unified Staged Plugin Root for `--from-repo` (`update.rs`):** `fireclick update --from-repo <path>` (used by `scripts/release.ts`) now stages the repo's validated plugin bundle atomically into `~/.agents/fireclick/plugins` and wires all harnesses there instead of pointing live harnesses directly at a mutable source checkout, aligning `scripts/release.ts`, `fireclick update`, and host config managers on one canonical path.
- **Documented Scheduler Ownership Boundary (`AGENTS.md`, `docs/architecture.md`):** Recorded that `fireclick` owns the `fireclick update` CLI and release artifacts, while host configuration managers own periodic background update timers (`launchd`/`systemd`).

---

## [0.6.2]

### Fixed
- **Standalone Codex Marketplace Path Switching (`update.rs`):** When `fireclick update` reconciles Codex against a moved or newly staged plugin root (`~/.agents/fireclick/plugins`), it now removes the stale `fireclick-plugins` marketplace registration before re-adding the new path so standalone machines without `tack` switch cleanly.
- **Monotonic `refs/tags/published` Guard (`release.yml`):** Release workflows now compare SemVer before advancing `refs/tags/published` so out-of-order queued release runs can never move the published channel pointer backwards.

### Docs
- Updated [README.md](README.md) for the public MIT release with zero-toolchain binary bootstrap + `fireclick update` onboarding, corrected harness install instructions, and `v0.6.x` release pipeline details.

---

## [0.6.1]

### Fixed
- **No-Downgrade SemVer Guard (`update.rs`):** `fireclick update` and `fireclick update --check` never treat a newer local build as outdated against an older GitHub Release unless `--version` or `--force` is passed.

---

## [0.6.0]

### Added
- **Single-Channel `fireclick update` CLI (`crates/fireclick-cli/src/update.rs`):**
  - Downloads and SHA-256-verifies the platform binary and versioned `fireclick-plugins.tar.gz` bundle, checks tar archives for unsafe paths before extraction, atomically installs `~/.agents/fireclick/bin/fireclick` and `~/.agents/fireclick/plugins/`, reconciles all detected harnesses (`antigravity`, `claude`, `codex`, `grok`, `pi`) or a `--harness` subset, and recycles stale local `fireclick ... mcp` processes.
  - Supports `--check` (exits `2` when an update or harness repair is needed), `--binary-only`, `--plugins-only`, `--version`, `--from-repo`, `--force`, `--dry-run`, and `--json`.
- **Per-Harness Install Health in `fireclick doctor`:** Offline `fireclick doctor` reports installed binary version, per-harness installation/version status (`ok`/`stale`/`missing`/`broken_symlink`/`not_installed`), and active MCP processes; `fireclick doctor --check-updates` adds an opt-in GitHub Release check.
- **Versioned `fireclick-plugins.tar.gz` Release Asset & 14-File Lockstep:** Added `"version"` to `plugins/antigravity/plugin.json` and `.agents/plugins/fireclick/plugin.json`, published `fireclick-plugins.tar.gz` (+ `.sha256` / `SHA256SUMS` / provenance attestation) in `release.yml`, and simplified `scripts/release.ts` local sync to invoke `fireclick update --from-repo . --force`.

---

## [0.5.4]

### Changed
- **Public MIT Repository & Consolidated `macos-26` `arm64` Release CI:** Retired Intel `x86_64-apple-darwin` CI builds in favor of a single `macos-26` Apple Silicon job with an explicit `otool -L` smoke check verifying both `Accelerate.framework` and `FoundationModels.framework` linkage.

### Fixed
- **Rust 1.101.0 Clippy Compliance:** Resolved `clippy::ifs_as_logical_ops` (`tasks.rs`, `model_routing.rs`), `clippy::unnecessary_lazy_evaluations` (`decision.rs`), and `clippy::bufreader_stdin` (`mcp.rs`, generalizing MCP stream readers to `R: BufRead`).

---

## [0.5.2]

### Security
- **Hybrid Post-Quantum Outbound TLS 1.3 (`X25519MLKEM768`):**
  - Switched workspace `reqwest` from `"rustls"` to `"rustls-no-provider"` and configured `rustls` with `aws-lc-rs` + `prefer-post-quantum` (`std`, `tls12`, zero `ring`).
  - Installed `rustls::crypto::aws_lc_rs::default_provider()` idempotently via `fc_ai::ensure_rustls_pq_provider()` (`std::sync::Once`) at CLI startup and in `build_http_client`, verified by unit test (`kx_groups[0] == NamedGroup::X25519MLKEM768`).

---

## [0.5.1]

### Performance
- **47x–126x Hook & Anchor-Drift Speedup Across Antigravity and All 5 Harnesses (`fc-core`, `fireclick-cli`):**
  - Replaced per-anchor `git rev-parse HEAD` / `git diff` subprocess loops in `mark_drifted_anchors` (`3 × N` spawns = `342` subprocesses / `8.3–11.7s` on this repo) with a pure-Rust `.git/HEAD` reader (`current_head_sha`, `~0.05ms` with fallback to `git rev-parse`), batched `git diff --name-only <old_sha>..HEAD` per unique `old_sha`, and immutable `(HEAD, old_sha)` memoization in SQLite `meta` while preserving sub-millisecond on-disk file and symbol existence checks.
  - Added path-scoped `mark_drifted_anchors_for_paths` for `PostToolUse` file edits (checking only entries anchored to modified `target_paths`) and skipped redundant `git diff` excerpt formatting on hook/brief/status paths (`mark_drifted_anchors_fast`), cutting `PreInvocation` from `11,743ms -> 93ms`, `PostToolUse write_file` from `8,295ms -> 84ms`, `SessionStart` from `9,067ms -> 326ms` warm (`1,336ms` cold), and `fireclick kb check` from `~12,000ms -> 131ms`.
  - Accepted both `invocationNum` and `invocation_num` on Antigravity `PreInvocation` fast-path and avoided redundant `SessionHookState` writes on no-op `inv_num > 1` steps.

---

## [0.5.0]

### Added
- **Diff-SHA Validation Ledger (`validation_runs`) & `Core4` Integration (`0` extra MCP tools):**
  - Added SQLite `validation_runs` storage and deterministic `compute_workspace_diff_fingerprint` (`diff_sha`, `changed_lines`, `changed_source_files`, `touches_high_risk`, `Tier0`/`Tier1`) in `fc-core`.
  - Exposed validation recording & inspection cleanly inside `Core4`: `fc_batch({ validation | validations })` (executed right before `transitions` so recording a validation `PASS` and closing a task is atomic in one call), `fc_status` (`validation_status` with `current_diff_sha`, `current_diff_passed`, `stale_pass`, `needs_validation`), `fc_search({ target: "kb", mode: "brief", role: "critic", lens: "code" | "research" | "security" | "skeptic" | "verifier" })`, and `fc_code` (`fc.validations.{record, status, list}`).
  - Enforces structural invariants by construction: `verdict: "pass"` requires `0 Critical`, `0 High`, concrete non-placeholder `systemic_root_cause` and `data_check_evidence`, and explicit `fixed`/`declined` triage rationale for any `Medium`/`Low` findings; any subsequent edit changes `diff_sha` and automatically marks the prior `PASS` stale.
  - Hard diff-SHA closure gate and bounded (`<= 2`/session) `Stop` hook `[fc_validation_gate]` remain opt-in (`FIRECLICK_EXP_P15_VALIDATION_GATE=1`) after 32-run multi-model factorial screening showed unconditional enforcement on small/medium edits increased latency (`+55%–147%`) and cost (`+65%–123%`) without beating calibrated earned rigor.
- **Upgraded `fc.validation_report.v1` Critic Briefs & Calibrated Mode 1 / Mode 2 Skills:**
  - Upgraded `render_critic_role_brief` (including a new `Research` lens) and mirrored canonical `skills/{review,verify,research,delegate,grind}/SKILL.md` + `references/dag-and-peers.md` across all 6 plugin roots with `<= 2`-round cross-family Band-1 Validator loops, systemic bug-class prevention (sibling-path sweeps), mandatory live data/system-health probes (never mocks alone), and calibrated Mode 1 vs. Mode 2 parallel fan-out thresholds.
- **Phase 15 Anti-Saturation Validation & Parallelism Eval Suite (`evals/items-phase15-validation/`):**
  - Added 4 self-tested (`evals/phase15-validation.test.ts`) adversarial eval items (`p15-systemic-duplicated-guard`, `p15-live-data-health-sqlite-trap`, `p15-research-validator-primary-source`, `p15-parallel-four-modules-invariants`) plus Antigravity `step_update` subagent/tool telemetry in `evals/trace-forensics.ts`.

### Fixed
- **Singular `fc_batch` Key Normalization in `fireclick mcp-call` (`mcp.rs`):** Normalized singular `entry`, `supersede`, `decision`, `task`, `validation`, and `transition` keys inside `invoke_batch_json_with_caller` so Pi and CLI `fireclick mcp-call fc_batch` behave identically to stdio MCP.
- **Free-Text `--task` Fallback on `fireclick models route` (`main.rs`):** Descriptive `--task "..."` strings (e.g. `--task "security validation of policy subsystem"`) now fall back cleanly to prompt-based task routing instead of bouncing with a CLI usage error.

---

## [0.4.3]

### Changed
- **Aligned Remote Streamable HTTP MCP (`fireclick serve`) to a Curated 4-Tool Surface (`RemotePersonal`):**
  - Consolidated `build_remote_tool_schemas` in `crates/fireclick-cli/src/registry.rs` from 11 granular tools down to 4 consumer-friendly tools (`fc_search` [RO], `fc_vault_read` [RO], `fc_batch` [RW], `fc_status` [RO] — or 3 without `fc_vault_read` when vault is disabled; omits `fc_code` JS sandbox on non-coding remote connectors).
  - Updated `fc_search` to default `target` to `"vault"` (searching both Markdown notes and structured memories in one call) whenever a vault is active, added `fc_search` to `TOOL_REGISTRY` (`ReadOnly`), updated `remote_server_instructions` to match the 4-tool surface, and updated `serve.rs` first-call `[standing_brief]` injection so `fc_search(mode="brief")` never double-prepends.

### Fixed
- **Spec-Compliant HTTP `404 Not Found` on Unknown/Expired `Mcp-Session-Id` (`serve.rs`):**
  - Per the MCP Streamable HTTP specification, `fireclick serve` now returns HTTP `404 Not Found` whenever a non-CLI client sends an unrecognized or terminated `Mcp-Session-Id` (for example after a Cosmo container upgrade/restart or `DELETE /mcp`), triggering spec-compliant remote clients to re-`initialize` and refresh `tools/list`.
- **Hardened `scripts/release.ts` Local Channel Sync:** Automatically refreshes Claude Code's cached plugin (`claude plugin marketplace update fireclick-plugins` + `claude plugin update fireclick@fireclick-plugins`) and terminates any local `fireclick ... mcp` process regardless of binary path.

---

## [0.4.2]

### Fixed
- **Prevented `rule_effect: "block"` Self-Lockout Through `KbSupersede` (`fc_batch.supersedes` / `fc_kb_supersede`):**
  - `SkillOp::KbSupersede` in `crates/fireclick-cli/src/backend.rs` previously ignored `freeze_paths`, allowing agents superseding an anchored rule with `rule_effect: "block"` (without `freeze_paths: true`) to unconditionally freeze files they needed to edit in subsequent sessions (caught live on Pi Helium `field-reality/compaction-negative-constraint-survival`).
  - Now applies the same R18 coercion as `KbRecord` (coercing unflagged `block` to semantic `verify` with an explanatory note, preserving `block` when `freeze_paths: true` or when superseding an already-frozen `block` rule), propagates coercion notes into `fc_batch` responses, and documents `freeze_paths` + `rule_effect` semantics on both Rust MCP and Pi `Core4` schemas.
- **Clean Titles for Numbered User Corrections:** Stripped leading numbered-list prefixes (`1. `, `2) `) in `capture_explicit_user_corrections` (`crates/fireclick-cli/src/hooks.rs`) so `"2. NEVER use floating-point..."` records a descriptive title instead of `"2"`.

---

## [0.4.1]

### Fixed
- **Live `fireclick secretary` Lifecycle, Formatting, & Missing-Workspace Hygiene:**
  - Auto-captured `Needs you` decisions are now tagged with `session:<id>` and automatically retired whenever the user replies on the next `TurnStart` (`UserPromptSubmit`) or when a later `Stop` completes in the same session, leaving only the latest unanswered turn's questions open while preserving explicitly opened decisions.
  - Cleaned markdown bold/ellipsis title splitting (`clean_needs_you_title_and_lead` / `truncate_clean_title`) and deduplicated repeated title lines in `format_secretary_human` so multi-sentence `Needs you` items never render dangling `**` or duplicate titles.
  - Filtered deleted or renamed project directories (`!ws_path.is_dir()`) out of `build_secretary_report`.
- **1ms ESM Import Cache Race in Field-Reality Eval Builders:** Appended a random suffix alongside `Date.now()` in `evals/build-field-reality-suites.ts` and regenerated `evals/items-field-reality/*/check.ts` so rapid starter + reference checks never collide.

### Changed
- **Pure `Core4` Alignment Across All Skills, Playbooks, Harness Rules, & `L0` Briefs:**
  - Updated all 12 canonical `skills/*/SKILL.md` (mirrored across all 6 plugin skill roots), `references/*.md`, Antigravity workspace rules, Rust `L0` brief lines, and Pi's cache-pinned Tier-0 contract to reference pure `Core4` (`fc_status`, `fc_search`, `fc_batch`, `fc_code`) with zero retired single-purpose tool names.
- **Pruned Obsolete Pre-`Core4` Local Tool-Surface Builders:**
  - Collapsed `ToolArchMode` to `Core4` (universal default) and `CodeModeHot3` (optional 3-tool comparator), removed the empirically refuted `capfs` module/subcommand, removed dead Rust MCP builders (`build_lazy_l1_cache_tool_schemas`, `build_unhobbled_tool_schemas`, `build_adaptive_k2_tool_schemas`) and dynamic `list_changed` churn, and pruned ~620 lines of obsolete legacy 6/14-tool schemas from `plugins/pi/index.ts`.

---

## [0.4.0]

### Added
- **Universal 4-Action Core (`Core4`: `fc_status` [RO], `fc_search` [RO], `fc_batch` [RW], `fc_code`) Across All 5 Local Harnesses:**
  - Replaced the 5-way harness-specific 6–16 tool surfaces with one session-frozen 4-tool orthogonal core across Claude Code, Codex, Grok, Antigravity, and Pi (`-16%` USD and `-24%` to `-41%` turns vs. prior adaptive default across a 32-run multi-harness bandit; `0/27` errors on `fc_search` and `-25%` to `-47%` Pi USD vs. `Hot3`).
  - Upgraded `fc_status` (`readOnlyHint: true`) with `secretary`, `check`, `doctor`, and `projects` modes; added `fc_search` (`readOnlyHint: true`) across `kb`/`sessions`/`vault`; upgraded `fc_batch` with single-item shortcuts (`entry`, `supersede`, `decision`, `task`, `transition`, `withdraw_id`, `secretary_answer`, `vault_inbox`) backed by full typed sub-schemas.
- **Automated All-Channel Release Sync (`scripts/release.ts`):**
  - Pushing a SemVer release via `node scripts/release.ts [patch|minor|major]` now also rebuilds and atomically installs `~/.agents/fireclick/bin/fireclick`, verifies Antigravity's live symlink, refreshes Grok's plugin install, and terminates stale local `fireclick mcp` processes alongside triggering GitHub Releases + `refs/tags/published` for Cosmo auto-updates.
- **Field-Reality Resilience Defaults (Phases 11–13, verified across `44` live multi-harness runs):**
  - **Ambient-`$HOME` Dynamic Git-Root Routing:** Automatically resolves symlinked `$HOME` / `~/Code` / scratch launches across Rust hooks, Rust MCP (`anchors` & `session-redirects`), and `plugins/pi/index.ts` directly to the active Git repository store (eliminating `$HOME` store pollution; flipped Pi ambient-`$HOME` pass rate `0% -> 100%`).
  - **Post-Compaction Hot-Resume Capsule:** Deterministic symbol-rich compaction resume capsule (`git status --porcelain -uall` + diff-stat, active tasks, open decisions, negative rules) with `0` eager Turn-0 token cost on normal turns (cut unseen Pi compaction holdout cost `-36.0%` and turns `-33.3%`; configurable via `FIRECLICK_EXP_W11_COMPACT_CAPSULE=symbol|compact|off`).
  - **Live Peer-Presence Heartbeat (`active_sessions`) & Overlap Advisories:** Tracks concurrent sibling sessions in SQLite and emits `[fc_active_peers]` / `[fc_peer_presence]` advisories only when another peer is active (`0` bytes solo).
  - **Zero-LLM Organic Capture & Always-Up-to-Date Cross-Project Secretary (`fireclick secretary`):** Deterministic `TurnStart` capture for explicit standing user corrections (`HumanStated` + verbatim `source_quote`), deterministic `Stop` capture of full-context `Needs you` blocks into SQLite, and `fireclick secretary [--all] [answer <project> <id> --answer "..."]`.
  - **`<2 ms` `PreToolUse` Subagent Pareto Cost-Routing Advisory & `fireclick eval replay`:** Advises right-sized models from cached `model-bands.json` when Band-0 scouts inherit expensive models, and generates secret- and path-scrubbed clean-room regression fixtures directly from local L2 friction telemetry (`fireclick eval replay --out <dir>`).
- **Eval & Psychometric Measurement Upgrades (`evals/`):**
  - Added `Pass^3` reliability (`computePassPowK`), Rasch/IRT cell calibration (`estimateCellIrtParameters`), `subagentBand0Inherits` + `postCompactionReReads` trace forensics, and 4 contamination-proof Field-Reality eval suites (`--suite field-reality`).

---

## [0.3.0]

### Added
- **Global User Memory (`~/.agents/fireclick/stores/user/store.db`) & Read-Only Cross-Project Peek:**
  - Activated `--scope user` (`scope: "user"`) for durable cross-project facts, decisions, and monotonic `PreToolUse` guardrails (never exported to repo `.fireclick/entries.jsonl`, damped at `0.72` in hybrid queries and capped at `25%` of L0 brief budget, with local project override shadowing via `overrides:<id>`).
  - Added atomic project registry (`~/.agents/fireclick/registry.json`), read-only sibling peek (`--project <slug>` / `--scope all`, damped at `0.60`), `isolated = true` enforcement, `fc.projects.list()`, `fireclick portfolio --registry`, and lossless `fireclick doctor --prune-empty [--dry-run]`.
  - Exposed `project`, `scope`, `anchor`, and `mode="ref"` consistently across Adaptive MCP (`fc_kb_query`), Pi plugin tool schemas/CLI arg mappers, `fc_code` `SDK_CATALOG`/`CODE_MODE_CORE_DTS`, and `skills/knowledge/SKILL.md`.
- **Crash-Safe External Effects, Typed Worker Output Contracts, & Multi-Scope Remote Portfolio Sync:**
  - Added write-ahead tri-state `pending -> committed | unknown | failed` `ExternalEffectLedger` and `(writer, lease_epoch, op_seq)` SQLite CAS lease fencing (`fc.mcp.effects`, `fc.mcp.reconcile`, `fc.leases.fence`).
  - Added machine-checked `fc.worker_output.v1` JSON `output_contract` compilation and validation (`fc.tasks.validateOutput`) on `all_ready` compiled parallel worker briefs.
  - Added multi-scope remote Streamable HTTP portfolio triage (`fireclick portfolio --remote <url>` and user-only `[portfolio].remotes`).
- **Research Loop & Evaluation Engine Upgrades (`evals/`):**
  - Added 2D **MAP-Elites** Quality-Diversity archive & Pareto frontier, **Failure-Trajectory Insights** clustering, and deterministic **Plateau Strategy Rotation** (`buildMapElitesArchive`, `analyzeFailureInsights`, `detectPlateauAndRotateStrategy`, `proposeWaveBChallengers`) in [evals/bandit.ts](evals/bandit.ts), wired with automatic round-level stream forensics in [evals/parity-runner.ts](evals/parity-runner.ts).
  - Added cheat-proof `--suite global-cross-project` eval suite (staging sibling repos outside the workspace sandbox) and verified `25/25` (`100%`) Fireclick pass rate across Claude Sonnet 5.6, Codex GPT-6.3-Astra, and Pi Helium (`0` MCP/guardrail bounces; `fireclick-p8-default` #1 on the 2D MAP-Elites Pareto frontier).
- **CI Modernization:**
  - Upgraded `.github/workflows/release.yml` off Node 20 (`actions/checkout@v5`, `actions/setup-node@v5`) and added `pnpm exec vp check` gating ahead of build and publication.

### Fixed
- **Structurally filtered `doctor --friction` source-code & FTS query echoes** (`is_friction_source_echo` in `crates/fireclick-cli/src/runtime.rs`) so self-hosted L2 archives surface only genuine runtime guardrail and task-gate bounces.
- **Forwarded `FIRECLICK_*` environment variables into Codex's `[mcp_servers.fireclick]` config** in [evals/parity-runner.ts](evals/parity-runner.ts), eliminating Codex MCP registry sandbox bounces.

---

## [0.2.0]

### Added
- **Unified Async I/O Stack & Strict Workspace Lints:** Migrated HTTP client to `reqwest 0.13` (`rustls`) and SQLite to `sqlx 0.8.6` on `tokio`; added workspace-wide `clippy::pedantic`, `wildcard_enum_match_arm = "deny"`, `fs-err`, `proptest` invariants, and `pnpm` + Vite+ (`vp check`) TypeScript tooling.
- **Dynamic Model Routing, System-1 Classification, & Peer Fleet Control Plane:** Added `fireclick models route` / `bands` (4h config-fingerprinted Pareto cache, System-1 `--prompt` routing), `fireclick classify` / `fc.rlm.decide`, `google/gemini-decision-2` default decision engine, `fireclick fleet` control plane, Pi KV-safe auto-routing, and Director mode.
- **Antigravity Compact Cheat Default & `CodeModeHot3`:** Promoted ~758 B Turn-0 Compact Cheat contract with zero-flag `CodeModeHot3` auto-switch on bridged MCPs or `>= 16` L2 sessions, plus mid-session `# Knowledge Brief Delta` wakeups and `*-worktrees` container collapsing.
- **Bounded Concurrent MCP Fan-Out:** Promoted `fc.mcp.parallel` (up to 16 calls, concurrency 1..8) inside `fc_code`.
- **Human-First Communication & Reliability:** Enforced plain human names, contextual layout, bottom-anchored numbered `Needs you`, macOS `FoundationModels` hard-timeout circuit breaker, multi-workspace isolation, and zero-bounce Claude/AGY lease fixes.

---

## [0.1.1] & [0.1.0]

### Added
- Initial clean-room MIT standalone Rust binary (`fireclick`) and 5-harness plugin suite (**Claude Code**, **Codex**, **Grok**, **Antigravity**, **Pi**) covering **Knowledge** (`L0` + `L1` SQLite FTS5 + pure-Rust Candle `bge-small-en-v1.5` embeddings + optional `bge-reranker-base` cross-encoder + opt-in Git `entries.jsonl` + `L2` redacted `sessions.db` + Obsidian Markdown vault indexing + Claude.ai ZIP import), **Tasks** (`requires`/`uses` DAG, transitive staleness, hard closure gates, `stream` isolation, compiled parallel briefs), **Workflow** (System-1 `DecisionEngine`, `fireclick validate`, `fireclick portfolio`, `fireclick ui`, Streamable HTTP + OAuth 2.1 MCP server), and lockstep SemVer release automation (`scripts/release.ts` + `.github/workflows/release.yml`).
