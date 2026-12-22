---
name: verify
description: "Verify changes at the layer of the claim before calling work done: real end-to-end execution, positive controls on empty results, and an honest account of what was not checked."
---

# Workflow Layer: Verification Discipline

Never call a task done from code inspection, unwired helpers, or unit mocks alone when the claim reaches a live caller, CLI, hook, database, UI, or external contract.

## Rules

1. **Verify at the layer of the claim (including live caller wiring):**
   - Library / guard logic -> verify the guard is wired into the real entrypoint/caller before untrusted parsing or side effects, plus strict compiler/linter checks (`cargo clippy`, `tsc`, `oxlint`) and boundary tests.
   - CLI / MCP / Harness Hook -> run the real binary with representative stdin/args in an isolated `mktemp -d` workspace and inspect actual stdout, exit code, and SQLite/JSONL state on disk.
   - Visual / UI change -> exercise the running app, simulator, or browser with recorded interactions or aligned before/after screenshots; if nothing available can run it, mark the task blocked on the user with exact steps rather than substituting code inspection.
   - Multi-session memory / workflow -> verify write in Session 1 AND read-back/enforcement in Session 2.
2. **Positive controls for "zero" results:** A check reporting `0 errors`, `0 leaks`, or `0 matches` is rejected unless paired with a seeded positive control or passing test assertion proving the check catches a real violation.
3. **Baseline proof for any alleged pre-existing failure:** Never dismiss a failing check as `"pre-existing"`, `"flaky"`, or `"unrelated"` without reproducing that exact failure on the unchanged baseline (`git worktree` or `git stash` at `base_sha`) and citing the baseline proof.
4. **Concrete `verified_by` & post-approval edits:** Pass the exact command and observed result (e.g. `node --test — 6/6 pass`) to `fc_batch({ transition: { id, status: 'finish', verified_by } })`, re-verify whenever upstream `uses` drift reopens a `done` task, and re-confirm exact text if any user-approved outbound draft is edited after approval.
