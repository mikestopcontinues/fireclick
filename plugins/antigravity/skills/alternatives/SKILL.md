---
name: alternatives
description: "Explore an open-ended problem as testable hypotheses and cheap checks, or compare structurally distinct designs across competing frames and recommend one."
---

# Workflow Layer: Exploring Hypotheses & Comparing Designs

Skip this skill for routine, easily reversible choices with an established pattern (just record the reason and proceed). Use it when a problem lacks a clear shape or a decision is costly to undo.

## Mode 1: Exploring (Fuzzy Problem -> Hypotheses & Cheap Checks)

1. Separate **verified facts and firm constraints** from unproven assumptions (every unproven premise is a hypothesis).
2. Generate 3+ avenues that differ structurally: where the system boundary sits, what the user experiences, how state moves, and **doing less / keeping what already works**.
3. For each avenue, identify the **cheapest safe check or micro-experiment** (~minutes, not days) that could falsify it.

## Mode 2: Comparing Designs (Consequential Choice -> Recommendation)

1. Write **one shared brief**: target outcome, hard constraints, evaluation criteria (evolvability, correctness by construction, operational simplicity, reversibility), and unknowns.
2. Develop genuinely distinct frames (e.g., *smallest safe change*, *clean structural redesign*, *zero-ops user simplicity*). If developed in parallel by subagents, keep them independent until each reports.
3. For every design, state:
   - Dependencies, failure modes, and rollback path,
   - What evidence or benchmark result would prove it wrong,
   - How it will be verified end-to-end.
4. **Raise the strongest counterargument against your favorite**, weigh all options against the brief's criteria, and **make a clear `(Recommended)` pick** (or name the single small experiment needed to break a tie).
