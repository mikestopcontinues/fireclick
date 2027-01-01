# Task-Graph Parallelism, Symbolic Batch Refs & Multi-Agent Peers

Load only the `#anchor` section relevant to the current workflow (`fc_search({ target: "ref", query: "dag-and-peers#<anchor>" })` or `fc.ref("dag-and-peers#<anchor>")`).

## Typed Task Kinds

Assign an explicit `kind` when modeling multi-step or multi-agent task graphs (`research` | `decision` | `design` | `build` | `review` | `verify` | `delivery`):

- **Research precedes human decisions:** If an open `decision` depends on local evidence, benchmarks, or codebase inspection (`research`), list that `research` task in the decision's `requires` edges. Execute all local `research` nodes *before* surfacing the decision under **Needs you**, so every question arrives with measured numbers and a concrete `(Recommended)` option.
- **Exhaust every unblocked node:** An open `decision` or external blocker holds up **only** its transitive `requires` dependents. Drain every other `Ready` node in the current stream before ending the turn.

## Symbolic Batch Refs

Construct or extend multi-node task graphs in a single `fc_batch` call:

- Give new tasks or decisions a batch-local `"ref": "t_bench"` (or explicit `"id"`) and reference `"t_bench"` directly inside sibling `"requires"`, `"uses"`, or reverse `"blocks"` arrays within the same `fc_batch` payload.
- Pass `"begin_ready": true` (or `"begin_ready": "all"` for parallel slices) on `fc_batch` to atomically validate that the resulting `requires` graph is acyclic and return the ready task slice(s) + orientation in the same round-trip.

## Live Intake and Streams

`fireclick` supports two concurrent multi-agent peer topologies on one shared SQLite WAL + `.fireclick/entries.jsonl` store:

- **Topology A (Execution Orchestrator + Concurrent Intake/Sourcing Peers):** Separate peer agents can ingest bug reports, queue items, and newly discovered facts via `fc_batch` while an orchestrator is mid-execution. Always check `next_ready` / `newly_sourced_ready` returned by `finish(..., chain_next_ready=true)` so newly sourced unblocked tasks in your active stream are absorbed and completed without lost writes.
- **Topology B (Multiple Independent Project Streams in One Repo):** Tag tasks and frontier queries with `stream` (for example, `stream: "billing-v2"` vs. `stream: "search-index"`). A stream-scoped orchestrator (`fc_status({ stream })`, `fc_batch({ transition: { stream, ... } })`) claims, drains, and checks `Stop` completion strictly within its own `stream` while still honoring repository-wide `L1` binding rules.

## Compiled Subagent Briefs

- **Mode 1 vs. Mode 2 parallelism crossover:** Keep tight, cohesive 1–4 small file edits on Mode 1 (direct execution -> targeted cross-family Validator). Switch to Mode 2 (Orchestrator-Arbiter + concurrent parallel subagents) when work spans `>= 3` substantial disjoint modules with non-overlapping `claim_paths` OR `>= 2` independent long-running research/audit/eval avenues (capping at `<= 5` concurrent workers in isolated Git worktrees).
- **Zero-ceremony parent-held briefs (`fc_search` / `fc_status`):** Compile worker briefs with `holder: "parent"` (`fc_search({ target: "brief", ... })` or `fc_status({ task_id })`) so the parent holds task transitions and user reporting while each worker receives pre-inlined target files, binding rules, exact file ownership, and acceptance commands (`0` child MCP ceremony turns).
- **Tiered Validation Loop (`<= 2` rounds target, `0 Critical / 0 High`):** High-risk or multi-subsystem Tier-1 diffs and substantive research deliverables run through a fast cross-family Band-1 Validator (`fc_search({ target: "kb", mode: "brief", role: "critic", lens: "code" | "research" })`) verifying systemic bug-class prevention + live data/system-health evidence, fixing Critical/High + high-value Mediums together, triaging remaining Medium/Low (`fixed`/`declined` with reason), and recording the diff-SHA-bound `PASS` via `fc_batch({ validation: { ... } })`.
