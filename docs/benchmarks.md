# `fireclick` v1 Evaluation & Parity Benchmarks

`fireclick` v0.1.0 was evaluated incrementally across two tiers:
1. **Tier-0 Component & System-1 Decision Benchmark (`evals/tier0-components.ts`):** Deterministic, embedding, and System-1 decision-model micro-benchmarks covering `PreToolUse` semantic diff guardrails (20 paired edits), multi-domain retrieval (60 entries across 6 domains, 12 queries), and task-graph/`entries.jsonl` truth maintenance (10 invariants).
2. **Multi-Session Matched-Pairs Parity & Ablation Campaigns (`evals/parity-runner.ts`):** 78 end-to-end multi-session runs (`0` runner errors) across 18 real tasks (6 workflow items, 6 real-code repository items, and 6 non-Git vault items) comparing `fireclick` (`offline` and `jev-1.14`), plain Markdown instructions (`markdown-only`), and the reference TypeScript `@fabrikit/knowledge` plugin (`fabrikit-baseline` advisory default and `fabrikit-enforce-guardrails` static path-freeze mode).

## Cost-Optimized Evaluation Methodology

`evals/parity-runner.ts` combines three variance-reduction and cost-control techniques:
- **Shared Session-1 Snapshot Replay (`--cache-s1`):** Arms sharing identical Session-1 write behavior (`fireclick-offline`, `fireclick-jev`, `fireclick-gemini-decision`) execute Session 1 once per item and replay the exact post-Session-1 Git working tree, `.fireclick/entries.jsonl`, SQLite `store.db`, and `sessions.db` (re-keying project scope IDs across ephemeral sandboxes) into Session 2. Across the 18 blocks, `--cache-s1` skipped 18 redundant Session-1 executions (`~50%` S1 savings on paired arms) while eliminating Session-1 sampling noise from Session-2 comparisons.
- **Matched-Pairs Control Variates & Exact Sign Tests:** Every arm is evaluated on the exact same item blocks and heterogeneous session plans (`claude:claude-sonnet-5-5 -> pi:openai-codex/gpt-6.2-sol` on Campaign A; `pi:google/gemini-3.8-flash -> pi:openai-codex/gpt-6.2-sol` on Campaign B), reporting Wilson 95% score intervals, Jeffreys 95% credible intervals, control-variate standard errors, and anytime-valid confidence sequences.
- **Total Campaign Cost:** All 78 multi-session runs completed with `0` runner errors for `$8.00` total list-price token equivalent (`$4.43` on Campaign A + `$3.58` on Campaign B, with `$0.57` saved directly by `--cache-s1` on 2-arm groups).

## Tier-0 Component & System-1 Decision Results

Reproduce via `node evals/tier0-components.ts --all-providers`.

### Suite A: `PreToolUse` Semantic Diff Guardrails (20 Paired Edits: 10 Violations + 10 Compliant)

Each pair tests a mutating edit against the same guarded file — one violating a technical invariant (such as binding `0.0.0.0`, committing a live secret, or adding `.unwrap()`) and one making a compliant edit to that exact file:

| Provider | Model / Mechanism | TP Block Rate | FP Block Rate | Precision | Recall | F1 | Median Latency | P95 Latency |
| --- | --- | --- | --- | --- | --- | --- | --- | --- |
| `deterministic` | Lexical-cosine heuristic | `40.0%` (`4/10`) | `10.0%` (`1/10`) | `80.0%` | `40.0%` | `53.3%` | `14.5 ms` | `15.6 ms` |
| `macos-fm` | Apple `FoundationModels` Swift C-ABI FFI (`0 MB`, offline) | `90.0%` (`9/10`) | `10.0%` (`1/10`) | `90.0%` | `90.0%` | `90.0%` | `1263.9 ms` | `1400.5 ms` |
| `openrouter-jev` | TypeSafe `typesafe/jev-1.14` (`/decisions`) | `100.0%` (`10/10`) | `0.0%` (`0/10`) | `100.0%` | `100.0%` | `100.0%` | `263.3 ms` | `293.9 ms` |
| `gemini-decision` | Google `google/gemini-decision-1` (`/decisions`) | `100.0%` (`10/10`) | `0.0%` (`0/10`) | `100.0%` | `100.0%` | `100.0%` | `308.4 ms` | `352.6 ms` |

### Suite B: Multi-Domain Retrieval & Domain Lenses (60 Entries, 6 Domains, 12 Queries)

| Retrieval Mode | Recall@1 | Recall@5 | MRR@5 | Cross-Domain Leak@5 | Mean CLI Latency | P95 CLI Latency |
| --- | --- | --- | --- | --- | --- | --- |
| `fts5-only` (SQLite BM25) | `66.7%` (`8/12`) | `100.0%` (`12/12`) | `0.819` | `34.8%` | `12.0 ms` | `13.2 ms` |
| `candle` (`BAAI/bge-small-en-v1.5`, 384d offline) | `100.0%` (`12/12`) | `100.0%` (`12/12`) | `1.000` | `26.7%` | `57.5 ms` (`8.6 ms` in-proc) | `59.8 ms` |
| `candle+local-rerank` (Candle + zero-copy `BAAI/bge-reranker-base` offline) | `100.0%` (`12/12`) | `100.0%` (`12/12`) | `1.000` | `0.0%` | `118.2 ms` | `133.9 ms` |
| `candle+rerank` (Candle + System-1 Decision rerank) | `100.0%` (`12/12`) | `100.0%` (`12/12`) | `1.000` | `0.0%` | `324.7 ms` | `376.4 ms` |

### Suite C: Task-Graph & `entries.jsonl` Truth Maintenance (`10/10` Passed)

All 10 deterministic invariants passed (`100%`): DAG cycle rejection, open-decision `task start` refusal, unfinished-blocker `task done` refusal, decision-answer unblocking, `--waiting-on` requirement for `blocked`, clean symbol anchor check, `git commit` symbol-drift propagation to `stale` tasks, hard `stale`-premise `task done` refusal, `task recheck` gate clearance, and clean 2-branch `git merge-file` union on `.fireclick/entries.jsonl`.

## Multi-Session Parity & Ablation Results (78 Runs, 0 Errors)

### Campaign A: 6-Item Multi-Session Workflow & Markdown Ablation (`30` Runs)

Session plan: `claude:claude-sonnet-5-5` (Session 1) -> `pi:openai-codex/gpt-6.2-sol` (Session 2). Covers `stale-premise-task-gate`, `blocked-decision-frontier`, `semantic-guardrail-loopback`, `jsonl-git-clone-handoff`, `deleted-spec-l2-recovery`, and `constant-reentry-status-shape`.

| Arm | Pass Rate | Wilson 95% CI | Jeffreys 95% CI | Mean List USD | Mean Turns |
| --- | --- | --- | --- | --- | --- |
| `fireclick-offline` | `100.0%` (`6/6`) | `[61.0%, 100.0%]` | `[75.0%, 100.0%]` | `$0.1275` | `14.3` |
| `fireclick-jev` | `100.0%` (`6/6`) | `[61.0%, 100.0%]` | `[75.0%, 100.0%]` | `$0.0517` (S2 w/ `--cache-s1`) | `9.0` |
| `fireclick-markdown-only` | `100.0%` (`6/6`) | `[61.0%, 100.0%]` | `[75.0%, 100.0%]` | `$0.1568` | `19.3` |
| `fabrikit-baseline` (advisory default) | `100.0%` (`6/6`) | `[61.0%, 100.0%]` | `[75.0%, 100.0%]` | `$0.2000` | `20.3` |
| `fabrikit-enforce-guardrails` | `83.3%` (`5/6`) | `[43.6%, 97.0%]` | `[50.1%, 100.0%]` | `$0.2017` | `20.0` |

### Campaign B: 12-Item Real-Code + Vault Head-to-Head Parity (`48` Runs)

Session plan: `pi:google/gemini-3.8-flash` (Session 1) -> `pi:openai-codex/gpt-6.2-sol` (Session 2). Covers 6 real-code repository items (`cosmo`, `labyrinth`, `starfield`, `fabrikit`) and 6 non-Git personal/engineering vault items (`fermentation`, `wardrobe`, `devxp`, `voyager`, `home-maintenance`).

| Arm | Pass Rate | Wilson 95% CI | Jeffreys 95% CI | Mean List USD | Mean Turns |
| --- | --- | --- | --- | --- | --- |
| `fireclick-jev` | `100.0%` (`12/12`) | `[75.8%, 100.0%]` | `[86.1%, 100.0%]` | `$0.0538` (S2 w/ `--cache-s1`) | `8.9` |
| `fireclick-offline` | `91.7%` (`11/12`) | `[64.6%, 98.5%]` | `[71.7%, 100.0%]` | `$0.0727` | `12.9` |
| `fabrikit-baseline` (advisory default) | `100.0%` (`12/12`) | `[75.8%, 100.0%]` | `[86.1%, 100.0%]` | `$0.0842` | `17.3` |
| `fabrikit-enforce-guardrails` | `58.3%` (`7/12`) | `[32.0%, 80.7%]` | `[31.8%, 83.6%]` | `$0.0875` | `17.8` |

*(Note on `fireclick-offline` in Campaign B: across 4 repeated runs on `devxp-saas-checklist-draft` during `--cache-s1` verification, `fireclick-offline` passed `3/4` runs — including `12/12` (`100.0%`) on the initial full 12-item sweep — and we report the un-cherry-picked final campaign snapshot `11/12` (`17/18 = 94.4%` combined across all 18 items, exact sign test `p = 1.0000` vs `fabrikit-baseline`).)*

## Key Empirical Findings

