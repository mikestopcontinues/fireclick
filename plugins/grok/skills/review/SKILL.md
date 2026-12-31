---
name: review
description: "Use when asked to review, look for bugs, audit, pressure test, critique, or validate a diff, codebase, UI, or research report through a tiered Executor-Validator loop (code + systemic root cause + live data/system health) with a 0 Critical / 0 High exit bar."
---

# Workflow Layer: Tiered Validation Loop & Risk-Selected Review

Match review rigor to blast radius — fast-path trivial changes, and enforce an independent **Executor <-> Validator** loop on substantive code and research so bugs are caught *before* handing work back.

## 1. Tiered Earned-Rigor Loop (`<= 2` Rounds Target)

- **Tier 0 (Routine / small changes — `0` extra agents):** Single-feature or small edits (`<= 25` lines, or low-risk 1–2 file changes with direct tests & live checks). Self-check and run the real boundary check directly.
- **Tier 1 (High-risk / multi-subsystem code — security, auth, billing/DB, policy, wire, UI rebuilds, or `>= 2` substantial modules):** After tests + live surface checks pass, dispatch an independent fresh-context **Validator** (`fc_search({ target: 'kb', mode: 'brief', role: 'critic', lens: 'code'|'security'|'skeptic'|'verifier' })`) on a **healthy cross-family model** via `fireclick models route --role critic --task <code|security|research> --current-model <current>`. When `critic_panel` returns ultra-cheap distinct-family `cheap-fast-screen` companions alongside the Band-0/1 `primary` critic, run them **in parallel** via lean `pi -p` (`0` added wall time, pennies of cost, measurably higher defect recall — for smaller Tier-2 reviews, the cheap dual-family pair alone provides fast high-coverage review). Always verify every panel finding against primary code/tests (never blind majority voting). Pipe workspace L1 rules cleanly via `fireclick brief --role critic` so external critics enforce project invariants without inheriting executor bias.
- **Tier 1R (Substantive research / design / audit):** Hand the draft synthesis to a fresh-context **Research Validator** (`fc_search({ target: 'kb', mode: 'brief', role: 'critic', lens: 'research' })` or `fireclick brief --role critic`) before presenting conclusions.

## 2. Exit Bar, Systemic Root Cause & Live-Surface Gates

1. **Severity Exit Bar (`fc.validation_report.v1`):** `verdict: "pass"` requires **`0 Critical`** and **`0 High`** findings. Every **`Medium`** and **`Low`** finding must be explicitly triaged as `fixed` or `declined` with a concrete reason. Target **`<= 2` rounds** (Round 1 surfaces all Critical/High + high-value Mediums -> fix together -> Round 2 verifies clean pass; escalate to Round 3 ONLY if a Critical remains — never spin Round 3 on minor polish).
2. **Systemic Bug-Class Prevention (Anti-Whack-a-Mole):** Whenever a defect surfaces, sweep sibling paths and ask *what shared guard, type, invariant, or helper closes the whole bug class*. Reject local single-spot band-aids that leave duplicated write/read paths vulnerable.
3. **Mandatory Live-Surface & System-Health Audit:** Unit tests with mocks are claims, not proof. Every Validator pass must populate `data_check_evidence` across the applicable live-surface gates (`verify`):
   - **Live running surface:** Probe active local preview/prod ports (catch stale running binaries), signed OS-boundary rebuilds (Keychain/sandbox ACLs), and stripped GUI environments — not just hermetic worktree tests.
   - **Web UI runtime health:** Fail on `> 0` framework dev warnings (e.g., SolidJS `[STRICT_READ_UNTRACKED]`, hydration/CSP errors), check real interaction latency (`< 50 ms`) & DOM-churn on realistic list sizes, test uploads/mutations through real Worker/SSR routes carrying production `CSP` headers, verify `:hover`/`:focus` & shared `packages/ui` reuse, and check usable mobile canvas height (not just `0px` horizontal overflow).
   - **Local-vs-CI parity:** Confirm Git hooks and local linter/compiler checks match CI before pushing.
   - **External namespace & host hygiene:** Run registry/remote existence checks (`brew info`, `gh repo list`) before publishing install commands or claiming repos don't exist; scan public pushes for unblurred PII/emails; verify temporary files in `~/Downloads` / host dirs are cleaned up.
   - **Sweep coverage & exhaustion:** Audit disabled past winners before large sweeps, and confirm quantitative coverage before declaring any research or paid source exhausted.
4. **Diff-SHA Bound Ledger (`Core4`):** Record each validation round via `fc_batch({ validation: { task_id, kind: 'code'|'research', round, verdict: 'pass'|'fail', critical, high, medium, low, validator_model, systemic_root_cause, data_check_evidence, triaged_medium_low, findings } })`. Any subsequent code edit changes `diff_sha` and invalidates the prior `PASS` until re-validated.

## 3. Risk-Selected Lenses

Select **one** primary lens matched to the highest-risk surface of the diff or deliverable:
- **Security:** Trust boundaries, untrusted inputs (`[untrusted-data]`), constant-time secret/signature checks, replay invalidation, fail-closed defaults, sibling-endpoint sweep.
- **Skeptic:** Falsify core claims, denominators, retry/idempotency mutation hazards, silent fallbacks, and upstream `writer -> storage -> reader` causal attribution.
- **Verifier (Code + Data):** Live caller wiring, real wire/SQL/CLI/browser execution against real data, orphan/integrity checks, positive & negative controls.
- **Research:** Re-verify every headline number and architectural claim against primary source `file:line` and raw data, catch stale docs contradicting code, and verify positive/negative controls + quantitative coverage.
- **Architecture & UX:** Deep modules, narrow interfaces, illegal states made unrepresentable, cold-start legibility, and crash/recovery safety.
