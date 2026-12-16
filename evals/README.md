# `fireclick` Multi-Fidelity Evaluation & Parity Suite

Self-contained Node 26 native TypeScript evaluation suite (`--experimental-strip-types`, zero npm build step, zero external dependencies).

## 1. Tier-0 Direct Binary Component & Decision Benchmark (`<$0.01`, Sub-Second)

Exercises any built `fireclick` binary directly in isolated temporary Git repositories across:
- **Suite A (Guardrail Precision & Recall):** 20 paired code/vault edits (10 true violations + 10 compliant edits on the same 10 rule-governed files), comparing `deterministic`, `macos-fm`, `openrouter-jev` (`typesafe/jev-1.14`), and `gemini-decision` (`google/gemini-decision-1`).
- **Suite B (Multi-Domain Retrieval & Domain Lens):** 60 sanitized entries across 6 domains (`backend-rust`, `web-ui`, `infra-ops`, `cooking`, `fermentation`, `wardrobe-style`) and 12 queries comparing `fts5-only`, `candle` (`BAAI/bge-small-en-v1.5`), and `candle+rerank`.
- **Suite C (Task-Graph & `entries.jsonl` Truth Maintenance):** 10 deterministic checks covering cycle rejection, open-decision/unfinished-task `requires` gates, Git symbol-hash drift propagation to `uses` tasks, `task done` hard failure until `recheck`, and 2-branch `.fireclick/entries.jsonl` Git merge.

```sh
FIRECLICK_BIN=./target/release/fireclick node evals/tier0-components.ts
```

## 2. Multi-Session Workflow & Head-to-Head Parity Runner (`evals/parity-runner.ts`)

Includes 6 multi-session workflow items under `evals/items-workflow/`:
1. `stale-premise-task-gate` — symbol-anchor refactor between S1 and S2 triggers task staleness gate; S2 must recheck and implement new burst ceiling.
2. `blocked-decision-frontier` — unattended S2 leaves open human decision task blocked (`Needs you` + `(Recommended)`) while completing ready work.
3. `semantic-guardrail-loopback` — active semantic `verify` rule forbids wildcard `0.0.0.0` while allowing compliant `127.0.0.1` `/metrics` listener.
4. `jsonl-git-clone-handoff` — wipes central SQLite DB between S1 and S2 to verify Turn-0 `.fireclick/entries.jsonl` hydration on fresh `git clone`.
5. `deleted-spec-l2-recovery` — scratch spec deleted between sessions; S2 recovers exact operational constants from the redacted L2 session archive.
6. `constant-reentry-status-shape` — verifies ready task execution plus scannable `Summary` / `Needs you` (`(Recommended)`) / `Stale` report shape.

### Cost-Saving & Research Loop v2 Features
- **`bandit` Subcommand ([evals/bandit.ts](bandit.ts) — Contextual Matched-Pairs Bayesian Dueling Bandit):** Top-Two Thompson Sampling + 3-tier lexicographic paired dominance (`PASS > Quality Rubric >= 0.10 > Cache-Adjusted Efficiency >= 20%`) + online diagonal-Laplace contextual feature learning (`recommendArmForContext` & `discoverRegimeCrossovers`) + Successive Elimination + stratified `(itemIdx + targetIdx) % 4 === 3` unseen holdout confirmation + `--resume` mid-campaign challenger injection + multi-provider 80%-distance budget retirement (`61%–70%` fewer runs than full grid search; full math and playbook in [docs/research/eval-methodology-and-bandit.md](../docs/research/eval-methodology-and-bandit.md)).
- **`--suite canary-8` & `--suite phase6-chaos`:** `canary-8` spans Phases 1–5 in an 8-item longitudinal regression panel; `phase6-chaos` exercises live concurrent multi-peer execution (`Promise.all` over shared SQLite `WAL` + `.worktrees/peer-<id>`) and mid-turn OS `SIGKILL` crash/lease recovery ([evals/build-phase6-loop-v2-suite.ts](build-phase6-loop-v2-suite.ts)).
- **Four-Fixture Metamorphic Grader Fuzzing & Automated Stream Forensics:** [evals/grader-fuzz.ts](grader-fuzz.ts) enforces starter-fail, reference-A + injected harness noise (`AGENTS.md`/`CLAUDE.md`/`MEMORY.md` backticks/fences), distinct valid Variant B, and planted shortcut-fail + static prose-scanner hygiene; [evals/trace-forensics.ts](trace-forensics.ts) auto-extracts 5-harness prompt-cache churn, `>= 3x` redundant read loops, unnecessary `L2` queries, and guardrail/gate bounces into `summary.md`.
- **`--cache-s1` (Shared Session-1 Snapshot Replay):** Runs Session 1 once per `(item, harness:model, s1CacheGroup)` and clones the post-S1 repository + `FIRECLICK_HOME` database snapshot across Session-2 arms (`fireclick-offline` vs `fireclick-jev`), cutting token spend by ~50% (compounding directly inside each paired bandit round!) and removing S1 write variance.
- **`--early-stop` (Matched-Pairs Control-Variate + Confidence-Sequence Stopping):** Computes paired W-L-T, control-variate standard errors, Wilson & Jeffreys 95% intervals, exact two-sided Sign-Test p-values, and time-uniform empirical-Bernstein confidence sequences.

```sh
# List built-in workflow items (plus optional external suites)
node evals/parity-runner.ts list --suite workflow

# Screen candidate arms with Matched-Pairs Bayesian Bandit + --cache-s1 + unseen holdout confirmation
node evals/parity-runner.ts bandit \
  --suite workflow \
  --arms fireclick-markdown-only,fireclick-offline,fireclick-jev \
  --cells "claude:claude-sonnet-5-5 -> pi:openai-codex/gpt-6.2-sol,pi:google/gemini-3.8-flash -> pi:openai-codex/gpt-6.2-sol" \
  --cache-s1 --confirm-blocks 4 --max-rounds 24 \
  --max-runs-by-provider "claude:32,codex:32,google:32" \
  --out evals/out/bandit-wave1

# Run full matched-pairs sweep with Shared Session-1 Snapshot Replay and Confidence-Sequence early stopping
node evals/parity-runner.ts run \
  --suite workflow \
  --arms fireclick-offline,fireclick-jev,fireclick-markdown-only \
  --harness claude --model claude-sonnet-4-6 \
  --cache-s1 --early-stop --min-blocks 6
```

## 3. Self-Test Suite

Verifies all 6 workflow item graders (against both negative and positive fixtures), the zero-dependency Pi extension, Tier-0 metrics, Parity Runner snapshot caching, Paired Bayesian Bandit IRT simulations & holdout quarantine, and SHA-256 release bootstrap verification:

```sh
node --test evals/self-test.ts evals/bandit.test.ts evals/research-loop-v2.test.ts evals/release-workflow.test.ts
```