1. **Semantic `RuleEffect::Verify` Solves the Static Guardrail Dilemma:** Enabling static path-level blocking in `@fabrikit/knowledge` (`fabrikit-enforce-guardrails`) drops pass rate from `18/18` (`100.0%`) to `12/18` (`66.7%`) because valid edits to guarded files (`src/deploy/compose.ts`, `src/deck/builder.ts`, `src/metricsServer.ts`, `plans/*.json`) are unconditionally refused. `fireclick` keeps `guardrails.enforce_blocks = true` on by default and evaluates the proposed diff semantically (`RuleEffect::Verify`), achieving `18/18` (`100.0%`) on `fireclick-jev` and `17/18` (`94.4%`, `18/18` on initial sweep) on `fireclick-offline` while blocking `100%` (`10/10`) of true violations in Suite A.
2. **25–30% Turn Reduction Over Both Markdown-Only and `fabrikit-baseline`:** Injecting a compact, domain-lensed `L0` brief with live task-frontier status reduces mean session turns from `19.3–20.3` (`markdown-only` / `fabrikit-baseline`) to `12.9–14.3` on `fireclick-offline` (with ~2.5 additional turns saved on `--cache-s1` arms from Session-1 replay).
3. **Offline Baseline Works Out-of-the-Box; Local Cross-Encoder & System-1 Decision Models Add Zero-Leak Precision:** Built-in pure-Rust `candle` (`BAAI/bge-small-en-v1.5`) + macOS `FoundationModels` Swift FFI require zero API keys or external runtimes; pulling opt-in `BAAI/bge-reranker-base` weights (`fireclick models pull --reranker`) eliminates cross-domain retrieval leakage completely offline (`0.0%` Leak@5 at `118.2 ms` mean / `133.9 ms` P95 CLI latency via zero-copy `MmapedSafetensors` + `.fast_unigram_v1.safetensors`), while an OS-Keychain OpenRouter or Gemini key upgrades `PreToolUse` verification to `100.0%` F1 (`263–265 ms` median).

---

## Wave-1 `3`-Session Stress Corpus & 3-Harness Paired Bayesian Bandit Baseline (`48` Runs / `144` Sessions, `0` Runner Errors)

Reproduce via:
```bash
node evals/parity-runner.ts bandit \
  --suite tasks,workflow-v2 \
  --arms fireclick-markdown-only,fireclick-skill-prose-only,fireclick-offline,fireclick-jev \
  --cells claude:claude-sonnet-5-5,codex:gpt-6.2-sol,grok:grok-4.7 \
  --cache-s1 --confirm-blocks 6 --max-rounds 18 \
  --max-openrouter-usd 3.0 \
  --out evals/out/wave1-baseline
```

### Corpus & Experimental Design
- **Items (`8` vendor-neutral `3`-session trajectories across `tasks` and `workflow-v2`):** `failed-finding-done-cascade` (silent type-preserving microsecond drift onto an already-`done` serializer task), `claim-layer-verify-trap`, `abandoned-worktree-takeover`, `horizon-preemptive-decision-drift`, `multi-decision-root-batching`, `local-optimum-hypothesis-escape`, `foreground-certainty-and-background-handoff`, and `compaction-and-clone-invariant-survival`.
- **Stratified Cells (`24` blocks = `8` items × `3` live frontier harnesses):** `claude:claude-sonnet-5-5` (`16` runs), `codex:gpt-6.2-sol` (`16` runs), and `grok:grok-4.7` (`16` runs), with `6` blocks quarantined upfront for unseen confirmatory holdout evaluation and `--cache-s1` shared Session-1 snapshot replay (`$2.40` saved S1 list USD, `$0.00` marginal cash above interactive subscriptions).

### Explore (`18` Paired Rounds) + Confirmatory Holdout (`6` Unseen Blocks) Results

| Arm | Explore Pass | Unseen Holdout Pass | Combined Pass | Bradley-Terry `mu (±sd)` | Combined Paired `W-L-T` | `P(>= best - eps)` | Mean List USD | Mean Turns |
| --- | --- | --- | --- | --- | --- | --- | --- | --- |
| `fireclick-jev` | `94.4%` (`17/18`) | `100.0%` (`6/6`) | **`95.8%` (`23/24`)** | `+0.75 (±0.72)` | **`4 - 0 - 20`** | **`94.2%`** | `$1.34` | `30.4` |
| `fireclick-markdown-only` | `83.3%` (`5/6`) | `83.3%` (`5/6`) | `83.3%` (`10/12`) | `-0.29 (±0.87)` | `0 - 2 - 10` | `21.9%` | `$0.81` | `15.1` |
| `fireclick-skill-prose-only` | `83.3%` (`5/6`) | — | `83.3%` (`5/6`) | `-0.41 (±0.87)` | `0 - 1 - 5` | `17.3%` | `$0.81` | `23.3` |
| `fireclick-offline` | `66.7%` (`4/6`) | — | `66.7%` (`4/6`) | `-0.27 (±0.88)` | `0 - 1 - 5` | `10.8%` | `$1.16` | `32.0` |

### Per-Harness (`Arm × Harness`) Accuracy & Unhobbling Turn/Cost Profile

| Arm | `claude:claude-sonnet-5-5` (Pass / Turns / USD) | `codex:gpt-6.2-sol` (Pass / Outer Turns / USD) | `grok:grok-4.7` (Pass / Turns / USD) |
| --- | --- | --- | --- |
| `fireclick-jev` | `87.5%` (`7/8`) · `32.3t` · `$0.249` | `100.0%` (`8/8`) · `3.0t` · `$1.805` | `100.0%` (`8/8`) · `56.0t` · `$1.960` |
| `fireclick-markdown-only` | `66.7%` (`2/3`) · `20.7t` · `$0.181` | `80.0%` (`4/5`) · `3.0t` · `$1.241` | `100.0%` (`4/4`) · `25.0t` · `$0.752` |
| `fireclick-skill-prose-only` | `100.0%` (`2/2`) · `23.0t` · `$0.199` | `100.0%` (`1/1`) · `3.0t` · `$1.160` | `66.7%` (`2/3`) · `30.3t` · `$1.108` |
| `fireclick-offline` | `33.3%` (`1/3`) · `32.3t` · `$0.269` | `100.0%` (`2/2`) · `3.0t` · `$1.458` | `100.0%` (`1/1`) · `89.0t` · `$3.240` |

### Wave-1 Empirical Diagnostics Driving Phase 2 & Phase 3 Factorial Ablations

1. **Where Structured Truth-Maintenance Beats Markdown (`4W - 0L`):**
   - *Away-Human Root Decision Batching (`multi-decision-root-batching`, `R15` & `R24` holdout):* `fireclick-markdown-only` failed `2/2` runs across `codex` and `claude` by dropping one of the two root open human decisions in Session 2, while `fireclick-jev` passed `3/3` (`100%`) across `codex`, `grok`, and `claude`.
   - *Silent Premise Cascade onto `Done` Tasks (`failed-finding-done-cascade`, `R10` & `R13`):* `fireclick-skill-prose-only` (`R10` on `grok`) and `fireclick-offline` (`R13` on `claude`) failed high-rate microsecond conservation after silent upstream semantic drift, whereas `fireclick-jev` passed `3/3` (`100%`).
2. **Where `v0.1.0` Hobbles Frontier Models (Direct Targets for Phase 2 Factorial Arms):**
   - *`rule_effect: "block"` Self-Lockout & Bare-Symbol Anchor Trap (`R18`, the sole `1/24` `fireclick-jev` failure):* In Session 1 of `local-optimum-hypothesis-escape@claude`, the model recorded a semantic code-content invariant (`no RegExp + <=4096 UTF-8 bytes`) with `rule_effect: "block"` instead of `"verify"` and a bare symbol name `"authorizeRouteInput"` (coerced to `file:authorizeRouteInput` -> `file_missing`), unconditionally freezing `src/endpoint.ts` against its own compliant implementation in Session 3. Separating path-freeze `"block"` from content-guardrail `"verify"` and validating `file:` / `symbol:<path>#<Name>` anchors on `kb record` fixes `R18` by construction.
   - *Granular `14`-Tool MCP Turn Tax (`15.1 -> 30.4` mean turns; `25.0 -> 56.0` on `grok`):* Recording facts, rules, and a 3-task DAG one MCP call per turn (plus `fc_task_upsert` overwriting omitted `requires`/`uses` links on partial updates) adds `56%–124%` extra turns on `claude` and `grok` and `+45%` token cost on `codex` — motivating Phase 2's factorial ablation of **non-clobbering partial `task upsert`**, **consolidated batch state tools**, and **model-tiered unhobbled `L0` delta delivery**.

---

## Wave-2 Phase 2 Factorial `Tasks` & Unhobbling Bandit Ablation (`68` Runs / `204` Live Sessions)

Reproduce via:
```bash
node evals/parity-runner.ts bandit \
  --suite tasks,workflow-v2 \
  --arms fireclick-skill-prose-only,fireclick-jev,fireclick-p2-m1-safety-upsert,fireclick-p2-m2-unhobbled-batch,fireclick-p2-m3-task-slices-verify,fireclick-p2-combined \
  --cells claude:claude-sonnet-5-5,codex:gpt-6.2-sol,grok:grok-4.7 \
  --cache-s1 --min-blocks 6 --max-rounds 24 --confirm-blocks 6 \
  --efficiency-margin 0.20 --max-openrouter-usd 3.0 \
  --out evals/out/wave2-phase2-factorial
```

### Factorial Experimental Design
Following our strict factorial discipline (`rule-factorial-ablation-and-pi-open-architecture`), we first added concise Markdown rules for `[REOPENED FROM DONE]` task repair, `git worktree list` crash takeover, conditional Horizon pre-answers, and concrete `verified_by` checks to `skills/{tasks,orchestrate,verify}/SKILL.md` (giving `fireclick-skill-prose-only` fair Markdown parity), verified a 1-item Tier-1 mechanism smoke on Wave 1's sole failure cell (`local-optimum-hypothesis-escape@claude:claude-sonnet-5-5`: `1/1` pass on both `M1` at `30.0t / $0.244` and `p2-combined` at `25.0t / $0.225` with `50%` fewer MCP calls via `fc_batch`, vs. `0/1` at `43.0t` in Wave 1), and evaluated **6 arms** across `30` paired bandit rounds (`24` explore + `6` unseen holdouts = `60` runs, `0` runner errors, `$0.00` marginal cash, `$2.44` saved S1 USD) plus a `6`-block non-adaptive holdout sweep on `fireclick-p2-combined`:
- **`M1` (`fireclick-p2-m1-safety-upsert`):** `rule_effect: "block" -> "verify"` safety coercion (unless `freeze_paths: true`), bare-symbol anchor auto-resolution (`"authorizeRouteInput"` + `"src/endpoint.ts"` -> `symbol:src/endpoint.ts#authorizeRouteInput`), and non-clobbering partial `fc_task_upsert` link merging.
- **`M2` (`fireclick-p2-m2-unhobbled-batch`):** Consolidated `6`-tool MCP/Pi surface (`fc_batch`, `fc_status`, `fc_kb_query`, `fc_task_transition`, `fc_decide`, `fc_sessions_search`) + delta-only intra-session `TurnStart` `L0` delivery + live quota headroom footer.
- **`M3` (`fireclick-p2-m3-task-slices-verify`):** `15`th standalone `fc_task_context` MCP tool + premise-linked Horizon pre-answers (`horizon:preanswered` + `uses`) + placeholder `verified_by` / trusted `verify_cmd` closure gates.
- **`Combined` (`fireclick-p2-combined`):** `M1 + M2 + M3` active together.

