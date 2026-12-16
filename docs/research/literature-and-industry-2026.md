# 2025–2026 Agent Memory, Task-Graph Truth Maintenance, and Multi-Harness Orchestration Synthesis

This document distills recent peer-reviewed/preprint research (2025–2026) and production coding-harness architectures into concrete, testable mechanisms for `fireclick` across **Knowledge**, **Tasks**, and **Workflow** — bounded by our non-negotiable invariants (single static MIT Rust binary, zero mandatory background daemon, `<150 ms` offline / `<300 ms` online synchronous hook P95, and human-diffable `.fireclick/entries.jsonl`).

---

## 1. Knowledge Layer: From Flat RAG to Temporal Consolidation & Delta Context

### Key Literature Signals
- **Temporal Validity & Non-Destructive Invalidation (*Zep / Graphiti*, 2025; *REMem*, 2026):** Flat vector stores degrade over multi-week projects (`LongMemEval`, `LoCoMo`) because superseded facts remain semantically close to current queries. Tracking explicit validity transitions (`supersedes_id`, validity timestamps, and explicit contradiction links) outperforms destructive overwrites while preserving historical rationale.
- **Detached "Sleep-Time" Consolidation (*Letta Sleep-Time Compute*, 2025; *Complementary Curation & Consolidation*, 2026):** Moving duplicate merging, contradiction detection, and salience indexing out of synchronous turn hooks into asynchronous post-session downtime cuts active test-time token usage while keeping turn startup instantaneous.
- **Task-Conditioned Episodic Recovery & Context Pruning (*PMCoder*, 2026; *SWE-Pruner*, 2026):** Long coding trajectories rot when agents re-read unchanged rules/files or repeat previously failed patch attempts. Conditioning retrieval on the active task node — and indexing distilled *command/patch failure episodes* from L2 — prevents repeated dead-end edits while shrinking prompt footprint.

### Candidate Mechanisms for Bandit Screening (vs. `skill-prose-only`)
1. **Delta-Only `L0` Re-Delivery:** Track per-session surfaced entry content hashes in `hook-state-<session>.json` so multi-turn sessions receive full `L0` on Turn 0 and post-compaction/resume, and *only changed frontier/drifted deltas* on subsequent turns.
2. **Detached Post-`Stop` Consolidation Pass (`worker --after-stop`):** Detect near-duplicate or contradictory `agent_observed` / `agent_inferred` entries offline (never auto-overwriting `human_decided` entries) and flag contradictions for human or orchestrator review.
3. **Structured Episode Facets in `L2` (`sessions.db`):** Tag ingested turns that contain failed test/build commands and final resolution diffs so `L2` fallback queries recover prior dead-end root causes in one hop rather than scanning raw chat prose.

---

## 2. Tasks Layer: Dual-Edge Truth Maintenance & Premise-Linked Horizon Decisions

### Key Literature Signals
- **Execution Order vs. Data/Premise Dependencies (*GRADE: Graph Representation of LLM Agent Dependency and Execution*, 2026; *AgentTether*, 2026):** Linear traces and single-edge todo lists fail when an early assumption changes mid-campaign. Separating *ordering prerequisites* (`requires`) from *evidentiary premises* (`uses`) localizes fault radius to the exact downstream subgraph whose premise invalidated.
- **Transactional Checkpoints & Localized Repair (*ALAS*, 2025; *GAVEL*, 2026):** When an upstream premise fails after downstream work finished, preserving the invalidated node's prior verification metadata (`prior_status`, `verified_by`, touched paths) allows localized re-verification rather than discarding completed work or restarting globally.

### Candidate Mechanisms for Bandit Screening (vs. `skill-prose-only`)
1. **Transitive Multi-Hop `uses` Invalidation + Prior-Status Preservation:** Propagate staleness transitively across `Task --uses--> Entry --uses--> Entry` and `Task --uses--> Task` chains, preserving whether an invalidated task was previously `done` (requiring targeted re-verification before dependent milestones close).
2. **Zero-Bloat Task Context Slices (`fc_task_context`):** Return one task's self-contained execution contract (`spec`, `done_when`, resolved `requires`, active `uses` premises + code anchors, soft-claimed paths, and explicit out-of-scope sibling claims) so bounded workers never ingest unrelated backlog clutter.
3. **Premise-Linked Preemptive "Horizon Decisions" (`Up next`):** Allow the human director to pre-answer high-likelihood (`>= 50%`) upcoming decision forks linked via `uses` to their underlying assumptions. Downstream tasks auto-consume the on-file decision silently while all linked premises hold, and automatically re-open it to `Needs you (premise changed)` if an upstream finding drifts or fails.
4. **Trusted Claim-Layer Closure Gate (`verify_cmd` + System-1 `done_when` Check):** Pair workspace-trusted `verify_cmd` execution receipts (or System-1 `DecisionEngine` claim-vs-evidence verification for non-code tasks) against self-reported `--verified-by` strings.

