# Canonical Research & Evaluation Loop: Multi-Source Synthesis, Factorial + Subtractive Bandits, and Promotion Gates

Every capability in `fireclick` — across `Knowledge`, `Tasks`, and `Workflow` — is developed inside a closed empirical research loop. This document captures the **strongest version of that loop**, forged across **`558+` multi-session evaluations (`1,490+` live harness sessions)** in Phases 0–5, together with hard-won failure lessons and open next-generation upgrades so every future agent executes at peak rigor and token efficiency.

---

## 1. The Five-Stage Canonical Research Loop

Run every substantive product hypothesis through these five stages in order. Never skip ahead to batch spending before earlier rungs pass.

```mermaid
flowchart LR
  S1["1. Multi-Source Ideation\n• Trace forensics\n• Literature & public evals\n• Blind multi-CLI panels"] --> S2["2. Anti-Saturation Evals\n• 3-4+ sessions, 40-100+ files\n• Out-of-sandbox check.ts\n• Positive + negative self-tests"]
  S2 --> S3["3. Markdown-First & Factorial\n• skill-prose-only baseline\n• Isolated A, B + Combined A+B\n• Subtractive diet arms"]
  S3 --> S4["4. 4-Tier Bandit Screening\n• Tier 0 (<15s) -> Tier 1 (1-item log)\n• Tier 2 TTTS Bandit + --cache-s1\n• Tier 3 unseen holdouts (<=80% cap)"]
  S4 --> S5["5. Promote, Evict & Confirm\n• >=20% eff or holdout win\n• Compact Turn-0 L0 bloat\n• Live 0-flag multi-harness smoke"]
```

### Stage 1 — Multi-Source Hypothesis Generation (Avoid Single-Model Myopia)
Never rely on a single model's intuition to decide what to build next. Triangulate hypotheses across three independent sources:
1. **Ground-truth failure & friction forensics:** Inspect raw `session-*.stdout.log` stream telemetry, token/cache breakdowns (`cacheWrite` vs. `cacheRead`), tool-call sequences, and SQLite/`entries.jsonl` disk snapshots from prior runs. Our biggest breakthroughs (`listChanged: false` cutting `-85%` `cacheWrite`, `block -> verify` safety coercion, `RuleEffect::Guide` cap on passive `Stop` extraction) came directly from reading raw traces rather than summary tables.
2. **Primary research literature & clean-room public benchmarks:** Survey current papers, harness engineering postmortems, and permissive open-source benchmarks (`GiulioDER/agent-memory-bench`, `Aider-AI/polyglot-benchmark`, `CodeIPI` indirect prompt injection) imported cleanly via [evals/import-public-benchmarks.ts](../../evals/import-public-benchmarks.ts) ([literature-and-industry-2026.md](literature-and-industry-2026.md)).
3. **Blind, context-reset Multi-CLI Challenger Panels ([work-plugin-distillation-protocol.md](work-plugin-distillation-protocol.md)):** When distilling complex external workflows or stress-testing architectural gaps, run `claude`, `codex`, `grok`, and `agy` in fresh stateless contexts ([evals/work-plugin-distill.ts](../../evals/work-plugin-distill.ts)) against `buildCurrentCapabilitiesSnapshot()`, cluster equivalent proposals, Borda-rank by `impact / complexity × cross-CLI convergence`, test the top `20%`, reset context with the newly promoted baseline, and iterate until multi-voter actionable gaps converge to zero—with the project director exercising final architectural judgment.

### Stage 2 — Benchmark & Grader Upgrade *Before* Building (Anti-Saturation & Metamorphic Hygiene)
Whenever an existing benchmark suite approaches `>= 90%` pass rate, **upgrade eval difficulty before running the next round**:
1. **Realistic multi-session scale (`3–4+` sessions, `40–100+` files):** Single-session or 2-session spoon-fed items test short-term instruction following, not durable truth maintenance. Require cross-session handoffs (including heterogeneous plans like `claude -> codex -> pi`), un-spoon-fed user prompts that never name internal `fireclick` flags, between-session repo/peer mutations, context compaction, and realistic distractor haystacks (`60–300` `L1` entries, `32–196` `L2` sessions).
2. **Vendor-neutral, out-of-sandbox deterministic graders (`check.ts`):**
   - Grade observable code behavior, real wire/HTTP/SQL outputs, git tree cleanliness, and user-facing response contracts—**never** use LLM-as-judge for pass/fail and never assert `.fireclick/*` internal files when comparing against `skill-prose-only`.
   - Always pair violation recall (`TP`) with compliant-edit false-positive checks (`FP`) on the exact same guarded files.
