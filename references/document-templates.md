# Document Templates (`document-templates`)

On-demand `#anchor` arcs for durable project Markdown (`fc_search({ target: "ref", query: "document-templates#<anchor>" })` or `fc.ref("document-templates#<anchor>")`). Adapt the arc to the subject, omit irrelevant headings, and leave no empty scaffolding.

## Investigation

Use this arc under `docs/research/<topic>.md` to present evidence, competing hypotheses, and a defensible synthesis:

1. **Question and stakes:** What needs to be understood or decided, what a sound answer enables, and the project boundaries.
2. **Evidence and uncertainty:** Distinguish verified observations (citing source, commit/version/date checked, and recheck trigger) from plausible inferences and untested assumptions.
3. **Competing explanations or approaches:** Make the strongest case for each plausible alternative and name the conditions each depends on.
4. **Comparison and challenges:** Compare alternatives on load-bearing factors; examine counterevidence, failure modes, and what a concrete check can settle.
5. **Synthesis and implications:** State what survives comparison, the current recommendation and its limits, what evidence would overturn it, and any open human decisions.

## Topic

Use this arc under `docs/<topic>.md` for a durable present-state account of one subsystem (history belongs in `docs/logs.md` and Git):

1. **Purpose and boundaries:** What this subsystem owns and where neighboring modules take over.
2. **Current understanding:** How the code behaves today, with concrete interfaces, invariants, and explicit labels on any proposed or assumed behavior.
3. **Constraints and rationale:** Non-obvious reasons the current design fits the project, key tradeoffs, and linked `L1` decision/rule IDs where applicable.
4. **Open questions:** Remaining uncertainties that could affect downstream work and what would resolve them.

## Overview

Use this arc for a `README.md` or executive recommendation leading with the conclusion after underlying accounts are reconciled:

1. **Overview:** Lead with the current state or conclusion, why it matters, and its primary qualification.
2. **Direction and consequence:** State the active approach or recommendation (keeping proposals distinct from implemented or approved choices).
3. **Reasons and tradeoffs:** Present the few load-bearing reasons carrying the conclusion without duplicating full research logs.
4. **Supporting detail and next action:** Map readers to authoritative files with their reading purpose, and state the single next decision or action if one remains.

## Plan

Use this arc under `docs/plan.md` (or `docs/plans/<name>.md`) for multi-step outcomes sized to the work:

1. **Outcome and acceptance:** Current behavior vs. target outcome and observable `Done when` verification criteria.
2. **Constraints and dependencies:** Hard technical/product boundaries, citing authoritative sources and `L1` rule/decision IDs.
3. **Phases and task frontier:** Coherent, independently verifiable increments; keep live task statuses and `requires`/`uses` blockers in one authoritative home (`fireclick` task graph or the plan's task entries).
4. **Verification and unresolved choices:** Claim-layer checks establishing completion, open root decisions (`Needs you`), and unblocked `Ready` work that proceeds independently.
