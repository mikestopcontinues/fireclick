# Agent Instructions (`fireclick`)

Read [README.md](README.md), [docs/architecture.md](docs/architecture.md), [docs/plan.md](docs/plan.md), and [docs/research/eval-methodology-and-bandit.md](docs/research/eval-methodology-and-bandit.md) first.

## Project Identity & License

`fireclick` is a clean-room, **MIT-licensed** standalone Rust binary and 5-harness plugin suite (`Claude Code`, `Codex`, `Grok`, `Antigravity`, `Pi`) delivering three configurable layers: **Knowledge** (`L0` brief + `L1` facts/decisions/rules + `L2` redacted session archive), **Tasks** (`requires`/`uses` DAG + transitive staleness + hard closure gates), and **Workflow** (System-1 `DecisionEngine` semantic guardrails, path soft-claims, away-human orchestration, and constant-re-entry status reporting).

- Keep the codebase 100% clean-room MIT: never introduce hardcoded user home paths, secrets, PII, or proprietary third-party material.
- **Private origin until release:** `mikestopcontinues/fireclick` is a **private** GitHub repository until release. Push verified commits on local `master` to `origin`; never make the repository public without explicit live user confirmation.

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
    3. `node --test evals/self-test.ts evals/bandit.test.ts evals/release-workflow.test.ts`
    4. Plugin validators when touching `plugins/` (`claude plugin validate --json .`, `grok plugin validate plugins/grok`, and verifying zero hardcoded home-directory paths across `plugins`, `.claude-plugin`, `.agents`, `.grok-plugin`, and `evals`).
  - Rebuild `target/release/fireclick` and update `~/.agents/fireclick/bin/fireclick` when CLI/hook/MCP behavior changes.
- **Canonical 5-stage empirical research loop (Markdown-first + Factorial/Subtractive Paired Bayesian Bandit):**
  - Follow [docs/plan.md](docs/plan.md) and [docs/research/eval-methodology-and-bandit.md](docs/research/eval-methodology-and-bandit.md) whenever adding or modifying `Knowledge`, `Tasks`, or `Workflow` capabilities:
    1. **Multi-source ideation:** Triangulate hypotheses from raw `session-*.stdout.log` friction/cache forensics, primary literature & clean-room public benchmarks ([evals/import-public-benchmarks.ts](evals/import-public-benchmarks.ts)), and blind context-reset multi-CLI challenger panels ([evals/work-plugin-distill.ts](evals/work-plugin-distill.ts)).
    2. **Anti-saturation evals & grader hygiene first:** Upgrade saturated suites (`>= 90%`) to `3–4+`-session, `40–100+`-file un-spoon-fed trajectories with out-of-sandbox deterministic `check.ts` graders (stripping fenced code & inline backticks, skipping harness-injected `AGENTS.md`/`CLAUDE.md`/`MEMORY.md`, and proving starter-fail + reference-pass self-tests via `node --test` before spending live tokens).
    3. **Markdown-first + factorial & subtractive arms:** Build a wave-matched `skill-prose-only` baseline first, decompose multi-part mechanisms into isolated + combined factorial arms, and always test **subtractive** arms (evicting eager `L0` prose, extra tools, or default ceremony).
    4. **4-tier screening within `<= 80%` window caps:** Gate on Tier-0 unit/micro-benchmarks -> Tier-1 1-item ground-truth stream/DB smoke -> Tier-2 `node evals/parity-runner.ts bandit --cache-s1 --confirm-blocks <K>` ([evals/bandit.ts](evals/bandit.ts)) with `minBlocks` grace + 1 Wave-B `--resume` refinement -> Tier-3 quarantined unseen holdouts, respecting `~/.agents/fireclick/quota.json` `<= 80%` 5h/7d caps.
    5. **Selective promotion, `L0` compaction & live zero-flag confirmation:** Promote only mechanisms earning holdout accuracy gains or `>= 20%` efficiency wins over *both* `prose-only` and `pN-default` (evicting everything else), compact stacked Turn-0 `L0` text into `0`-eager-token `#anchor` playbooks (`references/*.md`), and run a live **zero-flag** multi-harness confirmation + `fireclick validate` before merging and installing `~/.agents/fireclick/bin/fireclick`.

## Reporting Shape

End turns that modify state or complete a unit of work with:
- **1–2 line summary** of what changed and what verified it (with file links).
- **Needs you:** Open decisions with your `(Recommended)` option + 1-line reason, what it blocks, and exact commands marked *not run* for any ask-first action (such as making the repository public or publishing a release).
- **Stale:** Any drifted anchors or tasks awaiting recheck (omit if none).
- **In progress:** Active worktrees, background jobs, or next ready tasks (omit if none).
