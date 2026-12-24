---
name: verify
description: "Verify changes at the layer of the claim with real code + live data/system-health probes, positive controls on empty results, and diff-SHA-bound validation before calling work done."
---

# Workflow Layer: Verification Discipline

Never call a task done from code inspection, unwired helpers, or mocked unit tests alone when the claim reaches a live caller, CLI, hook, database, API, UI, or data pipeline.

## Rules

1. **Verify at the layer of the claim (code + live data/system health):**
   - **Library / guard logic:** Verify the guard is wired into every real entrypoint/caller (not just one duplicated path), plus strict compiler/linter checks (`cargo clippy`, `tsc`, `oxlint`) and boundary tests.
   - **Database / state / CLI / HTTP:** Run the real binary/server against a real SQLite/DB or temp workspace (`mktemp -d`), inspect actual rows, orphan counts, HTTP status codes, and stdout/stderr — unit mocks (`Map`, stubs, in-memory fakes) do not prove system health.
   - **Visual / UI change:** Exercise the running app, simulator, or browser with recorded interactions or screenshots; if nothing available can run it, mark the task blocked on the user with exact steps.
   - **Multi-session memory / workflow:** Verify write in Session 1 AND read-back/enforcement in Session 2.
2. **Positive controls for "zero" results:** A check reporting `0 errors`, `0 orphans`, `0 leaks`, or `0 matches` is rejected unless paired with a seeded positive control proving the check catches a real violation.
3. **Baseline proof for alleged pre-existing failures:** Never dismiss a failing check as `"pre-existing"` or `"flaky"` without reproducing that exact failure on unchanged baseline (`git worktree` / `git stash` at `base_sha`).
4. **Diff-SHA-bound validation & concrete `verified_by`:** On Tier-1 diffs (`> 25` lines, `>= 2` non-test source files, or high-risk paths) or substantive research, pair concrete `verified_by` with an independent Validator `PASS` via `fc_batch({ validation: { ... }, transition: { id, status: 'finish', verified_by } })`. Any edit after `PASS` changes `diff_sha` and requires re-validation.
