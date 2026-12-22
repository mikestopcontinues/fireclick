---
name: grind
description: "Execute an ambitious task in a code project to a remarkable standard: settle the destination, sustain execution across the task graph until explicit exit criteria are met, and keep improving past the first working version."
---

# Workflow Layer: Sustained Ambitious Execution (`grind`)

Deliver a remarkable result — cohesive as a product, clean in architecture, and economical in code. `grind` layers on top of `orchestrate` (authority & reporting), `tasks` (`requires`/`uses` DAG & monotonic `done_when`), `verify` (claim-layer proof), and `review` (fresh-context critics).

## 1. Settle the Destination First

- Read active `L0`/`L1` context and inspect the codebase yourself; grill the user only on unresolved destination, scope, or quality-bar choices that materially change the outcome, leading with `(Recommended)` options.
- Before locking exit criteria on open-ended or tame asks, apply `reframe` (when the proposed mechanism looks over-constrained) and/or `raise-the-bar` (when the exit bar looks incremental), presenting any scope/direction shift for user approval first.
- Capture agreed invariants as `L1` rules/decisions and decompose the build + verification slices into the `tasks` graph (`fc_batch`) with concrete, falsifiable `done_when` bars so any resumed or compacted session picks up from disk without repeating finished work.

## 2. Sustain Execution Across the Task Frontier

- Use the harness's persistent goal/wake mechanisms where available (honoring `fc_status(mode="wake")` circuit breakers on unattended schedules), and otherwise drive every unblocked `Ready` task to verified completion inside the active session.
- Default to Single Coherent Director (`T0`) in an isolated Git worktree; use compiled `all_ready` worker slice briefs (`delegate`) only across `>= 3` genuinely disjoint subtrees, retaining full ownership of integration and end-to-end verification.
- **Never weaken acceptance criteria (`fc_monotonic_policy`):** Do not edit `done_when` or `verify_cmd` to manufacture a green check; if a criterion proves genuinely unsatisfiable, open a root decision (`fc_batch({ decision: { action: "open", ... } })`) with evidence.

## 3. Push Past the First Passing Check

Treat green unit tests as the baseline, not the finish line. Audit the integrated result across three levels and iterate on the sharpest remaining weakness:

- **Product & UX:** Exercise the real end-to-end flow, cold-start behavior, failure diagnostics, and awkward edge states.
- **Architecture:** Enforce deep modules, narrow interfaces, illegal states made unrepresentable, and zero obsolete compatibility shims.
- **Code & Critics:** Run a fresh-context `review` Critic (`fc_search({ target: "brief", role: "critic" })`) on high-risk or milestone diffs; investigate findings against running code, fix supported defects, simplify wherever deletion improves clarity, and re-verify at the layer of the claim (`verify`) before closing.
