---
name: research
description: "Investigate a substantive question through primary code/data evidence, competing explanations, positive controls, and a defensible synthesis."
---

# Knowledge & Workflow Layer: Evidence-Driven Research

Resolve the question, constraints, and what the answer must enable from existing context (`L0` brief, `L1` entries, `L2` session archive, and live code). Investigate factual gaps directly; ask the user only when a missing value decision changes scope or direction.

## Hold Evidence to Account

- **Running code beats claims:** Names, comments, configuration defaults, and prose docs are claims. Confirm actual behavior in the code path that executes, including empty/null/default edge cases (`empirical-analysis#protective-boundaries`); where code and docs disagree, fix or flag the doc.
- **Recheck pre-migration evidence:** Treat findings recorded before a refactor, dependency upgrade, or schema change as stale until rechecked against current `HEAD`.
- **Positive controls on empty results:** Before claiming something `"does not exist"` or has `"0 matches"`, state where you searched and run a positive control proving the query/probe finds a known match (`empirical-analysis#false-zeros`).
- **Causal attribution before blame:** Confirm the suspect writer/component actually produced the observed symptom along `writer -> storage -> reader` (`empirical-analysis#writer-attribution`) before proposing a fix.
- **Compare and try to falsify:** Pit the strongest competing explanations against each other, run small runnable probes or micro-experiments to settle key uncertainties, and delegate bounded read-only sub-investigations only when independent avenues warrant them (`delegate`).

## Recording Durable Findings

- Routine single-fact lookups need `0` persistent records — answer directly with `file:line` citations.
- For findings downstream work will rely on, record an anchored `L1` `fact` (`fc_batch({ entry: { ... } })` with `file:<path>` or `symbol:<path>#<Name>`, `confidence` tag `verified` | `plausible` | `assumed`, counterevidence, and recheck trigger), and write longer syntheses under `docs/research/<topic>.md` using `document` (`fc.ref("document-templates#investigation")`).
- When new evidence overturns a recorded finding, supersede it (`fc_batch({ supersede: { id, title, body, ... } })`) so dependent `uses` tasks automatically flag `stale` for recheck.