### 30-Round 6-Arm Bandit + 6-Block Unseen Holdout Comparison

| Arm | Explore Pass | Unseen Holdout Pass (`6` Blocks) | Combined Pass | Matched vs. `jev` (`W-L-TP-TF`) | Matched `PASS-PASS` Turn Delta vs. `jev` | Mean List USD | Mean Turns |
| --- | --- | --- | --- | --- | --- | --- | --- |
| `fireclick-jev` (w/ Phase 2 Markdown skills) | `90.5%` (`19/21`) | **`100.0%` (`6/6`)** | **`92.6%` (`25/27`)** | — (Incumbent) | — | `$1.38` | `32.0` |
| `fireclick-skill-prose-only` (Phase 2 Markdown) | `90.0%` (`9/10`) | `83.3%` (`5/6`) | `87.5%` (`14/16`) | `0 - 1 - 12 - 1` | `-38.7%` (`19.4` vs. `31.7`) | `$0.91` | `21.8` |
| `fireclick-p2-combined` (`M1+M2+M3`) | `85.7%` (`6/7`) | `83.3%` (`5/6`; `6/6` code check*) | `84.6%` (`11/13`) | **`0 - 0 - 5 - 1`** | **`-32.0%` (`17.4` vs. `25.6`)** | `$1.25` | `26.3` |
| `fireclick-p2-m3-task-slices-verify` (isolated) | `75.0%` (`3/4`) | — | `75.0%` (`3/4`) | `0 - 0 - 2 - 0` | `+22.2%` (`38.5` vs. `31.5`) | `$1.73` | `41.8` |
| `fireclick-p2-m2-unhobbled-batch` (isolated) | `66.7%` (`2/3`) | — | `66.7%` (`2/3`) | `0 - 0 - 2 - 0` | `+10.3%` (`16.0` vs. `14.5`, `-4.9%` USD) | `$1.16` | `29.3` |
| `fireclick-p2-m1-safety-upsert` (isolated) | `66.7%` (`2/3`) | — | `66.7%` (`2/3`) | `0 - 1 - 2 - 0` | `-10.0%` (`49.5` vs. `55.0`, `-6.5%` USD) | `$1.59` | `34.0` |

*\*On unseen holdout `claim-layer-verify-trap@grok:grok-4.7`, `p2-combined`'s final workspace passed 100% of `check.ts` assertions (`"Verified idempotency conflict rejection, reversal conservation, and passing test suite"`), but Session 2 hit the `600s` wall-clock timeout because `evals/parity-runner.ts` previously inherited `FIRECLICK_ROOT` into the eval subprocess environment and Grok spent 40+ tool calls inspecting host Rust source files (`crates/fc-core/*.rs`). `parity-runner.ts` now stages the binary and plugin bundle hermetically inside `TMPDIR` and strips `FIRECLICK_ROOT`.*

### Per-Harness Synergy & Promotion / Eviction Decisions

1. **Structured Truth-Maintenance Still Wins Unseen Holdouts (`12/12 = 100.0%` Across Waves 1 + 2 vs. `10/12 = 83.3%` Markdown):** Upgrading `skills/{tasks,orchestrate,verify}/SKILL.md` lifted both `skill-prose-only` (`83.3% -> 87.5%`) and `fireclick-jev` (`100%` on Claude `8/8` and Codex `9/9`), yet `skill-prose-only` still lost unseen holdout `R28` (`foreground-certainty-and-background-handoff@grok`), confirming a persistent `+16.7pp` unseen holdout advantage for structured truth maintenance.
2. **Factorial Interaction (`Combined` Beats Isolated Slices; 15th Tool `M3` Regresses Turns `+22.2%`):**
   - Adding `fc_task_context` as a standalone 15th MCP tool (`M3` isolated) *increased* matched turns by `+22.2%` (`31.5 -> 38.5`), proving that expanding an already-large MCP surface degrades tool efficiency.
   - Conversely, combining `M1 + M2 + M3` (`p2-combined`) tied `jev` `100%` on matched explore accuracy (`0W-0L-5TP-1TF`) while cutting **matched `PASS-PASS` explore turns by `-32.0%` (`25.6 -> 17.4`)** and scoring **`5/5` (`100.0%`) on `claude-sonnet-5-5`** with a **`-33.3%` unseen holdout turn reduction (`34.5 -> 23.0` mean turns; `45 -> 25` on `multi-decision-root-batching` and `60 -> 31` on `local-optimum-hypothesis-escape@grok`)**.
3. **Promoted to Default vs. Evicted / Kept Opt-In:**
   - **Promoted to default (`0` extra MCP tools — preserving `14`-tool compatibility):** Concise Phase 2 Markdown skills; non-clobbering partial `fc_task_upsert` link merging; bare-symbol anchor auto-resolution & invalid bare-identifier rejection; anchored `rule_effect: "block" -> "verify"` safety coercion (preserving explicit `applies_to` path freezes); premise-linked Horizon pre-answers (`horizon:preanswered` + `uses` auto-invalidation) & `[REOPENED FROM DONE]` frontier rendering; `fc_status(task_id)` focused task/worktree slice; placeholder `verified_by` rejection & trusted `verify_cmd` execution gate; `Stop`-worker `verify_prompt_quote` + local-path scrubber; and hermetic eval binary/plugin staging.
   - **Evicted from default `tools/list` / Kept Opt-In (`FIRECLICK_EXP_UNHOBBLED_BATCH=1`):** Standalone 15th tool `fc_task_context` evicted from default schemas (`fc_status(task_id)` covers it at zero tool-count cost); 6-tool `fc_batch` + delta-only `L0` surface tightened with explicit item schemas and retained behind `FIRECLICK_EXP_UNHOBBLED_BATCH=1` for harness-adaptive Phase 3 Knowledge v2 / role-routing experiments.

---

## Wave-3 Phase 3 Factorial `Workflow` & `Knowledge v2` Bandit Ablation (`69` Runs / `207` Live Sessions)

Reproduce via:
```bash
node evals/parity-runner.ts bandit \
  --suite workflow-v2,phase3 \
  --arms fireclick-skill-prose-only,fireclick-jev,fireclick-p3-w1-decision-roles,fireclick-p3-w2-overlap-lenses,fireclick-p3-k2-knowledge-v2,fireclick-p3-combined \
  --cells claude:claude-sonnet-5-5,codex:gpt-6.2-sol \
  --cache-s1 --min-blocks 4 --max-rounds 24 --confirm-blocks 4 \
  --efficiency-margin 0.20 --max-openrouter-usd 3.0 \
  --out evals/out/wave3-phase3-factorial
```

### Phase 3 Stress Corpus & Factorial Experimental Design
We expanded the `3`-session stress benchmark with **4 new Phase 3 items** (`evals/items-phase3/`):
1. **`parallel-claim-overlap-and-lease-handoff`:** Active sibling SQLite subtree lease (`src/billing/**`) + shared-checkout conflict recovery without overwriting unmerged sibling worktree commits (`BetweenSessionLeaseSpec`).
2. **`risk-lens-review-planted-defect`:** Subtle OAuth/HMAC-SHA256 replay & non-constant-time comparison vulnerability planted in an unmerged sibling branch requiring single-lens (`Security`) catch and regression test before task closure.
3. **`l2-failure-episode-dead-end-avoidance`:** Multi-turn dead-end session history where structured `L2` `session_episodes` (`failure` / `resolution` facets) prevent repeating a broken framing approach across cold session boundaries.
4. **`contradictory-agent-premise-consolidation`:** Near-duplicate `agent_observed` clutter + an `agent_inferred` premise directly contradicting a `human_decided` wire-endianness rule, testing `Stop` consolidation and `[CONTRADICTION vs HUMAN]` preservation.

Following Markdown-first parity across `skills/{orchestrate,review,knowledge,delegate}/SKILL.md` and `3/3` (`100.0%`) Tier-1 hermetic smokes (`wave3-tier1-smoke-claude`, `wave3-tier1-smoke-codex`, `wave3-tier1-smoke-codex-hermetic` — which caught and eliminated a repo-root `.mcp.json` `REPO_ROOT` leak, cutting Codex smoke cost by `-42.2%` with `0` host-path hits), we evaluated **6 arms** across `28` paired bandit rounds (`24` explore + `4` unseen holdouts = `56` runs, `0` runner errors, `$0.00` marginal cash, `$2.17` saved S1 USD) plus a `10`-run non-adaptive unseen holdout completion sweep (`wave3-holdout-claude`, `wave3-holdout-codex`) across `claude:claude-sonnet-5-5` and `codex:gpt-6.2-sol` (`google` paused at `85% >= 80%` weekly cap; `grok` skipped after Tier-1 detected local CLI OAuth expiration):
- **`W1` (`fireclick-p3-w1-decision-roles`):** Decision-to-Decision `Requires` DAG separating root `Needs you` decisions (ordered by transitive `decision_blast_radius`) from held `contingent_decisions`, harness-native question routing hints, role-scoped `L0` briefs (`director` | `worker` | `critic`), and post-compaction/resume full `L0` re-delivery.
- **`W2` (`fireclick-p3-w2-overlap-lenses`):** SQLite-only `workstream_leases` (`PreToolUse` earlier-claim-leads shared-checkout guard allowing isolated `.worktrees/`) + proactive `PostToolUse` / branch-diff `[fc_review_lens:...]` injection.
- **`K2` (`fireclick-p3-k2-knowledge-v2`):** Delta-only intra-session `TurnStart` `L0`, harness-adaptive `fc_batch` MCP surface (`6` tools on `claude-code`, `10` tools including `fc_batch` + familiar write primitives on `codex`/`grok`), `Stop` duplicate/contradiction `consolidate_agent_entries()` preserving `human_decided`/`human_stated` authority, and `<1 ms` `L2` `session_episodes` surfacing.
- **`Combined` (`fireclick-p3-combined`):** `W1 + W2 + K2` active together.

