# Fireclick Workspace Rules

This workspace integrates `fireclick` across three composable layers. When calling `fireclick` MCP tools from a global plugin installation, pass `cwd` set to the active workspace root so reads and writes target this repository's store.

## 1. Three-Layer Memory (`knowledge`)
- **L0 (Hot Cache):** `SessionStart` and `PreInvocation` automatically push scoped briefs, staged file-touch updates, and anchor-drift notices; `PreToolUse` enforces deterministic `block` and semantic `verify` guardrails before edits.
- **L1 (Structured SQLite + Opt-In Git `.fireclick/entries.jsonl` / Remote MCP Store):** Query with `fc_kb_brief` / `fc_kb_query` before designing or editing when L0 does not already answer the question. Record durable facts, rules, and decisions (`fc_kb_record`, `fc_kb_supersede`, `fc_decide`) with `--anchor file:<relpath>` or `--anchor symbol:<relpath>#<Name>`. Never supersede a `human_decided` entry without explicit human confirmation.
- **L2 (Redacted Session Archive):** Query **on demand** (`fc_sessions_list`, `fc_sessions_search`, `fc_sessions_read`) when an entry is flagged as drifted, a scratch file was deleted, or exact earlier error traces/constraints are missing from L0/L1.

## 2. Dependency-Gated Project Frontier (`tasks`)
- Keep ephemeral intra-turn checklists in `update_steps`; keep cross-session outcomes, `requires` blockers, `uses` evidence links, and path soft-claims in `fc_status` / `fc_task_upsert` / `fc_task_transition` / `fc_task_claim`.
- Never start or close a task over open `requires` blockers or un-rechecked `stale` evidence.

## 3. Orchestration, `ask_question`, and Constant-Re-Entry Status (`workflow`)
- **Interactive questions:** When the user is live and a material multi-choice fork blocks work, call `ask_question` with `(Recommended)` prefixed on your top option (use plain text for trivial yes/no). When unattended across a multi-task backlog, record an open decision (`fc_decide`), mark only the dependent task `blocked`, and keep executing every other `Ready` task.
- **Constant-re-entry end-of-turn report:** End every turn that changes project state with this exact scannable shape (skip the multi-section block on single-fact lookups or simple questions; omit empty headings after the summary):
  - **Summary (1–2 lines max):** What changed and how it was verified, with clickable `file://` links.
  - **Decided (optional, 1 line per material autonomous choice):** `- Chose <X> over <Y> because <evidence>; undo: <cmd>`.
  - **Needs you:** Open decisions ordered by what blocks the most work — question, **(Recommended)** choice + 1-line reason, what it blocks, and (for ask-first actions) the exact command marked *not run*.
  - **Stale:** Drifted entries or tasks awaiting recheck.
  - **In progress:** Active worktrees, background jobs, or next ready tasks (`fc_status`).
