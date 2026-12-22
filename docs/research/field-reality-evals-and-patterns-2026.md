# Field-Reality Evaluation Methodology, Ideation Diversity, & Agent Architecture Patterns (2026)

This document synthesizes primary 2025–2026 empirical literature alongside our forensic audit of 10 recent live Antigravity sessions (`56,000+` steps, `135` compactions, `192` subagents) and 3 recent substantive Pi sessions (`344` turns) to close the gap between synthetic lab saturation and real multi-project daily use.

## 1. Ground-Truth Field Audit Findings vs. 2025–2026 Literature

| Field Finding (10 AGY + 3 Pi Sessions) | Primary Literature Correlate | Structural Root Cause |
| --- | --- | --- |
| **`135` compactions -> `1,448` cold file/shell re-reads (`~10.7`/compaction)** | **CompAct-Bench / APEC / Selective Node Retention:** Lossy prose compaction disproportionately drops *negative constraints* while causing the *"Slower, Not Dumber"* cold re-read storm; keeping ~77% of decision/constraint nodes while dropping `<1%` of raw command logs beats prose summaries. | No deterministic, zero-LLM **Post-Compaction Hot-Resume Capsule** injecting Git state, active task, open decisions, and negative rules at compaction wakeup. |
| **All 3 substantive Pi sessions launched with `cwd = $HOME`**, polluting `$HOME`'s store (`$9.15` BGG session) or suppressing Fireclick (`0` calls) | **Ambient-Workspace & Multi-Repo Routing:** Real developers launch persistent shell/Pi sessions in `$HOME` and work across multiple `~/Code/<repo>` projects; static `cwd` scoping silently fails. | Hooks and Pi/MCP tools resolve project scope from static `cwd` instead of inferring the target Git root from edited/read paths and refusing repo-anchored writes into `$HOME`. |
| **4 concurrent AGY sessions + 5 subagents collided inside `labyrinth-life`** until manual human intervention | **ParallACT (UT Austin/NVIDIA 2026) & Nool Long Eval / RTADev:** Decentralized agents in shared repos suffer silent semantic incompatibility and build poisoning without real-time **presence awareness** of sibling footprints. | No lightweight SQLite `active_sessions` heartbeat table surfacing `## Active Peers in This Repo` when another live session touched the same repo recently. |
| **`0` `fc_decide` calls, `0` `fc_sessions_*` calls, and lost user corrections** (`50/500`, `never shrink card text`, `normalize ratings`) | **Code-Over-Prose Enforcement & Away-Human Secretary:** Prose-only rules decay under cognitive load; decisions reported in chat lose their trade-off context once work continues or compacts. | Decision capture and user-correction capture rely on voluntary agent tool calls rather than deterministic `Stop` parsing + System-1 correction gating + a live cross-project Secretary surface. |
| **`65.6%` of `192` AGY subagents inherited expensive Band-0 models** (`fireclick models route` called only `9` times outside `fireclick`) | **Delegent / Pareto Routers & Prompt-Cache Preservation:** Switching models mid-conversation invalidates KV caches, whereas **subagent spawns have fresh context windows** — making subagent delegation the zero-cache-penalty boundary to cut frontier spend by 60–67%. | Model routing is a prose guideline instead of a `<2 ms` deterministic `PreToolUse` hook on subagent spawns. |

## 2. Measurement & Evaluation Upgrades

1. **Reliability (`pass^k`) alongside `pass@1` and `LCB90`:** Tracks multi-run reliability `pass^3` (and exact empirical `pass^k` over repeated cells) so flaky 70% arms (`pass^3 = 34.3%`) cannot hide behind lucky single-shot passes.
2. **Online Rasch / IRT Item Difficulty & Discrimination (`estimateCellIrtParameters`):** Estimates per-item difficulty (`b_i`) and discrimination across paired bandit rounds, automatically flagging saturated (`100%` universal pass), deadlocked (`0%`), and high-signal frontier items.
3. **Process-Hygiene Forensics (`trace-forensics.ts`):** Adds deterministic measurement of post-compaction redundant re-reads, subagent Band-0 inheritance rate, and ambient-store purity.
4. **Four New Contamination-Proof Field-Reality Suites:**
   - `--suite field-ambient-cwd`: Harness launches in fake `$HOME` while working on two sibling repos under `~/Code/*`; grades correctness + **zero `$HOME` store pollution** + per-repo recall.
   - `--suite field-compaction`: Simulates realistic lossy mid-task compaction where 2 of 3 earlier user negative constraints are dropped from the summary; grades **100% constraint survival** + low post-compaction re-read count.
   - `--suite field-peer-collision`: Active sibling peer heartbeat + overlapping worktree footprint; grades semantic compatibility without clobbering the peer's active slice.
   - `--suite field-organic-secretary`: Zero-hint cold-repo prompts (no mention of Fireclick) with live user corrections + overnight `"going to sleep"` handoff; grades organic rule/decision capture and Session-2 survival.
5. **Golden-Field-Replay (`fireclick eval replay`):** Converts redacted local friction episodes from `sessions.db` into clean-room, runnable regression suites (`evals/items-field-replay/`).

## 3. Diversified Ideation Matrix (Multi-Strategy Challenger Arms)

Every wave tests structurally distinct arms generated across four ideation lenses — **First-Principles Code-Over-Prose**, **Subtractive Minimalism**, **Adversarial Inversion**, and **Cross-Domain Systems Analogies** (WAL checkpoints, distributed heartbeats, compiler fingerprints, cascade routers):

| Wave | Baseline & Incumbent | Diversified Candidate Arms |
| --- | --- | --- |
| **Wave 11 (Field Foundation)** | `prose-only`, `p8-default` | `w11-ambient-routing` (dynamic `$HOME` git-root redirect), `w11-compact-capsule` (`<=180t` minimal WAL-style resume capsule), `w11-symbol-capsule` (`<=320t` symbol+diff-stat resume capsule), `w11-peer-presence` (`active_sessions` heartbeat + L0 peer notice), `w11-combined` |
| **Wave 12 (Decisions & Secretary)** | `prose-only`, `w11-winner` | `w12-stop-decision-capture` (zero-LLM deterministic `Needs you` parser at `Stop`), `w12-correction-gate` (System-1 `human_stated` user-correction capture), `w12-combined` + `fireclick secretary` cross-project live triage & answer router |
| **Wave 13 (Delegation & Replay)** | `prose-only`, `w12-winner` | `w13-subagent-route-hint` (`<2 ms` `PreToolUse` Pareto model hint on Band-0 subagent inheritance) + `fireclick eval replay` L2-to-regression generator |