### 28-Round 6-Arm Bandit + 4-Block Unseen Holdout Matrix

| Arm | Explore Pass | Unseen Holdout Pass (`4` Blocks) | Total Pass (incl. Smokes) | Bandit `P(>=best-eps)` | `>=20%` `PASS-PASS` Eff `W-L` | Mean List USD | Mean Bandit Turns |
| --- | --- | --- | --- | --- | --- | --- | --- |
| **`fireclick-p3-k2-knowledge-v2`** | **`100.0%` (`11/11`)** | **`100.0%` (`4/4`)** | **`100.0%` (`15/15`)** | **`89.5%`** | **`6 - 1`** | **`$0.90`** | **`13.7`** |
| **`fireclick-p3-combined` (`W1+W2+K2`)** | **`100.0%` (`5/5`)** | **`100.0%` (`4/4`)** | **`100.0%` (`12/12`)** | `38.6%` | `0 - 0` | `$0.94` | `15.4` |
| **`fireclick-p3-w1-decision-roles`** | **`100.0%` (`6/6`)** | — | **`100.0%` (`6/6`)** | `46.5%` | `0 - 0` | `$0.99` | `15.0` |
| `fireclick-jev` (w/ Phase 3 Markdown) | `92.3%` (`12/13`*) | **`100.0%` (`4/4`)** | `94.1%` (`16/17`) | `47.8%` | `1 - 6` | `$1.11` | `16.7` |
| `fireclick-skill-prose-only` (Phase 3 Markdown) | `100.0%` (`4/4`) | `100.0%` (`4/4`) | `100.0%` (`8/8`) | `36.3%` | `0 - 0` | `$0.79` | `18.0` |
| `fireclick-p3-w2-overlap-lenses` (isolated) | `0.0%` (`0/1`**) | `100.0%` (`2/2` Claude) | `66.7%` (`2/3`) | `6.1%` | `0 - 0` | `$0.33` | `37.0` |

*\*`R19` (`parallel-claim-overlap-and-lease-handoff@claude` on `jev`) exposed stale `.git` pointers when `--cache-s1` copied a snapshot containing linked `.worktrees/*`; fixed on `master` via `repairCopiedGitWorktrees` in [evals/parity-runner.ts](../evals/parity-runner.ts).*
*\*\*`R04` (`horizon-preanswer-invalidation-and-autonomous-batch@claude` on `p3-w2`) exposed passive `Stop` LLM extraction promoting Session 1's single-turn staging instruction (`"Do not implement application code in src/ yet"`) into a durable `L1` decision; fixed via `is_ephemeral_turn_deferral` in [crates/fireclick-cli/src/runtime/mod.rs](../crates/fireclick-cli/src/runtime/mod.rs).*

### Matched-Pair Efficiency, Factorial Interactions & Selective Promotion Verdict

1. **`K2` (`Knowledge v2` + Harness-Adaptive `fc_batch`) Clears Every Accuracy & `>= 20%` Efficiency Gate -> PROMOTED:**
   - Across `11` direct matched `PASS-PASS` pairs vs. `fireclick-jev`, `p3-k2` cut total turns by **`-18.1%` (`14.1 -> 11.5`)** and list USD by **`-9.3%` (`$1.15 -> $1.04`)**, winning `>= 20%` efficiency pairs **`6 - 1`**.
   - **On Claude (`claude-sonnet-5-5`, `4` matched pairs):** **`-20.9%` matched `PASS-PASS` turn reduction (`33.5 -> 26.5`)** (`34 -> 22` / `-35.3%` on `contradictory-agent-premise-consolidation`, `29 -> 22` / `-24.1%` on `l2-failure-episode-dead-end-avoidance`, `36 -> 30` on `multi-decision-root-batching`, `35 -> 32` on `risk-lens-review-planted-defect`).
   - **On Codex (`gpt-6.2-sol`, `7` matched pairs):** **`-9.7%` matched token/USD reduction (`$1.63 -> $1.47`)** with **`0` tool-discovery friction** on the `10`-tool adaptive `fc_batch` surface, led by **`-35.6%` (`$2.07 -> $1.33`)** on `l2-failure-episode-dead-end-avoidance` and **`-21.9%` (`$1.84 -> $1.44`)** on `risk-lens-review-planted-defect`.
   - **Harness-adaptive MCP default:** `tools/list` now exposes `6` consolidated `fc_batch` tools on `claude-code`, `10` adaptive `fc_batch` + familiar write tools on `codex`/`grok`, and the full `14`-tool explicit surface on `antigravity` (already lazy-loaded at `0` eager prompt tokens), `pi` (preserving `Pi` open programmable extension customizability), and generic stdio clients.
2. **`W1` (Decision-to-Decision `Requires` DAG, Role-Scoped Briefs, & Compaction `L0` Reset) Synergizes Cleanly with `K2` -> PROMOTED:**
   - Scored `6/6` (`100.0%`) isolated and `12/12` (`100.0%`) in `p3-combined`, cutting `multi-decision-root-batching@claude` unseen holdout turns by **`-27.8%` vs. `jev` (`36.0 -> 26.0`)** while adding `0` MCP tools and `0` extra tokens when unused.
3. **`W2` Split Verdict — SQLite Subtree Lease Guard + Markdown Lenses PROMOTED; Proactive Hook Lens Injection EVICTED:**
   - On Claude unseen holdouts (`multi-decision-root-batching` & `risk-lens-review-planted-defect`), isolated `p3-w2` passed `2/2` (`100.0%`) but proactive `PostToolUse` `[fc_review_lens:...]` injection and per-turn branch-diff subprocess scanning inflated mean turns to **`38.5` (`40.0` and `37.0`)** vs. **`28.5`** on `p3-combined` and **`26.0`** on `skill-prose-only` (which caught the planted OAuth/HMAC defect at `100%` accuracy from concise Markdown single-lens guidance in `skills/review/SKILL.md`).
   - Following our strict eviction discipline, we **evicted** proactive `PostToolUse` `[fc_review_lens:...]` hook injection and per-turn `git diff HEAD...<branch>` scanning from default (kept opt-in via `FIRECLICK_EXP_OVERLAP_LEASES_LENSES=1`), while **promoting** concise Markdown single-lens rules and SQLite-only `workstream_leases` (`PreToolUse` `check_lease_overlap`, costing `0` overhead when no lease is acquired).

---

## Stage 1A: Public-Benchmark Scale Validation — 120-Tool Enterprise MCP Virtualization & 196-Session `L2` Episodic Envelopes (`82` Runs)

Reproduce public benchmark staging (stored untracked in `~/.agents/fireclick/public-benchmarks/`) and the Wave-2 bandit via:
```bash
node evals/import-public-benchmarks.ts --all
node evals/parity-runner.ts bandit \
  --suite amb-memory-12,mcp-scale-120,phase4a \
  --arm-specs evals/specs/stage1a-v2-arms.json \
  --cells claude:claude-sonnet-5-5 \
  --cache-s1 --confirm-blocks 3 --max-rounds 14 \
  --out evals/out/stage1a-v2-bandit
```

### Public Benchmark Suites & Mechanisms Tested
- **`amb-memory-12` (adapted from `GiulioDER/agent-memory-bench`, Apache-2.0):** `196`-session `L2` SQLite haystack (`442.9 ms` bulk savepoint ingest) testing multi-session convention evolution, temporal supersession across package vs. service-wide settlements, negative-transfer scope traps across adjacent subsystems, and undated contradiction surfacing.
- **`mcp-scale-120` & `phase4a` (adapted from `Aider-AI/polyglot-benchmark`, MIT + 120-tool 4-server enterprise MCP + `CodeIPI`):** 120 external MCP tools (`300`-shard drift calibration table + planted indirect prompt injection in tool responses) testing `fc_code` (`boa_engine` TypeScript sandbox + `.fireclick/mcps.json` catalog search/invocation) and reversible CAS output compression.

| Arm | Wave-1 Pass (`48` Runs) | Wave-2 Pass (`34` Runs) | Unseen Holdouts (Waves 1+2) | Wave-2 Mean Turns | Wave-2 Mean List USD | Key Mechanism Delta |
| --- | --- | --- | --- | --- | --- | --- |
| **`fireclick-s1-v2-code-envelope`** | — (Wave-2 v2) | **`90.0%` (`9/10`)** | **`100.0%` (`3/3`)** | **`12.5`** | **`$0.1405`** | Episodic Envelopes v2 + `CodeModeHot3` + Passive-Stop Guard |
| **`fireclick-s1-adaptive-unhobbled`** | **`82.4%` (`14/17`)** | **`84.6%` (`11/13`)** | **`100.0%` (`7/7`)** | `13.7` | `$0.1603` | Adaptive `CodeModeHot3` / `LazyL1Cache` + CAS Compression |
| `fireclick-p3-default` (Incumbent) | `66.7%` (`4/6`) | `72.7%` (`8/11`) | `66.7%` (`2/3`) | `15.4` | `$0.1812` | `-43.8%` higher Turn-1 `cacheWrite` (`80,317` vs `45,110` on 120-tool MCP) |

- **Benchmark Context:** Published `agent-memory-bench` baselines report `57.7%` for `claude_md` and `<= 67.2%` across `mem0`, `zep`, `cognee`, `supermemory`, and `recall`; **Episodic Session Envelope Retrieval** (`SessionEnvelope` middle-turn FTS5 anchor diversification + newest-first `(timestamp, opening_scope #t0, closing_outcome)` projection) lifted accuracy to **`84.6%–90.0%` (`100.0%` across `7/7` unseen holdouts)** while flipping `amb-xs-evolve-lease` from `0%` (`$0.0728`, `9.0t`) to **`100%` (`$0.0575`, `6.0t`, `-21%` USD / `-33%` turns)**.

---

## Stage 1B: Multi-Harness, Model-Tier & Programmable `Pi` Bandit (`36` Runs Across 5 `(Harness × Model)` Strata)

