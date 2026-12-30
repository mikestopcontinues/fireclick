---
name: verify
description: "Use when asked to verify, test, prove, or check that a code, CLI, API, database, or UI change works end to end — enforces real live-surface probes, runtime-health gates, local-vs-CI parity, positive controls on zero results, and diff-SHA-bound validation before calling work done."
---

# Workflow Layer: Verification Discipline

Never call a task done from code inspection, unwired helpers, or mocked unit tests alone when the claim reaches a live caller, CLI, hook, database, API, UI, or data pipeline.

## Core Rules

1. **Verify at the layer of the claim (code + live data/system health):**
   - **Library / guard logic:** Verify the guard is wired into every real entrypoint/caller (not just one duplicated path), plus strict compiler/linter checks (`cargo clippy`, `tsc`, `oxlint`) and boundary tests.
   - **Database / state / CLI / HTTP:** Run the real binary/server against a real SQLite/DB or temp workspace (`mktemp -d`), inspect actual rows, orphan counts, HTTP status codes, and stdout/stderr — unit mocks (`Map`, stubs, in-memory fakes) do not prove system health.
   - **Multi-session memory / workflow:** Verify write in Session 1 AND read-back/enforcement in Session 2.
2. **Positive controls for "zero" results:** A check reporting `0 errors`, `0 orphans`, `0 leaks`, or `0 matches` is rejected unless paired with a seeded positive control proving the check catches a real violation.
3. **Baseline proof for alleged pre-existing failures:** Never dismiss a failing check as `"pre-existing"` or `"flaky"` without reproducing that exact failure on unchanged baseline (`git worktree` / `git stash` at `base_sha`).
4. **Diff-SHA-bound validation & concrete `verified_by`:** On Tier-1 diffs (`> 25` lines, `>= 2` non-test source files, or high-risk paths) or substantive research, pair concrete `verified_by` with an independent Validator `PASS` (`fireclick models route --role critic` + `fireclick brief --role critic` for `codex exec` / external critics) via `fc_batch({ validation: { ... }, transition: { id, status: 'finish', verified_by } })`. Any edit after `PASS` changes `diff_sha` and requires re-validation.

## Live-Surface Gates (Apply All That Match)

1. **Live running surface probe:** Check active local preview/prod ports (catch stale running binaries), signed OS-boundary rebuilds (Keychain/sandbox ACLs), and stripped GUI environments — not just hermetic worktree tests.
2. **Web UI runtime-health gate:** Exercise the running app/browser and fail on `> 0` framework dev warnings (e.g., SolidJS `[STRICT_READ_UNTRACKED]`, hydration/CSP errors); verify real interaction latency (`< 50 ms`) & DOM-churn on realistic list sizes, test uploads/mutations through real Worker/SSR routes carrying production `CSP` headers, confirm `:hover`/`:focus` & shared `packages/ui` reuse, and check usable mobile canvas height (not just `0px` horizontal overflow). If nothing available can run the UI, mark the task blocked on the user with exact steps.
3. **Local-vs-CI parity:** Verify Git hooks and local linter/compiler checks match CI before pushing.
4. **External namespace & host hygiene:** Run registry/remote existence checks (`brew info`, `gh repo list`) before publishing install commands or claiming repos don't exist; scan public pushes for unblurred PII/emails; clean up temporary files in `~/Downloads` / host dirs.
5. **Sweep coverage & exhaustion check:** Audit disabled past winners before launching large sweeps, and verify quantitative coverage before declaring a research/paid source exhausted.
