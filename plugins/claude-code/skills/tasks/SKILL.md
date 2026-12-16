---
name: tasks
description: "Manage the cross-session project task graph, blocking dependencies (requires), evidence dependencies (uses), path soft-claims, and hard staleness/closure gates."
---

# Tasks Layer (Cross-Session Frontier & Truth Maintenance)

## Sharp Boundary: Project Graph vs. Ephemeral Harness Todos

- **Intra-turn micro-steps:** Keep using your harness's built-in ephemeral checklist for step-by-step progress inside a single turn.
- **Cross-session project state (`fireclick task` / `fc_task_*`):** Use `fireclick` tasks for outcomes that span sessions, depend on decisions or research findings, coordinate parallel worktrees, or carry an explicit `Done when` bar.

## Compound Bookends & Lifecycle (`begin` -> `finish`)

Statuses: `open` · `in_progress` · `blocked` · `stale` · `done` · `canceled`

- **`requires` (`LinkRelation::Requires`):** Hard ordering prerequisite (another `task` or an open `decision`). A task is **Ready** only when it is `open` and every `requires` target is resolved/done. Never write stub or placeholder code on paths blocked by an open `requires` human decision — leave blocked paths untouched, mark only that task `blocked` (`waiting_on=...`), and execute unblocked `Ready` work.
- **`uses` (`LinkRelation::Uses`):** Premise or evidence link (`fact`, `decision`, or `file`). If an upstream `uses` entry is superseded, withdrawn, or has a drifted code anchor, dependent tasks become `stale` automatically.
- **Fast-path bookends:** Claim and inline context in one call via `fc_task_transition(id="next_ready" | "<id>", status="begin")` (auto-reclaims expired unrenewed leases and deduplicates session file excerpts via `[shown earlier in session: <path>@<sha8>]`). Close via `fc_task_transition(id="<id>", status="finish", verified_by="<cmd + result>", show=["<edited-path>"], chain_next_ready=true)` (returns numbered `read_back`, refreshes verified rule anchors, and chains straight into the next `Ready` task).

## Hard Gates (Enforced in Rust)

1. **No start or finish over open `requires` blockers or un-rechecked `stale` premises** (recheck via `recheck_note` or refresh/supersede the drifted premise first).
2. **Monotonic acceptance criteria:** Never edit or weaken an in-progress task's `done_when` or `verify_cmd` to make `finish` pass; tightening/appending checks is allowed, while changing unsatisfiable criteria requires opening a decision via `fc_decide(action="open")`.
3. **Concrete `verified_by` & scope-bound completion:** Pass observed command evidence (never placeholders or unproven "pre-existing failure" excuses), and transition every completed authorized/overlapping task to `done` (or `blocked` with `waiting_on`) before ending the turn.

## Takeover, Horizon Pre-Answers & Reopened Tasks

- **Crash takeover (`in_progress` or `reclaimable_in_progress`):** Check `git worktree list` and `git branch -a` (or `fc_status(task_id="<id>")`) before taking over an abandoned task so existing worktree commits are integrated rather than rewritten.
- **Conditional Horizon pre-answers:** Link preemptive human answers via `uses` (`fc_decide` with `pre_answer` + `uses`). Auto-consume while all `uses` premises hold; re-open under **Needs you** if any premise drifts or fails.
- **Reopened-from-done repair:** When upstream drift flips a `done` task to `stale` (`[REOPENED FROM DONE]`), repair its code against the new premise, re-run tests, and re-verify before closing.
- **Atomic batching:** Prefer `fc_batch` or `fc_code` to record entries, decisions, and task updates in one turn; partial `fc_task_upsert` preserves existing `requires`/`uses` links unless `replace_links: true`.
- **Typed kinds, multi-project `stream`s, & delayed soak gates:** Pass `kind` (`research`->`decision`->`build`->`verify`), `stream` (isolates sibling peer project queues while absorbing `[fc_live_intake]`/`newly_sourced_ready` tasks), symbolic `fc_batch` `ref`/`blocks` edges, and `not_before_utc` (unlocked once an observed post-window UTC timestamp is cited in `verified_by`). Validate living docs & portfolio triage via `fc_status(mode="validate" | "portfolio")`.

## Harness Notes (Claude Code)
- `TodoWrite` and `TaskCreate` are ephemeral intra-turn checklists; use `fc_status`, `fc_batch`, `fc_task_transition`, and `fc_code` for durable cross-session tasks and worktree claims.