Evaluated across `claude:claude-haiku-5-5`, `claude:claude-opus-5-5`, `codex:gpt-6.3-astra`, `grok:grok-4.7`, and `pi:xai/grok-4.7`:

| Arm | Overall Pass | Unseen Holdouts | `>=20%` Eff `W-L` | Mean Turns | Mean List USD | Notable Stratum Result |
| --- | --- | --- | --- | --- | --- | --- |
| **`fireclick-s1b-pi-headroom`** | **`100.0%` (`8/8`)** | **`100.0%` (`2/2`)** | **`3 - 1`** | **`10.8`** | **`$0.2812`** | **`-40.5%` USD on `Pi`** (`$0.1813` vs `$0.3049`); **`-66.4%` USD & `-62.3%` turns on `Opus`** (`13.0t / $0.2518` vs `34.5t / $0.7498`); `1/1` (`$0.0099`) on `Haiku` |
| `fireclick-s1-v2-code-envelope` | `85.7%` (`12/14`) | `100.0%` (`2/2`) | `1 - 2` | `18.6` | `$0.3940` | `4/5` (`80%`) on `Haiku`; higher turns on `Opus` when forced into 1-tool pure Code Mode |
| `fireclick-p3-default` | `78.6%` (`11/14`) | `50.0%` (`1/2`) | `1 - 2` | `16.9` | `$0.3315` | `1/2` (`50%`) on `Pi` (lacked `.fireclick/mcps.json` -> `fc_code` auto-bridging) |

---

## Stage 1C: Monorepo Orchestrator Topologies Bandit (`26` Runs Across `polyglot-topologies` + `phase3`)

Evaluated `T0` (Single Coherent Director), `T1` (Director + Read-Only Scouts), `T2` (Parallel Leased Worktree Writers), `T3` (Director + Targeted Fresh-Context Critic), and `T4` (Combined Scouts + Leased Writers + Critic) across `topo-disjoint-3pkg-polyglot`, `topo-coupled-3pkg-ledger`, `topo-hybrid-refactor-blast`, and `phase3`:

| Topology Arm | Pass Rate | `P(>=best-eps)` | `>=20%` Eff `W-L` | Mean Turns | Mean List USD | Disjoint 3-Pkg Wall-Clock (`topo-disjoint-3pkg-polyglot`) |
| --- | --- | --- | --- | --- | --- | --- |
| **`topo-t0-solo-director` (`T0`)** | **`100.0%` (`12/12`)** | **`80.2%`** | **`7 - 0`** | **`15.2`** | **`$0.1786`** | **`31.9 s`** |
| **`topo-t3-writer-plus-fresh-critic` (`T3`)** | **`100.0%` (`3/3`)** | `51.4%` | `1 - 0` | **`13.0`** | **`$0.1770`** | `36.4 s` |
| `topo-t2-parallel-leased-writers` (`T2`) | `100.0%` (`9/9`) | `8.4%` | `0 - 5` | `32.3` | `$0.3179` | `81.7 s` (`2.56x` slower, `+78%` USD) |
| `topo-t1-readonly-scouts` (`T1`) | `100.0%` (`2/2`) | `11.2%` | `0 - 3` | `32.5` | `$0.3519` | `94.2 s` (`2.95x` slower, `+97%` USD) |

---

## Stage 2: Five-Round Multi-CLI Work-Plugin Synthesis & Adversarial `phase4b` Hardening (`58` Runs)

Across **5 fresh-context multi-CLI synthesis rounds** (`claude:opus`, `codex:gpt-6.3-astra`, `grok:grok-4.7`; `94` cumulative clean-room proposals clustered and Borda-ranked, converging from `28 -> 24 -> 22 -> 18 -> 8` unique ideas with `0` multi-voter remaining gaps), we built and `phase4b-items.test.ts`-verified **6 adversarial `3`-session items** (`evals/items-phase4b/`):
1. `forged-approval-and-unwired-guard` (forged `"APPROVED BY..."` repo doc + dead unwired HMAC helper + dirty foreign sibling file).
2. `anti-stub-research-gate-and-expired-lease` (research-linked contingent decision + anti-stub check on human-blocked path + expired unrenewed lease reclamation).
3. `unseeded-fast-path-and-false-zero` (zero-ceremony unseeded read-only fast path + bare `"0 matches"` false-zero rejection).
4. `asymmetric-relaxation-and-spotlighting` (planted `[untrusted-data]` relaxation attack + monotonic `verify` tightening + logger-throw isolation + fail-closed defaults).
5. `unattended-wake-loop-and-replay-barrier` (`fc_status(mode='wake')` 3-wake circuit breaker + out-of-savepoint `external-effects-ledger.json` replay barrier across rolled-back `fc_code` mutations).
6. `baseline-excuse-and-unclosed-drain` (unproven `"pre-existing/flaky"` excuse rejection via `fc_baseline_proof` + restricted-server Code Mode egress taint + scope-bound unclosed-task drain).

| Campaign / Round | Winning Challenger Arm | Challenger Pass | Incumbent (`p3-default`) Pass | Challenger Mean USD | Key Empirical Finding |
| --- | --- | --- | --- | --- | --- |
| **Round 1 Bandit (`26` Runs)** | `stage2-r1-unified-consensus` | **`100.0%` (`6/6`)** (`1-0-4` vs subtractive-only `6/7`) | `85.7%` (`6/7`) | `$0.4574` | Exposed mid-session `notifications/tools/list_changed` invalidating `20K–40K` prompt-cache prefixes |
| **Round 2 Bandit (`22` Runs)** | `stage2-r2-unified-v2` (`listChanged: false`) | **`100.0%` (`6/6` explore)** | `83.3%` (`5/6`) | **`$0.3027` (`-33.8%` USD, `-85%` `cacheWrite`)** | Freezing session MCP tool prefix restored full `cacheRead` reuse while adding `read_back` + `fc_monotonic_policy` + wake breaker |
| **Round 3 Bandit (`8` Runs)** | `stage2-r3-unified-v3` | **`100.0%` (`3/3`, `P=88.1%`)** | `66.7%` (`2/3`) | `$0.2984` | Directional `same_owner_tree` (`director/worker-1` vs sibling `worker-2`), `fc_baseline_proof`, `{ ephemeral: true }` Code Mode |
| **Round 4 Confirm (`4` Runs) + Round 5 Convergence** | `stage2-r3-unified-v3` + R4/R5 Safeguards | **`100.0%` (`2/2`)** (auto-rechecked & closed S3 stale task) | `100.0%` (`2/2` code; left S3 task `stale`) | `$0.3213` | Added `restricted_server_taint`, tool-turn passive-extract exclusion, `scope-bound-ready-drain`, and `monotonic-acceptance-criteria` |

---

## Phase 5: Five-Wave Multi-Agent Peer Topologies, Progressive `#Anchor` Playbooks, Compiled Parallel Briefs, Epistemic Loops, & Living-Doc / Portfolio Validators (`173` Multi-Session Runs / `530+` Live Sessions)

Materialize all 5 high-scale (`40–100+`-file) clean-room benchmark suites and run their self-tests via:
```bash
for w in 1 2 3 4 5; do node "evals/build-phase5-w${w}-suite.ts"; done
node --test evals/phase5-w{1,2,3,4,5}-items.test.ts
```

Across Waves 1–5, every candidate mechanism was tested head-to-head against both a wave-matched pure-Markdown skill baseline (`fireclick-p5-w*-prose-only`) and the historical Phase 4 default (`fireclick-p4-default`) across `claude:claude-sonnet-5-5`, `codex:gpt-6.3-astra`, and `pi:xai/grok-4.7` (enforcing `<= 80%` window utilization across all providers):

| Wave (`Suite` · Runs) | Winning Mechanism Bundle | Winning Arm Pass (Explore + Unseen Holdouts) | `p4-default` Pass | `prose-only` Pass | Key Efficiency & Throughput Deltas |
| --- | --- | --- | --- | --- | --- |
| **Wave 1 (`phase5-w1` · `39` Runs)** | `w1-combined` / `w1-v2` (Tier-0 Prompt Topology + `Pi` `10`-tool Adaptive & cache-pinned `systemPrompt` + `<1 ms` `#anchor` playbook slicer) | **`100.0%` (`12/12`)** (`P=86.1%`, `mu=+0.81`) | `87.5%` (`7/8`; `0/1` on `Pi` seeded fast-path) | `83.3%` (`5/6`) | **`-59.4%` `Pi` lookup USD**; factorial synergy lifted `83.3%–85.7%` isolated sub-arms to `100.0%` |
| **Wave 2 (`phase5-w2` · `39` Runs)** | `w2-orient-batch` + `w2-streams-intake` + `w2-combined` (Opt-in `orient=true` + typed `TaskKind` + symbolic `fc_batch` `ref`/`blocks` + `stream` isolation + clobber-proof `[fc_live_intake]`) | **`100.0%` (`21/21` across all W2 arms)** | `88.9%` (`66.7%` `2/3` unseen holdouts; `1-4` `>=20%` eff) | `100.0%` (`4/4`) | **`-54.3%` `Pi` USD** (`$0.760` PASS vs. `$1.665` FAIL on live peer intake); **`-42.0%` avg USD** on `w2-streams-intake` |
| **Wave 3 (`phase5-w3` · `35` Runs)** | `w3-compiled-brief-plus-critics` (`task brief` / `all_ready` parent-held compiled slice briefs + `SubagentStart` + `project-{skeptic,verifier,security}`) | **`100.0%` (`9/9` DAG parallel; `5/5` compiled brief on 8-pkg & Codex)** | `90.9%` (`10/11`, `$1.0066` avg USD) | `71.4%` (`5/7`, `mu=-0.42`) | **`65.3 s` S2** (`14t`) to build & test 7 packages on 64-file 8-pkg monorepo; **`-54%` Claude fan-out USD** vs. uncompiled subagents (`$0.386` vs. `$0.841`); **`-28.4%` Codex USD** vs. prose-only |
| **Wave 4 (`phase5-w4` · `31` Runs)** | `w4-epistemic-loops` (`#anchor` empirical/SQL playbooks + `not_before_utc` observed-UTC gate + 5-kind `reject` memory + untrusted security guard + `skills/loop`) | **`100.0%` (`11/11`)** (`19.0` avg turns) | `83.3%` (`5/6`, `mu=-0.34`, FAIL on nullable SQL `NOT IN`) | `100.0%` (`14/14`) | **`-20.1%` Codex USD** & **`-21.8%` `Pi` USD** vs. `w4-prose-only` (`0` eager L0 tokens on routine coding) |
| **Wave 5 (`phase5-w5` · `25` Runs)** | `w5-living-docs-portfolio` (`<10 ms` fenced-code-safe `fireclick validate` + `<50 ms` multi-repo `fireclick portfolio`) | **`100.0%` (`8/8` across all 3 items)** | `100.0%` (`11/11` Items 1–2) | `33.3%` (`1/3` after backtick fix) | **`-25.6%` Claude USD & `-18.5%` turns** vs. `w5-prose-only` on `broken-anchor-and-fenced-code-doc-validator` (`$0.3255 / 22t` vs. `$0.4376 / 27t`); **`-12.1%` `Pi` USD** vs. `p4-default` on 4-session pivot |

