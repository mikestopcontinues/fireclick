# Agent Instructions (`fireclick`)

Read [README.md](README.md), [docs/architecture.md](docs/architecture.md), [docs/plan.md](docs/plan.md), and [docs/research/eval-methodology-and-bandit.md](docs/research/eval-methodology-and-bandit.md) first.

## Project Identity & License

`fireclick` is a clean-room, **MIT-licensed** standalone Rust binary and 5-harness plugin suite (`Claude Code`, `Codex`, `Grok`, `Antigravity`, `Pi`) delivering three configurable layers: **Knowledge** (`L0` brief + `L1` facts/decisions/rules + `L2` redacted session archive), **Tasks** (`requires`/`uses` DAG + transitive staleness + hard closure gates), and **Workflow** (System-1 `DecisionEngine` semantic guardrails, path soft-claims, away-human orchestration, and constant-re-entry status reporting).

- Keep the codebase 100% clean-room MIT: never introduce hardcoded user home paths, secrets, PII, or proprietary third-party material. `mikestopcontinues/fireclick` is a **public, MIT-licensed** GitHub repository — verify zero secrets, PII, or hardcoded local paths before every push and release.

## Self-Hosted State (`.fireclick/entries.jsonl`)

This repository dogfoods `fireclick` directly:
- Durable facts, architectural decisions, rules, and cross-session tasks live in [.fireclick/entries.jsonl](.fireclick/entries.jsonl) (synced automatically with `~/.agents/fireclick/stores/` via `fireclick` MCP tools or `target/release/fireclick`).
- When `.agents/plugins/fireclick` (Antigravity) or `plugins/<harness>` is active, `L0` briefs inject automatically at turn start.
- Attach `file:<path>` or `symbol:<path>#<name>` anchors to code-dependent rules and facts, and recheck any `Stale` or drifted entries immediately against `git diff`.

## Engineering & Verification Bar

- **Rust workspace (`edition = "2024"`, `resolver = "3"`):**
  - `unwrap_used`, `dbg_macro`, `todo`, `unimplemented`, and `unused_must_use` are denied workspace-wide. Handle all fallible paths with typed `Result` errors.
  - Keep hook execution non-blocking: `Stop` archives L2 synchronously in `<5 ms` and detaches generative extraction via `fireclick worker --after-stop`; never block Turn 0 on slow CLI subprocesses.
- **Worktree & check discipline:**
  - Develop substantive code changes in an isolated Git worktree (`git worktree add`).
  - Before merging into local `master`, run:
    1. `cargo clippy --workspace --all-targets -- -D warnings`
    2. `cargo test --workspace`
    3. `node --test evals/self-test.ts evals/bandit.test.ts evals/release-workflow.test.ts evals/pi-roam-plugin.test.ts`
    4. Plugin validators when touching `plugins/` (`claude plugin validate --json .`, `grok plugin validate plugins/grok`, `evals/pi-roam-plugin.test.ts` plus `pi-roam plugin check plugins/pi-roam` when installed, and verifying zero hardcoded home-directory paths across `plugins`, `.claude-plugin`, `.agents`, `.grok-plugin`, and `evals`).
  - Rebuild `target/release/fireclick` and update `~/.agents/fireclick/bin/fireclick` when CLI/hook/MCP behavior changes.
  - **All-channel alignment, single-path plugin staging & scheduler ownership boundary:**
    - Keep every Fireclick surface aligned — local binary (`~/.agents/fireclick/bin/fireclick`), staged plugins (`~/.agents/fireclick/plugins`), all 5 local coding harnesses (Claude Code, Codex, Antigravity, Grok, Pi), live local `fireclick mcp` processes, and remote Streamable HTTP `fireclick serve`.
    - `fireclick update` (both from GitHub Releases and `--from-repo <path>`) ALWAYS stages plugins atomically into `~/.agents/fireclick/plugins` and wires all live harnesses to `~/.agents/fireclick/plugins` (never directly to a mutable source checkout), so `scripts/release.ts`, `fireclick update`, and host config managers (`tack`) converge on one canonical path. Fleet/dotfile managers that own harness config wiring (`tack.manifest.json`) can invoke `fireclick update --stage-only` (and `--check --stage-only`) to stage `~/.agents/fireclick/{bin,plugins}` and recycle stale local `fireclick mcp` processes without mutating harness config files.
    - **Host timer / scheduler ownership boundary:** `fireclick` owns the `fireclick update` CLI and release artifacts — it is **not** responsible for host background update timers or schedulers (`launchd`, `systemd`, `dev-updater.ts`, or crontab). Do **not** create, edit, or manage host schedulers from Fireclick sessions; external host/dotfile managers (`tack`) own periodic timers and call `fireclick update`.
    - Whenever making behavioral or tool-surface changes, verify across **all** affected surfaces before shipping (Rust workspace + remote `serve` HTTP tests + Node grader/extension suites + live multi-harness zero-flag evals within quota caps). Once verified user-facing or code/plugin changes land on `master` (never mid-experiment), **always** cut and push a new SemVer release via `node scripts/release.ts patch` (or `minor` for feature waves) — never stop at a bare `git push origin master` when work is done. `scripts/release.ts` bumps all 16 lockstep files, pushes the `vX.Y.Z` tag (triggering `.github/workflows/release.yml` -> GitHub Release + `fireclick-plugins.tar.gz` -> monotonic `refs/tags/published`), builds `fireclick`, and invokes `fireclick update --from-repo . --force` to stage plugins into `~/.agents/fireclick/plugins`, sync all 5 local harnesses, and recycle stale local `fireclick ... mcp` processes.