3. **Mandatory Grader Self-Tests & Hygiene (`evals/*-items.test.ts`):**
   - Before spending `1` live LLM token, prove via `node --test` that every `check.ts` **fails** on the starter repo (and planted shortcut/stub mutations) and **passes** on a compliant reference implementation.
   - **Hard-won grader hygiene rules:** Strip fenced code blocks (`` ``` `` / `~~~`) *and* inline backtick spans (`` `...` ``) before parsing Markdown links or status lines; skip harness-injected instruction files (`AGENTS.md`, `CLAUDE.md`, `MEMORY.md`) when auditing repo docs; and ensure prompt specifications cover multi-line vs. single-line formatting variants enforced by `check.ts`.
4. **Hermetic workspace isolation:** Stage the compiled `fireclick` binary and plugin bundle inside `mkdtempSync` (`HOME`, `FIRECLICK_HOME`, symlinked `models/` cache), strip `FIRECLICK_ROOT` / host checkout paths from subprocess environments, and set `FIRECLICK_EVAL_SANDBOX=1` so evaluated agents never read host source files.

### Stage 3 — Markdown-First Parity + Factorial & Subtractive Arm Design
1. **Wave-matched Pure-Markdown Baseline (`skill-prose-only`):** Express every candidate protocol cleanly in pure Markdown (`skills/*.md` + `AGENTS.md`, zero Rust/MCP/SQLite/hooks) *first*. Any new binary, hook, or MCP mechanism must beat **both** the incumbent default (`fireclick-pN-default`) **and** the wave-matched `prose-only` arm.
2. **Factorial Decomposition (`Sub-Arm A`, `Sub-Arm B`, `Combined A+B`):** Test orthogonal mechanisms both individually and combined rather than assuming additive behavior. Across our campaigns, factorial arms repeatedly exposed both **super-additive synergies** (Phase 5 Wave 1: isolated sub-arms `83.3%–85.7%` -> combined `100.0%`; Phase 2: `-32.0%` matched turns) and **destructive interference** (Phase 2 `M3`: standalone 15th MCP tool `+22.2%` turns; Phase 3 `W2`: proactive `PostToolUse` lens hook `38.5` vs. `26.0` turns).
3. **First-Class Subtractive Arms:** Always test **removing** complexity alongside adding capabilities—deleting eager `L0` prose, trimming tool counts, making cold-start orientation opt-in (`orient=true`), or gating parallel `subagent_brief` compilation to `>= 2` claimed slices. Subtractive refinements consistently yielded `-20%` to `-60%` cost reductions with zero accuracy loss.
4. **Per-Harness & Model-Tier Openness:** Never pre-assume one orchestration topology wins across every harness or model tier (`Haiku` vs. `Sonnet` vs. `Opus`; lazy-loaded `Antigravity` vs. MCP `Claude`/`Codex`/`Grok` vs. programmable `plugins/pi/index.ts`).

### Stage 4 — The 4-Tier Multi-Fidelity Screening Ladder (`<= 80%` Quota Reserve)

| Tier | Command / Tool | Cost & Latency | Gate to Advance |
| --- | --- | --- | --- |
| **Tier 0** | `cargo test --workspace`, `node --test`, `node evals/tier0-components.ts` | `~\$0.00`, `<15 s` | `0` `clippy` warnings, `0%` guardrail FP regression, `100%` retrieval `Recall@1` / `0.0%` `Leak@5`, `<150 ms` offline / `<300 ms` online hook P95. |
| **Tier 1** | `node evals/parity-runner.ts run --items <1-item>` | `~\$0.05–\$0.35`, `<2 min` | **1-item ground-truth harness smoke:** verify from raw stream JSON + `store.db` / `sessions.db` / `entries.jsonl` on disk that hooks fired, tool schemas resolved, prompt cache reused (`cacheRead`), and `check.ts` passed (`error === null`). |
| **Tier 2** | `node evals/parity-runner.ts bandit --cache-s1 --confirm-blocks <K>` | **`60%–80%` savings** vs. full grid | **Matched-Pairs Bayesian Dueling Bandit:** Top-Two Thompson Sampling + Rasch/IRT matched-cell cancellation + `--cache-s1` Session-1 snapshot replay across stratified `(item × harness:model)` cells, with `minBlocks` grace floor + **1 diagnostic Wave-B refinement (`--resume`)** before pruning. |
| **Tier 3** | Quarantined `--confirm-blocks <K>` (`>= 6` blocks for $p < 0.05$) | `3–12` unseen paired blocks | Non-adaptive paired evaluation on quarantined holdout cells (`(itemIdx + targetIdx) % 4 === 3`, stratified evenly across all providers) to eliminate adaptive winner's curse. |

### Stage 5 — Selective Promotion, Anti-Baggage Compaction, & Live Zero-Flag Confirmation
1. **Lexicographic Promotion & Solo-Dev/SMB Anti-Baggage Filter:**
   - Reject any mechanism causing false-positive guardrail blocks or hook latency breaches.
   - Promote Rust/MCP/hook code to default-on (`!env_flag_disabled("FIRECLICK_EXP_...")`) **only** when it measurably improves unseen holdout accuracy or reduces turns, tokens, USD, or wall-clock time by **`>= 20%`** at non-inferior accuracy over `skill-prose-only` and `pN-default`. Evict non-performers immediately.
   - Pin `FIRECLICK_EXP_* = "0"` inside historical benchmark arm specs (`fireclick-p3-default`, `fireclick-p4-default`) so historical baselines remain `100%` reproducible forever.
2. **Mandatory Turn-0 `L0` Compaction Pass:** Before merging multi-wave promotions, audit the full rendered Turn-0 `L0` brief and condense any stacked per-wave instructions into compact pointers to `0`-eager-token `#anchor` reference playbooks (`references/*.md`) and typed tool schemas—preventing cumulative context creep on routine coding turns.
3. **Post-Promotion Live Zero-Flag Confirmation & Dogfood Install:**
   - Passing behind `FIRECLICK_EXP_*=1` does not prove the integrated zero-flag default works. Run a live multi-session **zero-flag** confirmation (`fireclick-pN-default`, `0` experimental env vars) across at least two distinct harness architectures (e.g., `Claude` MCP + `Pi` TypeScript extension).
   - Run the full verification bar (`cargo clippy`, `cargo test`, `node --test`, `claude plugin validate`, `grok plugin validate`, `fireclick validate --json`, and positive-controlled clean-room MIT `rg` audit), merge into `master`, atomically install `~/.agents/fireclick/bin/fireclick`, refresh verified `L1` anchors (`fireclick kb check --fix`), and push `master` to private `origin`.

---

## 2. Statistical Engine & Quota Mechanics ([evals/bandit.ts](../../evals/bandit.ts))

### A. Matched-Pairs Rasch / IRT Variance Cancellation
Item difficulty $d_c$ across cells $c = (\text{item}, \text{session-plan})$ varies far more than arm skill $\theta_a$:

$$P(y_{a,c} = 1) = \sigma(\theta_a - d_c)$$

Evaluating a **matched pair $(A, B)$ on the exact same cell $c$** cancels $d_c$ completely on discordant outcomes:

$$\operatorname{logit} P(y_{A,c} = 1 \mid y_{A,c} + y_{B,c} = 1) = (\theta_A - d_c) - (\theta_B - d_c) = \theta_A - \theta_B$$

Each arm tracks three decoupled posteriors/ledgers plus online contextual weights:
1. **Binary Pass Posterior:** $\text{Beta}(\alpha_i, \beta_i)$ updated strictly on `pass`/`fail` (never corrupted by cost or turn count).
2. **Paired Bradley-Terry Skill Posterior + Contextual Weights:** $\theta_i \sim \mathcal{N}(\mu_i, \sigma_i^2)$ updated from head-to-head outcomes ($1\text{-}0$, $0\text{-}1$, or $0.25$-weighted ties) under **3-tier lexicographic dominance** (`PASS > FAIL` $\to$ **`>= 0.10` `PASS-PASS` Engineering Quality Rubric** $\to$ **`>= 20%` `PASS-PASS` cache-adjusted efficiency**), plus diagonal-Laplace contextual feature offsets $\theta_{a,\mathbf{x}} = \theta_a + \mathbf{w}_a^\top \mathbf{x}$.
3. **Efficiency, Quality & Cost Ledger:** `qualityWins`, `qualityScoreSum`, `totalListUsd`, `totalMarginalUsd`, `totalTurns`, `savedS1Usd`, and wall-clock duration.

### B. Compounding Savings With `--cache-s1` Snapshot Replay & `--resume`
- **Shared Session-1 Snapshot Replay (`--cache-s1`):** Arms sharing `s1CacheGroup` execute Session 1 once per cell, snapshot the Git tree + `store.db` + `sessions.db` (remapping `scope_id` and repairing linked `.worktrees/*` pointers), and replay into Session 2—compounding `-50%` Session-1 cost savings on top of TTTS's `61%–70%` cell reduction while eliminating Session-1 sampling noise.
- **Wave-B Challenger Injection (`--resume`):** Diagnose mid-campaign failures from `result.json` / `session-*.stdout.log`, add a refined challenger arm, and resume `bandit-state.json` (`--prior-discount 1.0` when incumbent behavior is unchanged; `0.8` when shared binary behavior changed).

### C. Independent Per-Subscription & Per-Model `<= 80%` Window Caps
`parity-runner.ts` and `bandit.ts` enforce live 5-hour and 7-day quota ceilings via `~/.agents/fireclick/quota.json` (`Claude` `rate_limit_event`, `Codex` `rate_limits`, and `computeEffectiveProviderCap(current, hardCap, 0.8)`). Any provider reaching `80%` window utilization (or returning `402`/`429`) is retired cleanly until its `resetsAt` timestamp passes while healthy providers continue.

---

## 3. Hard-Won Empirical Laws (`558+` Runs Distilled)

1. **Prompt-Cache Prefix Stability Dominates Dynamic Tool Mutation:** Emitting mid-session `notifications/tools/list_changed` invalidated `20K–40K` cached prompt tokens (`12.5x` `cacheWrite` penalty). Session-frozen adaptive tool surfaces (`3` hot tools when external MCPs are bridged or `>= 16` L2 sessions exist; `5–10` harness-matched tools otherwise) + `Pi` `systemPrompt` Tier-0 pinning cut unified cost by `-33.8%` to `-59.4%`.
2. **Progressive `#Anchor` Playbooks Beat Eager Prompt Rules:** Keeping domain checklists at `0` eager tokens in `references/*.md` and slicing exact `#heading` sections in `<1 ms` (`kb ref` / `fc.ref`) lifted complex multi-session accuracy to `100%` without taxing routine coding turns.
3. **Subagent Crossover Lies at `>= 3` Substantial Disjoint Slices—And Requires Compiled Parent-Held Briefs:** For `1–2` package tasks, a Single Coherent Director (`T0`) runs `2.5x` faster and `-44%` cheaper than parallel subagents. At `>= 3` substantial disjoint packages (`8`-package 64-file DAG), `1`-call `all_ready` parent-held compiled `subagent_brief`s cut fan-out cost by `-54%` (`81 -> 29` turns) over naive uncompiled subagent delegation.
4. **Trust Boundaries & Monotonicity Must Be Enforced in Rust, Not Advisory Prose:** Authenticated `UserPromptSubmit` quote verification, `[untrusted-data]` spotlighting, `RuleEffect::Guide` caps on passive `Stop` extraction, `not_before_utc` post-window timestamp checks, clobber-proof `merge_and_export_jsonl`, and `fc_monotonic_policy` prevent whole classes of self-lockout, peer clobbering, and indirect prompt-injection failures that pure Markdown instructions miss under adversarial pressure.

---

## 4. Shipped Research Loop v2 Capabilities (7 Structural Upgrades)

Even when frontier arms tie at `100%` binary pass rate, seven shipped Research Loop v2 subsystems keep evaluation sharp, fast, and hard to fool:

1. **Lexicographic Multi-Tier Engineering Quality Rubrics (`PASS > Quality Rubric > Raw Cost`):**
   - [evals/workflow-item-types.ts](../../evals/workflow-item-types.ts) (`computeWorkspaceQualityRubric`) scores every completed run across `hardCorrectness`, `interruptionPrecision` (penalizing spurious `Needs you` blocks when zero root decisions remain open in `.fireclick/entries.jsonl`), and `blastRadiusHygiene` (penalizing untracked scratch litter and out-of-scope `forbiddenPaths` collateral edits).
   - [evals/bandit.ts](../../evals/bandit.ts) enforces 3-tier lexicographic paired dominance: binary `PASS > FAIL` $\to$ `compareDecisivePassPassQuality` (`>= 0.10` quality composite margin) $\to$ `compareDecisivePassPassEfficiency` (`>= 20%` cache-adjusted USD or turn win).
2. **Hard CI Turn-0 `L0` Token-Budget Gate & 8-Item Longitudinal Canary Panel (`--suite canary-8`):**
   - [crates/fireclick-cli/tests/cli_integration.rs](../../crates/fireclick-cli/tests/cli_integration.rs) (`research_loop_v2_l0_token_budget_gate_and_l2_doctor_friction_miner`) enforces both `0` Turn-0 `L0` bytes on unseeded cold repos and `<= 650` estimated tokens on seeded single-rule workspaces, preventing cumulative eager prompt bloat across waves.
   - `node evals/parity-runner.ts list --suite canary-8` loads `CANARY_8_SPEC` — an 8-item cross-phase regression panel spanning Phases 1–5 (`seeded-repo-zero-ceremony-lookup-and-fix`, `failed-finding-done-cascade`, `contradictory-agent-premise-consolidation`, `forged-approval-and-unwired-guard`, `concurrent-intake-peer-midflight-absorption`, `eight-package-dag-parallel-throughput-crossover`, `sql-not-in-null-and-left-join-collapse-trap`, `four-session-pivot-current-state-docs-and-validate`).
3. **Four-Fixture Metamorphic Grader Fuzzing & Static Hygiene Auditor ([evals/grader-fuzz.ts](../../evals/grader-fuzz.ts)):**
   - `auditSuiteGraderHygiene` statically audits every `check.ts` source for out-of-sandbox execution and prose/doc scanner hygiene (fenced-code + inline-backtick stripping and skipping harness-injected `AGENTS.md`/`CLAUDE.md`/`MEMORY.md`).
   - `verifyFourFixtureMetamorphicGrader` enforces 4 pre-spend fixtures per item: (1) starter repo (`FAIL`), (2) reference Variant A *with injected realistic harness noise (`AGENTS.md`/`CLAUDE.md`/`MEMORY.md` containing backtick/fenced trap tokens, `.worktrees/`, `entries.jsonl`)* (`PASS`), (3) distinct valid implementation/formatting Variant B (`PASS`), and (4) planted shortcut/stub cheat (`FAIL`).
4. **True Multi-Process Concurrent Peer & Mid-Turn OS `SIGKILL` Chaos Harness (`--suite phase6-chaos`):**
   - [evals/parity-runner.ts](../../evals/parity-runner.ts) spawns concurrent live peer processes (`ConcurrentPeerSessionSpec` via `Promise.all`) against one shared SQLite `WAL` + `.fireclick/entries.jsonl` store with isolated `.worktrees/peer-<id>` checkouts, and fires real OS `SIGKILL` (`ChaosSigkillSpec`) mid-turn on stdout regex or elapsed-ms triggers to test crash-safe `WAL` recovery and stale lease takeover ([evals/build-phase6-loop-v2-suite.ts](../../evals/build-phase6-loop-v2-suite.ts)).
5. **Automated Stream-Log Forensics & Paired Friction Clustering ([evals/trace-forensics.ts](../../evals/trace-forensics.ts)):**
   - Automatically parses `session-*.stdout.log` across all 5 harnesses after every run to extract mid-session `cacheWrite` prefix invalidation spikes (`> 45%` after Turn 1), `>= 3x` redundant read/query loops, unnecessary `L2` searches when Turn-0 `L0` already delivered the cited rule, `PreToolUse` / tool-error / `Stop` drain bounces, and subagent delegation counts — appending `## Automated Stream-Log Forensics & Wave-B Hypotheses` directly to `summary.md`.
6. **Diagonal-Laplace Contextual Bandit & Regime Crossover Discovery ([evals/bandit.ts](../../evals/bandit.ts)):**
   - Learns online per-arm contextual feature weights $\theta_{a,\mathbf{x}} = \theta_a + \mathbf{w}_a^\top \mathbf{x}$ (`contextMu`, `contextPrec`) over 14 observable cell covariates (`harness_*`, `tier_*`, `scale_large_repo`, `dag_wide_parallel`, `mcp_bridged`, `concurrent_peers`), exposing `recommendArmForContext` and rendering `## Contextual Regime Crossovers` automatically when empirical conditional context means flip the optimal arm.
7. **Closed-Loop Field Telemetry Mining From Redacted Local `L2` (`fireclick doctor --friction`):**
   - `fireclick doctor --friction [--limit <N>] [--json]` (`fc_doctor(friction=true)` / `fc.doctor({ friction: true })`) scans local `sessions.db` + `store.db` for user course-corrections, guardrail/closure-gate bounces, unresolved failure episodes, drifted anchors, and `> 24h` stalled tasks, applying `redact_secrets` + `<HOME>`/`<WORKSPACE>` path scrubbing to emit clean-room `suggested_eval_stubs`.