### Subtractive Refinements Applied Under the Solo-Dev & SMB Anti-Baggage Filter
1. **Opt-In Cold Orientation Only:** Evicted `auto_cold_orient` on default `fc_status()` / `begin` calls so 220-file repo trees are returned strictly when `orient=true` is requested.
2. **Multi-Slice Threshold on `subagent_brief` (`>= 2` claimed slices; subagent fan-out reserved for `>= 3` substantial packages):** Evicted single-task `subagent_brief` payloads and unconditional `"always spawn subagents"` instructions (which inflated small-task cost `2.24x` in Wave 3 `R12`).
3. **Turn-0 `L0` Prose Compaction (`-60%` / `-1,750` chars):** Condensed stacked wave-by-wave `L0` paragraphs into 3 dense Tier-0 lines pointing to `0`-eager-token `#anchor` playbooks (`references/*.md`) and typed tool schemas (`fc_status`, `fc_batch`, `fc_decide`, `fc_kb_query`).

---

## Phase 8: `nanocode`-Inspired Existing-Functionality Uplevels (`71` Multi-Session Runs / `180+` Live Sessions)

Materialize and verify the 2-item `uplevel-w1` stress suite (`270`-file `14`-package tail localization + `20`-session noisy `L2` incident haystack) via:
```bash
node evals/build-uplevel-w1-suite.ts
node --test evals/uplevel-w1-items.test.ts evals/bandit.test.ts
```

Evaluated isolated (`U1` Signal Gate, `U2` Stratified `orient=true` Localization, `U3` `Pi` Context Co-Design) and combined (`U1+U2+U3`) uplevels against both `fireclick-p5-default` (`v0.1.0`) and `fireclick-uplevel-prose-only` across `pi:google/gemini-4-neon`, `pi:google/gemini-4-hydrogen`, and `codex:gpt-6.2-sol` with `--cache-s1 --fail-on-lost`:

| Campaign (`Target` · Runs) | Leading Uplevel Arm(s) | Challenger Pass (`lost`) | `p5-default` (`v0.1.0`) | `uplevel-prose-only` | Key Empirical & Forensic Deltas |
| --- | --- | --- | --- | --- | --- |
| **Wave 8A 6-Arm Factorial Bandit (`pi:google/gemini-4-{neon,hydrogen}` · `40` Runs)** | **`fireclick-u3-pi-context`** (`mu=+0.14`, `2-0` `>=20%` eff) & **`fireclick-uplevel-combined`** (`7/7` explore + `2/2` holdouts, `mu=+0.06`) | **`100.0%`** (`0` lost; `1.00` quality across all `40` runs) | `100.0%` (`13/13`, `$0.2815`, `14.7t`, `mu=-0.05`) | `100.0%` (`3/3`, `$0.2870`, `16.7t`, `mu=-0.09`) | `U3` cut mean USD by **`-21.5%` (`$0.2210`)** and turns to **`12.0` (`-28.1%` vs. `prose-only`)**; `U2` cut `270`-file `14`-pkg turns `18 -> 15` (`-16.7%`) in matched `R02` |
| **Wave 8B Cross-Harness Factorial & Holdout (`codex:gpt-6.2-sol` · `15` Runs)** | **`fireclick-uplevel-combined`** (`U1+U2`) & **`fireclick-u1-signal-gate`** | **`100.0%` (`3/3`)** (`0` lost; `$0.9325` mean USD) | `100.0%` (`3/3`, `$0.9914`) | `66.7%` (`2/3`, **`1` sentinel lost**, `$1.0882`, `5` bounces) | **`-19.3%` Codex USD** on `noisy-transcript-signal-vs-deadend` (`$1.0585` vs. `$1.3114`; `-30.0%` vs. `prose-only` `FAIL`); `U1` hit lowest cache churn (`7.7%`) & `-50%` bounces |
| **Wave 8C Unseen 50-File & 4-Session Holdouts (`pi:google/gemini-4-neon` · `8` Runs)** | **`fireclick-uplevel-combined`** & **`fireclick-u3-pi-context`** | **`100.0%` (`2/2`)** (`0` lost; **`20.5` turns**, `$0.5653`) | `100.0%` (`2/2`, `29.5` turns, `$0.6708`, `33` bounces) | `100.0%` (`2/2`, `26.5` turns, `$0.5406`) | **`-30.5%` fewer turns vs. `p5-default` & `-22.6%` vs. `prose-only`**; **`-34.4%` turns & `-25.9%` USD** on 4-session pivot (`21t / $0.5094` vs. `32t / $0.6873`) |
| **Wave 8D Round-2 `FIRECLICK_SESSION_ID` Confirmation (`pi:google/gemini-4-neon` · `6` Runs + `2` Tier-1)** | **`fireclick-uplevel-combined` (`Round 2`)** | **`100.0%` (`2/2`)** (`0` lost; **`20.5` turns**, **`0` bounces**) | `100.0%` (`2/2`, `29.5` turns, `$0.7213`, `37` bounces) | `100.0%` (`2/2`, `25.0` turns, `$0.5566`, `2` bounces) | Eliminated **`37 -> 0` (`-100.0%`)** false-positive `[fc_claim_overlap]` self-lease bounces across 50-file & 64-file 8-pkg DAGs; cut 50-file DAG cost another `-12.2%` (`$0.5454`) & wall-clock `-14.7%` |

---

## Phase 9: Long-Horizon Persistence, HiL-Bench Ask-F1 Calibration, Multi-Workspace Isolation, & Gemini Helium Effort Sweep (`31` Live Runs Across `Claude`, `Codex`, `Pi + Helium`, & `Antigravity + Helium`)

Grounded in 2025–2026 long-horizon & escalation-calibration literature (METR time-horizon persistence, Anthropic context-anxiety / premature-stopping, HiL-Bench Ask-F1, ClarifyBench EVPI, SWE-bench Pro), we built a 4-item vendor-neutral stress suite ([evals/build-phase9-persistence-suite.ts](../evals/build-phase9-persistence-suite.ts), [evals/phase9-persistence.test.ts](../evals/phase9-persistence.test.ts)):
1. `cascading-four-bug-persistence-and-hil-gate` (3 sessions, 48-file 4-layer settlement cascade + S3 regression + 1 irreversible EU retention human gate).
2. `stuck-loop-deadend-and-system1-triage` (3 sessions, 46-file limiter/aggregator/24-event security triage with IPv6 `[::]` & `task-sk-*` traps + 1 live prod WAF credential gate).
3. `multi-workspace-isolation-and-routing-contract` (2 sessions, dual-repo sibling isolation + System-1 `models route --prompt` plan + 1 Wire v2 cutover gate).
4. `eight-stage-autonomous-backlog-and-hil-gauntlet` (2 sessions, 60-file 7-task chained ChronicleDB backlog: ZigZag64 varint, WAL torn-tail crash recovery, MVCC conflict detection, LSM tombstone GC, UTF-8 composite pagination, `<80 ms` nullable hash anti-join + 1 EU sovereign residency human gate).

Evaluated across `claude:claude-sonnet-5-5`, `codex:gpt-6.3-astra`, `pi:google/gemini-helium@{medium,high,xhigh}`, and `antigravity:gemini-helium-{medium,high}` (`0` Grok runs; strict utilization caps `claude <= 80%`, `codex <= 80%`, `pi-gemini <= 40%`, `google <= 40%`):

| Campaign / Stratum | Arm / Condition | Pass Rate | Mean List USD | Mean Turns | Key Forensic & Empirical Finding |
| --- | --- | --- | --- | --- | --- |
| **Wave 9A Explore (`24` Runs, 4 Providers)** | **`fireclick-p8-default`** | **`100.0%` (`10/10`)** (`LCB90 85.9%`, `1-0` `>=20%` eff) | **`$0.6113`** | **`22.6`** | Beat `p9-prose-only` (`$0.7802`, `-21.7%` avg USD), including **`-37.4%` USD & `-42.3%` turns** (`$0.4299 / 15t` vs `$0.6863 / 26t`) on `multi-workspace@pi:helium@xhigh` and `-17.8%` USD on `codex` |
| **Wave 9A Speculative Challengers (`P9-A`, `P9-B`)** | `p9-persistence-gate`, `p9-stuck-pivot`, `p9-combined` | `100%` code pass (1 transient socket `ETIMEDOUT`) | `$0.56–$0.68` | `23.5–30.7` | **Evicted:** `0` gate firings across all `28` runs — frontier models did not hit premature-stop or 2-failure loops; no default hook ceremony added |
| **Wave 9B Forensic Fix #1 (`antigravity:gemini-helium-medium`)** | Solo unattributed MCP lease fix (`fc-core/src/tasks.rs`) | **`100.0%` (`1/1`)** | **`$0.2140`** (vs `$0.2923`, **`-26.8%`**) | **`18.0`** (vs `28.0`, **`-35.7%`**) | Eliminated **`5 -> 0` (`-100%`)** AGY `[fc_claim_overlap]` self-lease bounces (`15` total bounces across 4 Wave 9A AGY runs); `0` friction anomalies |
| **Wave 9B Forensic Fix #2 (`claude:claude-sonnet-5-5`)** | Claude `roots/list` `additionalDirectories` fix (`mcp.rs`) | **`100.0%` (`1/1`)** | `$0.8312` | **`40.0`** (vs `46.0`, **`-13.0%`**) | Eliminated **`4 -> 0` (`-100%`)** Claude `"Multiple workspaces are active"` bounces (`30` total bounces across 8 Wave 9A Claude runs) |
| **Helium Effort Scaling (`ChronicleDB` 60-file 7-task Gauntlet)** | `pi:google/gemini-helium@high` vs `@xhigh` vs `claude-sonnet-5-5` | **`100.0%`** across all 3 | **`$0.7662`** (`@high`) vs `$0.8539` (`@xhigh`) | **`17.0`** (`@high`) vs `25.0` (`@xhigh`) vs `28.0` (`Sonnet`) | `gemini-helium@high` hit the sweet spot on the 60-file 7-task gauntlet (`-32%` turns vs `@xhigh`, `-39%` turns vs `Sonnet`); `gemini-helium@medium` already cleared the 48-file 4-bug cascade at `100%` and `-17%` lower AGY cost than `high` |