- **Canonical 5-stage empirical research loop (Markdown-first + Factorial/Subtractive Paired Bayesian Bandit):**
  - Follow [docs/plan.md](docs/plan.md) and [docs/research/eval-methodology-and-bandit.md](docs/research/eval-methodology-and-bandit.md) whenever adding or modifying `Knowledge`, `Tasks`, or `Workflow` capabilities:
    1. **Multi-source ideation:** Triangulate hypotheses from raw `session-*.stdout.log` friction/cache forensics, primary literature & clean-room public benchmarks ([evals/import-public-benchmarks.ts](evals/import-public-benchmarks.ts)), and blind context-reset multi-CLI challenger panels ([evals/work-plugin-distill.ts](evals/work-plugin-distill.ts)).
    2. **Anti-saturation evals & grader hygiene first:** Upgrade saturated suites (`>= 90%`) to `3–4+`-session, `40–100+`-file un-spoon-fed trajectories with out-of-sandbox deterministic `check.ts` graders (stripping fenced code & inline backticks, skipping harness-injected `AGENTS.md`/`CLAUDE.md`/`MEMORY.md`, and proving starter-fail + reference-pass self-tests via `node --test` before spending live tokens).
    3. **Markdown-first + factorial & subtractive arms:** Build a wave-matched `skill-prose-only` baseline first, decompose multi-part mechanisms into isolated + combined factorial arms, and always test **subtractive** arms (evicting eager `L0` prose, extra tools, or default ceremony).
    4. **4-tier screening within `<= 80%` window caps:** Gate on Tier-0 unit/micro-benchmarks -> Tier-1 1-item ground-truth stream/DB smoke -> Tier-2 `node evals/parity-runner.ts bandit --cache-s1 --confirm-blocks <K>` ([evals/bandit.ts](evals/bandit.ts)) with `minBlocks` grace + 1 Wave-B `--resume` refinement -> Tier-3 quarantined unseen holdouts, respecting `~/.agents/fireclick/quota.json` `<= 80%` 5h/7d caps.
    5. **Selective promotion, `L0` compaction & live zero-flag confirmation:** Promote only mechanisms earning holdout accuracy gains or `>= 20%` efficiency wins over *both* `prose-only` and `pN-default` (evicting everything else), compact stacked Turn-0 `L0` text into `0`-eager-token `#anchor` playbooks (`references/*.md`), and run a live **zero-flag** multi-harness confirmation + `fireclick validate` before merging and installing `~/.agents/fireclick/bin/fireclick`.

## Reporting Shape

In user-facing chat, refer to tasks, rules, and decisions by plain human names (never raw internal store IDs unless explicitly requested, or when a rare live/config `undo:` CLI command requires one). End turns that modify state or complete a unit of work in this order — omitting empty sections after `Summary` and always placing **`Needs you` last** (so it lands directly in view at the bottom of the chat while scrolling up reveals deeper context):
- **Summary:** Crisp top-level orientation of what changed and how it was verified, with clickable file links.
- *(Free-form middle, optional)* Headings, lists, tables, or prose explaining *what happened, why, and why it matters* when helpful.
- **Decided (optional):** Only meaningful forks worth surfacing, in readable trade-off prose; include an explicit `undo:` command only for live, external, config, or hard-to-undo actions.
- **Stale (optional):** Clear mechanical drift quietly in the background and fold decision-causing drift into the affected `Needs you` item; list standalone `Stale` only for non-blocking drift that needs human eyes.
- **In progress (optional):** Active work only (running background jobs, open worktrees, unfinished multi-step work); mention queued next-up suggestions only at milestone wrap-ups or when asked.
- **Needs you (ALWAYS LAST when non-empty):** Numbered (`1.`, `2.`, …) open decisions ordered by blast radius — crisp 2–3 line paragraph for simple binary/confirmations, expanding to lettered `A`/`B`/`C` options with `(Recommended)` first and trade-offs when weighing multiple choices, plus what it blocks and exact commands marked *not run* for ask-first external actions (such as destructive remote changes or irreversible external actions).
