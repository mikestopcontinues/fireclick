---
name: delegate
description: "Use when asked to parallelize, fan out, orchestrate, split work across subagents/worktrees, or choose Mode 1 vs Mode 2 execution — routes executors and cross-family critics via fireclick models route, isolates worktrees safely, and verifies returned claims independently."
---

# Workflow Layer: Mode 1 / Mode 2 Orchestration & Parallel Fan-Out

Maintain **both** execution modes and switch cleanly based on task shape — never burn orchestration overhead on trivial edits, and never serialize independent modules or research avenues that can run in parallel.

## 1. Choosing Mode 1 vs. Mode 2 (+ Calibrated Parallel Fan-Out)

- **Mode 1 — Direct Executor + Targeted Cross-Family Validator:** Use for cohesive small-to-medium edits (including 1–4 small files under ~150 lines where direct execution is 2x faster and ~50% cheaper than subagent spawn overhead). Implement and test directly in your own worktree, then hand high-risk or multi-subsystem Tier-1 diffs to a fast cross-family fresh-context **Validator** (`review`).
- **Mode 2 — Orchestrator-Arbiter + Parallel Fan-Out:** Use whenever work spans **`>= 3` substantial disjoint implementation subsystems** (large modules/packages where parallel execution beats ~45s subagent spawn overhead), **`>= 2` independent long-running research/audit/eval avenues**, or **multi-step deliverables**:
  1. **Stay clean at the arbiter layer:** Plan invariants, own the task DAG (`fc_batch`), judge quality, and toss flawed work back over the line rather than burying the coordinator in low-level file-editing churn.
  2. **Parallelize aggressively where genuinely disjoint & substantial:** Fan out concurrent subagents (up to `5` concurrent workers) for heavy disjoint subsystems (isolated Git worktree per concurrent writer) AND independent read-only codebase/data/web investigations.
  3. **Pair Band-1 Executors with Fast Cross-Family Validators:** Route parallel implementation/research slices to fast Pareto Band-1 Executors (`fireclick models route --role executor`), then dispatch a healthy cross-family Validator (`review`, piping L1 rules via `fireclick brief --role critic` for external CLIs) checking systemic bug-class prevention + live-surface health (`<= 2` rounds target) before accepting.

## 2. Isolation, Directional Leases & Git Hygiene (Non-Negotiable)

- **Separate worktrees & temp dirs:** Every concurrent writer runs in its own Git worktree (`git worktree add`); every live probe uses its own `mktemp -d`.
- **Parent-held directional leases (`director/worker-<n>`):** Acquire task leases in the parent (`owner="director"`) and pass `FIRECLICK_OWNER="director/worker-<n>"` + `FIRECLICK_ROLE="worker"` to children. Ancestor-descendant pairs share the parent lease cleanly while horizontal siblings stay fenced from colliding.
- **Zero worker ceremony & explicit-path staging:** Workers skip `fc_status`, task transitions, and personal memory reads, edit only owned paths, and stage only explicit owned files (`git add <owned-paths>` — never `git add -A` / `git commit -a`).

## 3. Self-Contained Briefs & On-Disk Verification

Every worker brief must state: (1) outcome & verbatim `Done when` command, (2) strict owned paths + out-of-scope paths, (3) shared interface contracts/invariants, and (4) evidence to return (diff/commit SHA + live command output).

**A subagent's report is a claim, not proof:** Inspect `git diff --stat`, run integration + live data-health checks on disk, and pass the merged diff through a fresh-context Validator before calling `finish`.
- **Compiled parallel slice briefs:** Claim disjoint ready slices in one call via `fc_batch({ transition: { id: "all_ready", status: "begin" } })` (or `fireclick task brief all_ready`) for parent-held path leases and compact `<=350`-token zero-ceremony `subagent_brief`s.

## 4. Dynamic Model & Reasoning Selection (`fireclick models route`)

**Never default bounded scouts, implementation workers, or verifiers to Band-0 `inherit`.** Query `fireclick`'s live 4-hour Pareto-band cache instead of guessing static model tiers (Pi Roam auto-routes `pi__subagents__tools__spawn` automatically when `model` is omitted or `null`):
- **Read-only Scouts / Research (`Band 2`):** `fireclick models route --role scout --current-model <current>` — use an explicit Band-2 tier (`flash`/`flash_lite` in Antigravity, `haiku` in Claude Code, `gpt-6-luna` in Codex).
- **Bounded Workers / Verifiers (`Band 1`):** `fireclick models route --role executor --task <code|refactor|research> --current-model <current>` (or `--role verifier`) — use an explicit Band-1 workhorse (`Gemini Helium (High|XHigh)` / `Gemini Hydrogen (High)` in Antigravity, `sonnet` in Claude Code, `gpt-6.1-sol` in Codex).
- **Validators / Critics (cross-family `Band 0`):** `fireclick models route --role critic --task <security|research|code> --current-model <current>` + `fireclick brief --role critic` for external critic CLIs.
- **Architects / Directors / Stuck-loop escapes (`>= 2` failed attempts):** Reserve Band-0 (`inherit` or `--stuck-attempts 2`) for top-level planning, architecture, orchestration, and cross-family stuck-loop escapes (`fireclick models route --role director --current-model <current> --stuck-attempts 2`).
