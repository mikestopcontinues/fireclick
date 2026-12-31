---
name: research
description: "Use when asked to research, investigate, audit, compare, or analyze a substantive technical question — grounds claims in primary code/data evidence, parallel read-only scouts, competing explanations, positive controls, coverage/exhaustion checks, and an independent Research Validator loop."
---

# Knowledge & Workflow Layer: Evidence-Driven Research & Validation

Resolve the question, constraints, and what the answer must enable from existing context (`L0` brief, `L1` entries, `L2` session archive, and live code). Investigate factual gaps directly; ask the user only when a missing value decision changes scope or direction.

## 1. Hold Evidence to Account

- **Running code and raw data beat prose claims:** READMEs, comments, config defaults, and summary docs are claims — not truth. Confirm actual behavior in executing code (`file:line`) and raw data files; where docs and code disagree, prove it with exact citations.
- **Check denominators, sampling, coverage, and positive controls:** Recalculate headline metrics from raw logs/records to catch Simpson's paradox, filtered denominators, survivorship bias, and false zeros (`empirical-analysis#false-zeros`, `empirical-analysis#sampling-and-weights`). Pair every `"0 matches"` claim with a positive control, audit disabled past winners before launching large sweeps, and verify quantitative coverage before declaring any research or paid source exhausted.
- **Causal attribution before blame:** Trace `writer -> storage -> reader` end to end before blaming downstream components (`empirical-analysis#writer-attribution`).
- **Parallelize independent research avenues:** Whenever a substantive investigation spans `>= 2` independent modules, data sources, or hypotheses, fan out concurrent read-only subagent scouts (`delegate`) so evidence gathers in parallel rather than serially.

## 2. Research <-> Independent Validator Loop (`<= 3` Rounds)

For substantive research, audits, or architectural recommendations (skip on trivial 1-fact lookups):
1. Produce a structured draft synthesis citing exact `file:line`, raw data calculations, and competing explanations.
2. Dispatch a fresh-context **Research Validator** (`fc_search({ target: 'kb', mode: 'brief', role: 'critic', lens: 'research' })`, cross-family via `fireclick models route --role critic --task research` + `fireclick brief --role critic` for lean `pi -p` / external CLIs; optionally fan out the `critic_panel` cheap cross-family companions in parallel for broader coverage and adjudicate all claims against primary sources) to audit every claim against primary sources and raw data.
3. Loop any `Critical`/`High` evidence gaps or unverified leaps back to the Researcher, re-verify, and record the clean `PASS` via `fc_batch({ validation: { kind: 'research', verdict: 'pass', critical: 0, high: 0, validator_model, systemic_root_cause, data_check_evidence, triaged_medium_low } })`.

## 3. Recording Durable Findings

- Routine single-fact lookups need `0` persistent records — answer directly with `file:line` citations.
- Record durable findings downstream work relies on as anchored `L1` `fact` entries (`fc_batch({ entry: { ... } })` with `file:<path>` or `symbol:<path>#<Name>`, confidence tag `verified`|`plausible`|`assumed`), and supersede invalidated premises so dependent `uses` tasks flag `stale`.
