---
name: review
description: "Run tiered Executor-Validator loops (code + systemic root cause + live data/system health, or primary-source research validation) through risk-selected lenses with a 0 Critical / 0 High exit bar."
---

# Workflow Layer: Tiered Validation Loop & Risk-Selected Review

Match review rigor to blast radius — fast-path trivial changes, and enforce an independent **Executor <-> Validator** loop on substantive code and research so bugs are caught *before* handing work back.

## 1. Tiered Earned-Rigor Loop (`<= 2` Rounds Target)

- **Tier 0 (Routine / small changes — `0` extra agents):** Single-feature or small edits (`<= 25` lines, or low-risk 1–2 file changes with direct tests & live checks). Self-check and run the real boundary check directly.
- **Tier 1 (High-risk / multi-subsystem code — security, auth, billing/DB, policy, wire, or `>= 2` substantial modules):** After tests + live data checks pass, dispatch an independent fresh-context **Validator** (`fc_search({ target: 'kb', mode: 'brief', role: 'critic', lens: 'code'|'security'|'skeptic'|'verifier' })`) on a **fast cross-family Band-1 model** via `fireclick models route --role critic --current-model <current>` (avoid `inherit` heavy reasoning so validation stays fast and cheap).
- **Tier 1R (Substantive research / design / audit):** Hand the draft synthesis to a fresh-context **Research Validator** (`fc_search({ target: 'kb', mode: 'brief', role: 'critic', lens: 'research' })`) before presenting conclusions.

## 2. Exit Bar, Systemic Root Cause & Live Data Health

1. **Severity Exit Bar (`fc.validation_report.v1`):** `verdict: "pass"` requires **`0 Critical`** and **`0 High`** findings. Every **`Medium`** and **`Low`** finding must be explicitly triaged as `fixed` or `declined` with a concrete reason. Target **`<= 2` rounds** (Round 1 surfaces all Critical/High + high-value Mediums -> fix together -> Round 2 verifies clean pass; escalate to Round 3 ONLY if a Critical remains — never spin Round 3 on minor polish).
2. **Systemic Bug-Class Prevention (Anti-Whack-a-Mole):** Whenever a defect surfaces, sweep sibling paths and ask *what shared guard, type, invariant, or helper closes the whole bug class*. Reject local single-spot band-aids that leave duplicated write/read paths vulnerable.
3. **Mandatory Live Data & System-Health Verification:** Unit tests with mocks are claims, not proof. Every Validator pass must populate `data_check_evidence` with real boundary evidence — live SQLite/DB state queries, real CLI/HTTP responses, real log/metric health probes, or primary-source raw data recalculations (with positive & negative controls).
4. **Diff-SHA Bound Ledger (`Core4`):** Record each validation round via `fc_batch({ validation: { task_id, kind: 'code'|'research', round, verdict: 'pass'|'fail', critical, high, medium, low, validator_model, systemic_root_cause, data_check_evidence, triaged_medium_low, findings } })`. Any subsequent code edit changes `diff_sha` and invalidates the prior `PASS` until re-validated.

## 3. Risk-Selected Lenses

Select **one** primary lens matched to the highest-risk surface of the diff or deliverable:
- **Security:** Trust boundaries, untrusted inputs (`[untrusted-data]`), constant-time secret/signature checks, replay invalidation, fail-closed defaults, sibling-endpoint sweep.
- **Skeptic:** Falsify core claims, denominators, retry/idempotency mutation hazards, silent fallbacks, and upstream `writer -> storage -> reader` causal attribution.
- **Verifier (Code + Data):** Live caller wiring, real wire/SQL/CLI execution against real data, orphan/integrity checks, positive & negative controls.
- **Research:** Re-verify every headline number and architectural claim against primary source `file:line` and raw data, catch stale docs contradicting code, and verify positive/negative controls.
- **Architecture & UX:** Deep modules, narrow interfaces, illegal states made unrepresentable, cold-start legibility, and crash/recovery safety.
