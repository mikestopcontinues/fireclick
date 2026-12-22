---
name: reframe
description: "Step back from a proposed solution to the underlying outcome, expose hidden assumptions, and compare three structurally distinct approaches before committing. Use at human-reviewed planning or design checkpoints, when evaluating new features or hard-to-undo changes, or when asked to reframe; ask first when borderline, skip for small or settled work, and never pivot direction without user approval."
---

# Workflow Layer: Reframing Solutions & Hidden Assumptions

Challenge the framing before committing to an implementation. Inspect the actual codebase, files, and constraints first so every option is grounded in real code rather than abstract advice.

## When to Use

Both running a reframe and adopting its output are human-gated choices — never pivot agreed direction, architecture, or scope without the user's review:

- **Use directly (for user review):** Explicit requests to reframe or challenge a plan; designing a new feature, architectural shift, or hard-to-undo change; evaluating a proposal that jumps straight to one mechanism; or escaping a stalled approach accumulating workarounds.
- **Ask first:** Borderline mid-sized tasks where stepping back might unlock a cleaner design or might slow down direct execution — ask in one line before pausing to reframe.
- **Skip:** Small, mechanical, easily reversible, or already-settled work.

## Process

1. **Inspect first:** Read the relevant modules, boundaries, and active `L1` decisions/rules.
2. **Restate the underlying outcome:** Separate what must be true for the user/system in 2–3 sentences from the proposed implementation.
3. **Surface 2–3 load-bearing assumptions:** Name unspoken defaults baked into the current framing (timing, layer, data model, ownership, manual step, or trust boundary).
4. **Compare three structurally distinct moves** (differing in architecture/mechanism, never cosmetic parameter tweaks):
   - **Direct (baseline):** The cleanest, strongest version of the conventional path so novelty must earn its keep.
   - **Upstream / dissolve:** Eliminate the condition creating the problem, delete a layer, or move the invariant upstream so the problem shrinks or vanishes.
   - **Non-obvious ("Move 37"):** Invert control flow, exploit an underused property of the runtime/storage/type system, or borrow a proven cross-discipline mechanism (concrete and grounded, never novelty for its own sake).

   For each move, state: **Core mechanism** (files/interfaces), **Assumption rejected** *(Moves 2 & 3)*, **Why it wins**, **Sharpest failure mode**, and **First cheap test** (a fast runnable probe to falsify it before committing).
5. **Recommend honestly:** State in two sentences which move (or hybrid) you recommend and why — picking the Direct baseline plainly whenever it is genuinely strongest.

## Human Review Gate

Stop after presenting the `(Recommended)` choice and wait for the user's decision before mutating code or rewriting an agreed plan (recording an open root decision via `fc_batch({ decision: { action: "open", ... } })` under **Needs you** if unattended while continuing unrelated `Ready` tasks).