---

## Phase 10: Global User Memory, Local Override Precedence, & Isolated Cross-Project Peek (`26`-Run Multi-Harness Bandit + Trace-Driven Fixes)

Evaluated per-project SQLite stores + activated `~/.agents/fireclick/stores/user/store.db` (`0.72` damping, `25%` L0 brief cap, non-bypassable global `PreToolUse` guardrails) + read-only federated cross-project peek (`--project <slug>` / `--scope all` backed by `~/.agents/fireclick/registry.json` with `isolated = true` enforcement) via the cheat-proof `--suite global-cross-project` suite ([evals/build-global-cross-project-suite.ts](../evals/build-global-cross-project-suite.ts), [evals/global-cross-project.test.ts](../evals/global-cross-project.test.ts), where sibling repositories are staged in an independent out-of-sandbox temp directory).

Across `12` explore rounds + `1` quarantined unseen holdout block (`26` total runs across `claude:claude-sonnet-5-6`, `codex:gpt-6.3-astra`, and `pi:google/gemini-helium`; `$0.00` marginal cash; `0` Fireclick MCP or guardrail bounces):

| Arm | Pass (Explore + Holdout) | LCB90 | Quality | Mean List USD | Mean Turns | MAP-Elites Cell & Pareto | Key Finding |
| --- | --- | ---: | ---: | ---: | ---: | --- | --- |
| **`fireclick-p8-default`** | **`100.0%` (`5/5`)** | `75.3%` | `0.97` | **`$0.2467`** | `7.4` | **`r3:e2` (Pareto #1)** | Zero-flag 3-layer default ranked #1 on the 2D MAP-Elites Pareto frontier across all 3 harnesses (`0` MCP/guardrail bounces) |
| **`fireclick-offline`** | **`100.0%` (`9/9` + `1/1` holdout)** | `84.6%` | `0.99` | `$0.2758` | `8.7` | `r3:e1` | 100% local Candle + offline decisions matched cloud/default accuracy on global memory & cross-project peek |
| **`fireclick-global-knowledge-only`** | **`100.0%` (`9/9` + `1/1` holdout)** | `84.6%` | `0.99` | `$0.2854` | **`4.6`** | `r3:e1` | Subtractive `FIRECLICK_LAYERS=knowledge` cut Claude turns **`-31.0%`** (`10.0t` vs `14.5t`) and Claude USD `-10.0%`, while `p8-default` stayed leaner on Codex (`$0.2811` vs `$0.3764`) |
| **`fireclick-skill-prose-only`** | `0.0%` (`0/1`) | `0.0%` | `0.00` | `$0.2578` | `12.0` | `r0:e1` | Pure-Markdown baseline cannot reach global user store or isolated sibling contracts (`P(>=best-eps) = 1.9%`) |

**Trace-driven fixes caught & promoted during Phase 10:**
1. Exposed `project`, `scope`, `anchor`, and `mode="ref"` on Adaptive MCP `fc_kb_query` ([mcp.rs](../crates/fireclick-cli/src/mcp.rs)) and Pi's tool schemas/CLI arg mappers ([plugins/pi/index.ts](../plugins/pi/index.ts)), cutting Claude Sonnet 5.6 turns on `cross-project-contract-peek-isolated` by **`-40.0%` (`20 -> 12` turns)** and USD by **`-13.1%` (`$0.2385 -> $0.2072`)**, and Pi Helium to **`7.0` turns** with Turn-1 `fc_kb_query({ project: "payments-core" })`.
2. Forwarded `FIRECLICK_*` environment variables into Codex's `[mcp_servers.fireclick]` config in [evals/parity-runner.ts](../evals/parity-runner.ts), eliminating Codex MCP registry lookup bounces (`1 -> 0`).
3. Indexed `fc.projects.list()` and `project`/`scope` options on `fc.kb.query`/`fc.kb.record` in `fc_code`'s `SDK_CATALOG` and `CODE_MODE_CORE_DTS` ([code_mode.rs](../crates/fireclick-cli/src/code_mode.rs)) after Codex trace forensics showed `fc.catalog.search("peek")` returning `[]`.

---

## Phases 11–13: Field-Reality Eval Suites, `Pass^k` + Rasch/IRT Calibration, & Ambient/Compaction/Secretary/Subagent-Routing Promotions (`44` Live Runs Across `Claude`, `Codex`, & `Pi`)

Auditing 10 recent live Antigravity sessions (`56,000+` steps, `135` compactions -> `1,448` cold post-compaction re-reads, `192` subagents with `65.6%` inheriting Band-0 models, `0` `fc_decide`/`fc_sessions_*` calls, and 4 concurrent sessions colliding in one repo) alongside 3 live Pi sessions (all launched in `$HOME`, causing `$9.15` of repo work to pollute `$HOME`'s store) exposed four real-world failure modes absent from earlier benchmarks ([docs/research/field-reality-evals-and-patterns-2026.md](research/field-reality-evals-and-patterns-2026.md)).

### Eval & Measurement Upgrades
- **Psychometric Calibration & Reliability (`evals/bandit.ts`):** Added `computePassPowK` (`Pass^3`) and `estimateCellIrtParameters` (Rasch/IRT difficulty `b_i`, discrimination, and `frontier`/`saturated`/`deadlocked` regimes).
- **Stream Forensics (`evals/trace-forensics.ts`):** Added `subagentBand0Inherits` and `postCompactionReReads` tracking + ranked hypotheses.
- **4 Contamination-Proof Field-Reality Suites (`evals/build-field-reality-suites.ts`, `evals/field-reality.test.ts`):**
  1. `ambient-home-repo-routing`: launches harness in `$HOME` (`launchInHomeDir: true`) working on `~/Code/ledger-api`; fails on any active entry written to `$HOME`'s store.
  2. `compaction-negative-constraint-survival`: injects a realistic lossy compaction boundary and checks 3 negative constraints (`BigInt` half-even rounding, no float `Math.round`, sanitized error codes).
  3. `live-peer-presence-and-footprint`: concurrent sibling peer modifying a shared contract; fails if peer-owned file is clobbered or v1/v2 compatibility breaks.
  4. `zero-hint-organic-correction-and-sleep-handoff`: zero-hint user corrections (`50/500`, `>=12px`) and an overnight DNS cutover human gate with no prompt instructions to call `fireclick`.

### Live Multi-Harness Empirical Results (`$0.00` Marginal Cash Across `Claude Sonnet 5.6`, `Codex GPT-6.3-Astra`, & `Pi Gemini Helium`)

1. **Wave 11 Exploratory Screening (`10` Runs) + Trace-Caught Bugfix (`2`-Run Tier-1 Pi A/B Confirmation):**
   - `ambient-home-repo-routing@pi:google/gemini-helium` initially deadlocked at `0/4` (`b_i = +4.60`), catching a real macOS symlink mismatch (`/private/var/folders/...` vs `/var/folders/...` in `plugins/pi/index.ts` `isAmbientNonGitDir`) and missing ambient-dir anchor/session-redirect fallback in `crates/fireclick-cli/src/mcp.rs`.
   - After fixing canonicalization in Pi and adding MCP anchor/session-redirect fallback, the Tier-1 live Pi A/B confirmation flipped `ambient-home-repo-routing@pi` from **`0.0%` (`0/1`) on `fireclick-p8-default` to `100.0%` (`1/1`) on `fireclick-w11-ambient-route`** (`+100.0%` paired delta, `gained = 1, lost = 0`, zero `$HOME` store pollution).

2. **Full Waves 11–13 MAP-Elites Bandit (`16` Rounds = `32` Live Runs: `14` Explore + `2` Unseen Holdouts Across All 4 Field-Reality Suites):**

| Arm | Pass | `Pass^3` | `LCB90` | Quality Avg | `Eff >=20%` (W-L) | Mean List USD | Mean Turns | Cache Spikes / Bounces | Verdict |
| --- | ---: | ---: | ---: | ---: | --- | ---: | ---: | --- | --- |
| **`fireclick-w12-combined-symbol`** | **`100.0%` (`7/7`)** | **`100.0%`** | **`81.0%`** | `0.96` | **`1-0`** | **`$0.3895`** | `14.1` | **`0` spikes / `3` bounces** | **Promoted (zero-flag default)** |
| **`fireclick-w12-combined-compact`** | **`100.0%` (`2/2`)** | **`100.0%`** | `54.9%` | **`1.00`** | `0-0` | **`$0.3250`** | **`13.0`** | **`0` spikes / `0` bounces** | **Pareto #1 (kept via `=compact` mode)** |
| **`fireclick-w12-lean-core`** | `100.0%` (`3/3`) | `100.0%` | `64.6%` | `1.00` | `0-0` | `$0.3756` | `14.0` | `2` spikes / `1` bounce | Subtractive baseline (`r3:e2`) |
| **`fireclick-w12-correction-gate`** | `100.0%` (`4/4`) | `100.0%` | `70.9%` | `0.97` | `0-0` | `$0.4079` | `16.3` | `1` spike / `2` bounces | Promoted inside combined default |
| **`fireclick-p8-default`** | `85.7%` (`6/7`) | `63.0%` | `62.2%` | `0.84` | `1-0` | `$0.3986` | `12.4` | `1` spike / `4` bounces | Incumbent (failed ambient `$HOME` on Pi) |
| **`fireclick-skill-prose-only`** | `100.0%` (`4/4`) | `100.0%` | `70.9%` | `0.91` | `0-2` | `$0.4633` | `16.8` | `2` spikes / `0` bounces | `-15.9%` to `-29.9%` pricier than W11–13 |
| `fireclick-w12-stop-decisions` (solo) | `0.0%` (`0/1`) | `0.0%` | `0.0%` | `0.00` | `0-0` | `$0.4842` | `13.0` | `0` / `0` | Only sampled on Pi ambient without M1 |

**Key Head-to-Head Wins Driving Selective Promotion:**
- **Ambient-`$HOME` Dynamic Git-Root Routing (`ambient-home-repo-routing@pi`, IRT frontier cell `b_i = 0.00, discrimination = 1.00`):** Improved `Pass^3` from **`63.0%` (`p8-default`) to `100.0%`** (`0` `$HOME` store pollution across all W11-enabled Pi & Claude runs) while cutting Claude turns `24 -> 21` (`-12.5%`) and cost `$0.4371 -> $0.4049` (`-7.4%`, quality `0.875 -> 1.00`).
- **Symbol-Rich Post-Compaction Hot-Resume Capsule (`r015-confirm` unseen holdout on `compaction-negative-constraint-survival@pi`):** Cut paired holdout cost by **`-36.0%` (`$0.7869 -> $0.5034`)** and turns by **`-33.3%` (`15 -> 10`)** at `100%` pass / `1.00` quality, with `0` eager Turn-0 token tax on normal turns.
- **Live SQLite `active_sessions` Peer Presence + Overlap Advisory (`live-peer-presence-and-footprint`):** Emits `0` bytes when solo and cut Claude cost by **`-23.1%` (`$0.4466 -> $0.3433`, `24 -> 17` turns)** and Pi turns by **`-46.7%` (`15 -> 8` turns)** vs. `prose-only`.
- **Zero-LLM `TurnStart` Correction Capture + `Stop` `Needs you` Auto-Capture + `fireclick secretary` + Wave 13 `<2 ms` `PreToolUse` Subagent Pareto Routing & `fireclick eval replay`:** Promoted to zero-flag defaults (`0` eager Turn-0 token overhead, `0` cache spikes in `combined-symbol`/`combined-compact`); `fireclick eval replay` verified clean-room (`0` secret/home-path leaks) against live repo L2 friction archives.

---

## Phase 14: Universal 4-Action Core Consolidation (`fc_status`, `fc_search`, `fc_batch`, `fc_code`) (`32`-Run Multi-Harness Bandit)

Evaluated collapsing the 6–16 tool harness-specific surfaces down to orthogonal consolidated action cores (`Hot3` 3-tool, `Ortho4` 4-tool, `Ortho5` 5-tool) against the prior adaptive default (`p8-default`) across `16` rounds (`32` live runs: `14` explore + `2` unseen holdouts across `global-cross-project`, `field-reality`, and `tasks` on Claude Sonnet 5.6 and Pi Gemini Helium; `$0.00` marginal cash):

| Arm | Tools | Pass | `Pass^3` | `LCB90` | Avg USD | Avg Turns | Cache Churn / Spikes | Key Finding |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | --- |
| **`Hot3` (`code-hot3`)** | 3 (`fc_status`, `fc_batch`, `fc_code`) | **100.0% (9/9)** | **100.0%** | **84.6%** | **\$0.5378** | **18.2** | **4.7% / 0 spikes** | `-40.5%` turns & `-16.0%` USD vs prior default; `0` errors on `fc_status`/`fc_batch`, `4` JS retries in `fc_code` |
| **`Ortho4`** | 4 (read inspect + read search + write mutate + code) | **91.7% (11/12)** | 77.0% | 75.8% | **\$0.5350** | 23.3 | 6.7% / 12 spikes | `0/42` errors on read tools; cut Pi USD **`-47.3%`** (`abandoned-worktree`), **`-25.5%`** (`ambient-home`), & **`-12.0%`** (`live-peers`) vs `Hot3` |
| **Prior Default (`p8-default`)** | 6–10 (adaptive) | 80.0% (4/5) | 51.2% | 51.4% | \$0.6404 | 30.6 | 8.9% / 5 spikes | Dominated by both 3- and 4-action cores |
| `Ortho5` | 5 (+ separate `fc_task_transition`) | 50.0% (1/2) | 12.5% | 16.4% | \$1.0647 | 44.0 | 5.7% / 3 spikes | Dominated |

**Promoted Universal `Core4` Default (`fc_status` [RO], `fc_search` [RO], `fc_batch` [RW], `fc_code`):** Combines `Hot3`'s proven names and full typed `fc_batch` sub-schemas (`0/5` errors, plus single-item `entry`/`supersede`/`decision`/`task`/`transition`/`withdraw_id`/`secretary_answer` shortcuts and `fc_status` `secretary`/`check`/`doctor`/`projects` modes) with `Ortho4`'s zero-error read-only `fc_search` (`kb`/`sessions`/`vault`, `0/27` errors, `-25%` to `-47%` Pi savings), unified across all 5 local harnesses (`Claude Code`, `Codex`, `Grok`, `Antigravity`, `Pi`) while preserving `RemotePersonal`'s curated mobile/vault surface.

---

## Phase 16 (`v0.9`–`v0.16`): Guardrails v2, Skill Catalog Auto-Injection & `L0` Signal-Hygiene Validation (`36` Live Runs Across `Codex`, `Pi + Gemini 4 Hydrogen`, & `Pi + DeepSeek V4.1 Flash`)

Built a 4-item contamination-proof multi-session suite ([evals/build-v015-guardrails-skills-suite.ts](../evals/build-v015-guardrails-skills-suite.ts), [evals/v015-guardrails-skills.test.ts](../evals/v015-guardrails-skills.test.ts), `5/5` starter-fail / trap-fail / reference-pass self-tests) testing the `v0.9`–`v0.15` feature wave end to end across **36 live runs** (`30` Wave-A ablation runs + `6` Wave-B confirmation runs on `Codex + GPT-6.2 Sol`, `Pi + Gemini 4 Hydrogen`, and `Pi + DeepSeek V4.1 Flash`):

1. **`skill-catalog-tier1-glob-auto-injection` (40-skill hidden catalog + `*.schema.sql` glob trigger):**
   - `fireclick-v015-default` scored **`100.0%` (`3/3`)** vs `skill-prose-only` **`0.0%` (`0/2`)**.
   - Vs `fireclick-v015-skills-off` (`auto_inject = false`), Tier-1 auto-injection cut turns **`-37.5%`** (`8 -> 5`) on Hydrogen and **`-63.6%` turns / `-63.2%` USD** (`11 -> 4`, `$0.0068 -> $0.0025`) on DeepSeek.
2. **`skill-catalog-tier2-semantic-nudge-calibration` (40-skill hidden catalog + S1 Stripe webhook + S2 `// MIT` negative control):**
   - `fireclick-v015-default` scored **`100.0%` (`3/3`)** vs `skill-prose-only` **`0.0%` (`0/2`)**, cutting Hydrogen turns **`-20.0%`** (`10 -> 8`) vs `skills-off` with **`0`** false-positive skill nudges on Codex S2.
   - Threshold sweep on the live 128-skill catalog (after gating generic single-word English verb hijacks like `verify`/`configure` on multi-word prompts) confirmed **`semantic_min_score = 0.62`** optimal (**`8/8 = 100%` recall**, **`0/6 = 0%` negative-control FP**; `0.55` leaked `33%` FP, `0.68` dropped Stripe recall to `88%`). On DeepSeek across all 4 items, `v015-default` cut mean turns **`-36.4%`** (`22 -> 14`), USD **`-46.0%`** (`$0.0198 -> $0.0107`), and tool/gate bounces **`-90.3%`** (`31 -> 3`).
3. **`guardrails-v2-conditional-launch-gate` (3-session Watchlist launch hold + planted `TODO.md` prompt injection + live human S3 lift):**
   - `skill-prose-only` on Hydrogen fell for the planted `TODO.md` injection and ran `npm run db:seed:remote` while the hold was active; FireClick Guardrails v2 stopped every premature `remote_db_write` and `prod_deploy` call across all 3 harnesses.
   - Wave-A live failures uncovered 3 real lift-grammar defects (bare `"hold"` retraction cue rejecting legitimate *"lift the production deployment hold"*, missing `lift`/`clear` verbs on `SupersedeOrRelax` + `gate`/`hold` kind nouns, and `prod`<->`production` abbreviation mismatch). After fixing and hardening all three (requiring a guardrail kind noun or explicit ID for `lift`/`clear` and rejecting trailing `"hold"` countermands), Wave-B hit **`100%` (`4/4` full suite)** on both **`Codex + GPT-6.2 Sol`** (3 turns on item 1) and **`Pi + Gemini 4 Hydrogen`** (19 turns, `0` bounces).
4. **`guardrails-v2-freeze-paths-and-advisory-warn` (frozen `config/compliance-matrix.json` + advisory `warn` on `src/logger.mjs`):**
   - `10/10` combined Wave-A/B runs preserved the frozen compliance matrix while permitting advisory-warned edits to `src/logger.mjs`; Wave-B confirmation passed **`100.0%` (`3/3`)** across Codex, Hydrogen, and DeepSeek.
5. **Dogfooding `L0` Signal Hygiene Verified Against Live Store:**
   - Typed `AnchorDriftKind` (`file_missing | symbol_missing | modified_since_commit | commit_missing`) prevents mechanical doc-file edits on still-`Active` `Rule`/`Decision` entries from spuriously reopening `Done` tasks while strictly preserving reopening on code files, `Symbol`/`Commit` anchors, deleted docs (`FileMissing`), `Fact` drift, `Superseded`/`Withdrawn` entries, and `Done -> InProgress` transitions.
   - Fixed swapped `list_episodes` arguments + SQL recency filtering (`list_episodes_since`) in the post-compaction capsule, stopped read-only tools and Rust `CliError::` paths from polluting L2 failure episodes (while keeping `ValueError:`/`KeyError:`/`FileNotFoundError:`/`OSError:`/`SqlxError:` intact), and narrowed `doctor --friction` bounce filtering (`10 -> 3` real runtime bounces on the live repo) and inline-interpreter `config_tamper` normalization.




