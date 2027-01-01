---
name: grind
description: "Use when asked to refactor, rewrite, rebuild UI, ship an ambitious feature, or drive a multi-step engineering goal to a remarkable standard: settle the destination, parallelize disjoint slices in Mode 2, sustain execution across the task graph, and close every Tier-1 deliverable through a 0-Critical/0-High Validator loop."
---

# Workflow Layer: Sustained Ambitious Execution (`grind`)

Deliver a remarkable result — cohesive as a product, clean in architecture, and verified at the code + live data/system-health layer. `grind` layers on `orchestrate`, `tasks`, `delegate`, `verify`, and `review`.

## 1. Settle the Destination First

- Read active `L0`/`L1` context and inspect the codebase directly; ask only unresolved destination, scope, or quality-bar questions that materially change the outcome, leading with `(Recommended)` options.
- Before locking exit criteria on open-ended or tame asks, apply `reframe` and/or `raise-the-bar` (getting user approval before shifting scope).
- Record agreed invariants as `L1` rules/decisions and decompose build + verification slices into the `tasks` graph (`fc_batch`) with concrete, falsifiable `done_when` bars.

## 2. Sustain Execution & Parallelize Disjoint Work

- Drive every unblocked `Ready` task to verified completion inside the active session (honoring `fc_status(mode="wake")` circuit breakers on unattended schedules).
- Use **Mode 1** (direct execution + targeted cross-family Validator) for cohesive small-to-medium edits; switch to **Mode 2** (Orchestrator-Arbiter + parallel subagents in isolated worktrees / parallel read-only scouts) when `>= 3` substantial disjoint modules or `>= 2` independent long-running research avenues outweigh subagent spawn overhead (`delegate`).
- **Never weaken acceptance criteria:** Under monotonic acceptance-criteria policy, never relax `done_when` or `verify_cmd` to manufacture a pass; if a bar is genuinely unsatisfiable, open a root decision (`fc_batch({ decision: { action: "open", ... } })`) with evidence.

## 3. Push Past the First Passing Check (Validator Loop)

Treat green unit tests as the baseline, not the finish line:
- **Systemic & Live-Surface Audit:** Sweep sibling code paths for duplicated bug classes, and verify all matching live-surface gates (running ports, Web UI runtime health, local-vs-CI parity, namespace/host hygiene, sweep coverage) rather than mocks alone (`verify`).
- **Independent Validator Loop (`<= 2` rounds target):** Dispatch a healthy cross-family Validator (`review`, `fireclick models route --role critic --task code` + `fireclick brief --role critic` for external CLIs), bounce any `Critical`/`High` defects back to the Executor, triage all `Medium`/`Low` findings explicitly (`fixed`/`declined` with reason), and record the clean `PASS` (`fc_batch({ validation: { ... }, transition: { id, status: "finish", verified_by } })`) before closing.
