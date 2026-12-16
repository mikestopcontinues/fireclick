# Multi-CLI Clean-Room Work-Plugin Distillation & Consensus Protocol

Implemented in [evals/work-plugin-distill.ts](../../evals/work-plugin-distill.ts) and verified by [evals/work-plugin-distill.test.ts](../../evals/work-plugin-distill.test.ts).

> **Execution Latch:** Never invoked automatically and never scans local directories. Runs only after explicit live user go-ahead via `node evals/work-plugin-distill.ts --plugin-dir <PATH> --confirm-go`.

## Stage 1 — Independent Clean-Room Rephrasing & Placeholder Abstraction (Fresh Context #1)

Each available CLI (`claude`, `codex`, `grok`, `agy`, using its strongest available frontier model and respecting `~/.agents/fireclick/quota.json` `80%` window caps) inspects `--plugin-dir` read-only in a stateless session (`--tools ""` / `--sandbox read-only`) and rewrites the entire functional architecture from scratch in neutral systems-engineering English:

- **Zero verbatim copying:** No sentences, prompt templates, code blocks, identifiers, or comments may be copied from the source plugin.
- **Typed semantic placeholders:** Every organization, team, repository, internal tool/CLI/service, internal URL/domain, ticket prefix, or credential reference is replaced by standardized placeholders (`<ORG_NAME>`, `<TEAM_SLUG>`, `<INTERNAL_MONOREPO>`, `<INTERNAL_ISSUE_TRACKER>`, `<INTERNAL_CODE_REVIEW_TOOL>`, `<INTERNAL_CI_PIPELINE>`, `<INTERNAL_DEPLOYMENT_SERVICE>`, `<INTERNAL_AUTH_PROVIDER>`, `<INTERNAL_DOC_STORE>`, `<INTERNAL_METRIC_SERVICE>`, `<INTERNAL_CLI_TOOL>`, `<INTERNAL_DOMAIN>`).
- **Deterministic post-gate (`verifyCleanRoomRepresentation`):** Scans and scrubs any residual home-directory paths, email addresses, `.internal`/`.corp` URLs, or `--forbidden-terms` before saving clean-room representations to an untracked scratch run folder (`~/.agents/fireclick/distill-runs/`).

## Stage 2 — Context-Reset Top-10 Gap & Leverage Ranking (Fresh Context #2)

A brand-new stateless CLI invocation is launched per harness with **zero access to `--plugin-dir`**. Each model receives only:
1. **`buildCurrentCapabilitiesSnapshot()`:** Everything `fireclick` already ships (including capabilities promoted in prior iterations `1..k-1`, plus `--excluded-slugs` from already-tested arms).
2. **The verified Stage-1 clean-room representations.**

Each CLI outputs a structured JSON ballot ranking its **Top 10 net-new or `>= 20%`-leverage capabilities** (`rank 1..10`, `slug`, `title`, `layer`, `problemSolved`, `cleanRoomMechanism`, `impactScore 1..10`, `complexityScore 1..5`).

## Stage 3 — Weighted Consensus Scoring & Top-20% Selection (`aggregateWeightedVotes`)

1. **Cross-CLI clustering:** Clusters equivalent proposals across ballots by canonical slug and token-Jaccard similarity.
2. **Weighted Borda + leverage + convergence score:**
   $$\text{Score}(C) = \left(1 + 0.12 \cdot (|\text{CLIs}(C)| - 1)\right) \sum_{m \in C} w_m \cdot (11 - \text{rank}_m) \cdot \left(0.75 + 0.06 \cdot \text{impact}_m - 0.04 \cdot (\text{complexity}_m - 1)\right)$$
3. **Top-20% cut & iterative context reset:** Selects the top $\lceil 0.20 \cdot N \rceil$ candidates for Markdown-first + Paired Bayesian Bandit implementation, then advances `--iteration` with an updated `buildCurrentCapabilitiesSnapshot()` so subsequent rounds evaluate remaining gaps against the newly promoted baseline.
