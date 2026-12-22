---
name: raise-the-bar
description: "Challenge a tame or shallow ask before execution by applying expert depth (primary sources, named methods, external checks) and/or an order-of-magnitude forcing function paired with a hard invariant and an honest floor. Use at human-reviewed planning, evaluation, or exit-criteria checkpoints when an ask settles for incremental or surface-level work; ask first when borderline, skip for small or settled work, and never change target or scope without user approval."
---

# Workflow Layer: Raising the Technical & Product Bar

Raise the standard on the same axis without adding unrelated side quests. Inspect the live codebase, benchmarks, git history, test suite, or primary artifacts first so the upgraded bar rests on real numbers and surfaces.

## When to Use

Never unilaterally escalate scope or rewrite agreed targets without user approval:

- **Use directly (for user review):** Explicit requests to sharpen, deepen, or 10x a task/plan; settling exit criteria before ambitious work (`grind`); evaluating vague or incremental asks (*"make this faster"*, *"clean this up"*, *"add more tests"*); or planning consequential work where surface-level execution would waste the effort.
- **Ask first:** Borderline tasks where raising the bar could unlock major leverage or turn a quick job into a heavier investment — ask in one line first.
- **Skip:** Routine, mechanical, or tightly scoped patches where minimal diff size is the goal.

## Lenses (Apply Either or Both)

### 1. Depth Lens (Right Target, Shallow Ask)
Name the specific engineering/domain discipline, then specify concretely:
1. **Expert moves omitted:** The 2–3 high-leverage checks or structural guarantees a top practitioner would include without being asked.
2. **Rawest primary source:** The ground-truth artifact to inspect directly (running code, wire traces, raw query distributions, primary RFC/spec, git blame) rather than summaries (`research`).
3. **Named methods and tools:** Specific algorithms, profilers, property/fuzz harnesses, or existing project libraries and why each fits.
4. **External pass/fail check:** Claim-layer verification independent of author opinion (`verify`), with explicit pass/fail thresholds.

### 2. Forcing-Function Lens (Tame Target, Local Minimum)
1. **Tame ceiling:** The modest local-minimum tweak the current framing settles for.
2. **Order-of-magnitude lever** (concrete, falsifiable target on the same axis — never feature bloat):
   - **10x–100x metric leap:** Push latency, throughput, memory, token/API cost, or build speed past local tuning.
   - **Radical subtraction:** Delete `50%+` of code, config, schema duplication, or ceremony while preserving 100% of required behavior.
   - **Total systematization:** Turn an entire bug class, endpoint surface, or state space into permanent automated/metamorphic checks.
   - **Exhaustive proof or counterexample:** Formally model-check, property-test, or fuzz core invariants.
3. **Hard invariant:** Non-negotiable guardrail preventing shortcuts (no dropped edge cases, weakened tests, or broken contracts).
4. **Objective proof bar & honest floor:** Concrete benchmark/test proving success, paired with an **honest floor** naming the exact evidence that proves a real physical/architectural ceiling if hit — so execution reports a verified limit rather than faking completion.

## Human Review Gate

Present the proposed bar, hard invariant, and proof check with a clear `(Recommended)` choice and wait for user confirmation before executing against the expanded target (or open a root decision via `fc_batch({ decision: { action: "open", ... } })` under **Needs you** when unattended).