---

## 3. Workflow Layer: Foreground vs. Background Symphony, Local-Optima Escapes, & Harness Delegation

### Key Literature Signals
- **Builder + Isolated Critic Contexts (*VeriEvolve*, 2026; *VerifierBench*, 2026):** Models reviewing their own patches inside the author's conversation history exhibit strong confirmation bias. Fresh-context critics (especially across a different model family via CLI) catch structural and security defects at a fraction of the `4x–15x` token tax of chatty peer-to-peer multi-agent teams.
- **Calibrated Fast Guardrails & Local-Optima Escape (*Jev-Guard*, 2026; *AgentGuard*, 2026; *Counterfactual Online Conformal Prediction*, 2026):** Rigid binary blocks without an evidence-backed challenge path trap agents into awkward local workarounds when an earlier agent-inferred rule turns out wrong. Authority-tiered guardrails keep `human_decided` invariants strict while letting orchestrators supersede `agent_observed` / `agent_inferred` premises with falsifying evidence.

### Verified 5-Harness Subagent & Sub-Orchestrator Capability Matrix

| Harness | Native Delegation Primitives | Recursive Sub-Orchestrators? | Optimal `fireclick` Coordination Pattern |
| --- | --- | --- | --- |
| **Claude Code** | `.claude/agents/*.md` (`Task` tool) + `--worktree`; experimental `CLAUDE_CODE_EXPERIMENTAL_AGENT_TEAMS=1` (`Teammate` peers) | Standard subagents are **1-level** (no child sub-spawning); Agent Teams allow peers (higher token burn; custom `--agent` profiles can omit `Task`) | Single Lead Director spawning bounded worktree subagents + fresh CLI peer critic (`codex` / `grok`); avoid chatty lateral teams unless truly independent |
| **Antigravity (`agy`)** | `define_subagent(EnableSubagentTools: true)` + `invoke_subagent(Workspace: "share" \| "branch")` + `run_workflow` + `/swarm` | **Yes** (native multi-tier sub-orchestrators + scripted parallel/pipeline workflows) | Single Director holding user decisions & integration; light subagent tier (`flash` when within quota) for bounded research/execution slices |
| **Codex (`0.172+`)** | `[features.multi_agent_v2]` + `~/.codex/agents/*.toml` profiles + `--worktree` + `codex fork` | **Hierarchical profiles** with explicit model/sandbox scoping (children report to parent, no lateral peer chat) | Single Director + profile-scoped read-only verifier and worktree implementer subagents |
| **Grok** | `--agents <JSON>` / `--agent` + `--worktree` + `--leader-socket` (`~/.grok/leader.sock`) | Hierarchical subagents + local leader-socket session coordination | Single Director + worktree workers coordinated via shared `fireclick` SQLite leases |
| **Pi** | Zero-dep TypeScript extension (`plugins/pi/index.ts`) + subprocess/extension hooks (`--fork`, `--session-dir`) | **Unrestricted** (full programmable control of the harness loop, tool surface, and session topology) | Keep architecture open — test custom in-harness extensions, context compaction, and delegation topologies empirically rather than fixing one pattern prematurely |

### Architectural Hypotheses to Test Factually (Individual + Combined Arms, Zero Pre-Assumed Winner)
1. **Factorial Orchestration Screening:** Literature suggests single-director + fresh-context critic topologies reduce duplicate context burn on cohesive repos while SQLite workstream leases help disjoint monorepo subtrees — **do not pre-assume either topology**. Test isolated mechanisms (worker context slicing, fresh cross-model critic, SQLite subtree leases) *and* combined bundles empirically across harnesses, leaving **Pi** open to deeper harness-level customization.
2. **Runtime `(Harness × Model-Tier × Live-Quota)` "Unhobbling" (*Anthropic, "Unhobbling agent harnesses"*, 2026):** Optimal harness structure follows an inverted-U curve that shifts toward less prescriptive scaffolding as model capability rises (removing intermediate per-step reviews, verification rituals, `IMPORTANT`/`MUST` boosters, mandatory delegation, and overly narrow single-purpose tools cut cost `~23%–89%` while maintaining or improving accuracy, whereas honest time/token/quota signals prevented `59%` premature handoff abandonment). Adapt scaffolding density, tool consolidation (`14` granular MCP tools vs. compact general + boundary tools), and live quota signals dynamically at runtime per `(harness, model_tier)`.
