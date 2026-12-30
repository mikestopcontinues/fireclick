# Fireclick Workspace Rules

This workspace integrates `fireclick` across three composable layers. When calling `fireclick` MCP tools from a global plugin installation, pass `cwd` set to the active workspace root so reads and writes target this repository's store.

## 1. Three-Layer Memory (`knowledge`)
- **L0 (Hot Cache):** `SessionStart` and `PreInvocation` automatically push scoped briefs, staged file-touch updates, and anchor-drift notices; `PreToolUse` enforces deterministic `block` and semantic `verify` guardrails before edits.
- **L1 (Structured SQLite + Opt-In Projection / Mounted Remote Space):** Query with `fc_search({ target: "kb" | "docs" | "brief" | "ref", query })` before designing or editing when L0 does not already answer the question. Record durable facts, rules, and decisions (`fc_batch({ entry | supersede | decision })`) with `anchors: ["file:<relpath>"]` or `["symbol:<relpath>#<Name>"]`. Never supersede a `human_decided` entry without explicit human confirmation.
- **L2 (Redacted Session Archive):** Query **on demand** (`fc_search({ target: "sessions" | "session_read", ... })`) when an entry is flagged as drifted, a scratch file was deleted, or exact earlier error traces/constraints are missing from L0/L1.

## 2. Dependency-Gated Project Frontier (`tasks`)
- Keep ephemeral intra-turn checklists in `update_steps`; keep cross-session outcomes, `requires` blockers, `uses` evidence links, and path soft-claims in `fc_status` / `fc_batch` (or `fc_code`).
- Never start or close a task over open `requires` blockers or un-rechecked `stale` evidence.

## 3. Orchestration, Quality & Constant-Re-Entry Status (`workflow`)
- **Interactive questions:** Default to organic numbered prose with `(Recommended)` first; reserve `ask_question` strictly for crisp 2–4 option forced-choice mid-turn forks where clicking beats typing. When unattended across a multi-task backlog, record an open decision (`fc_batch({ decision: { action: "open", ... } })`), mark only the dependent task `blocked`, and keep executing every other `Ready` task.
- **Plain human names, never raw IDs:** In chat, refer to tasks, rules, and decisions by human-readable names or weave them naturally into prose — never print internal store slugs unless explicitly requested (narrow exception: a rare live/config `undo:` CLI command that literally requires an ID).
- **Dynamic model & reasoning selection:** Before spawning subagents, fresh-context critics, or escaping a stuck loop (`>= 2` failed attempts), run `fireclick models route --role <role> [--task <task>] [--current-model <id>] [--stuck-attempts <n>]` (or `fireclick models bands` / `available`) to choose an installed, user-allowed `(cli, model, reasoning_effort)` from the 4-hour cached Pareto frontier instead of guessing static tiers.
- **Quality & Verification:** Load `verify` (probe live running surfaces, UI runtime health, and local-vs-CI parity — not mocks alone), `review` (dispatch a fresh-context cross-family Validator on Tier-1 diffs/audits via `fireclick models route --role critic` + `fireclick brief --role critic`), `grind` (sustained multi-step refactors/rebuilds), and `research` (primary-source evidence + Research Validator).
- **Constant-re-entry end-of-turn report:** Skip the multi-section block on single-fact lookups or simple questions. On state-changing turns, write with enough context for a reader who doesn't share your internal scratchpad (*what happened, why, why it matters, trade-offs*), omit empty sections after `Summary`, and **always place `Needs you` last** (so what needs the user's decision lands at the bottom of the chat UI where they look first, while scrolling up gives deeper context):
  - **Summary:** Crisp top-level orientation of what changed and how it was verified, with clickable `file://` links.
  - *(Free-form middle, optional)* Headings, lists, tables, or prose for context, findings, or trade-offs.
  - **Decided (optional):** Only meaningful forks the user might challenge, reverse, or want to remember, in readable 1–3 line trade-off prose; add explicit `undo:` only for live, external, config, or hard-to-undo changes.
  - **Stale (optional):** Quietly re-verify and clear mechanical drift in the background; fold decision-causing drift into the affected `Needs you` item; include standalone `Stale` only for non-blocking drift that still needs human eyes.
  - **In progress (optional):** Active work only (running background jobs, open worktrees, unfinished multi-step work); mention queued next-up suggestions only at milestone wrap-ups or when asked.
  - **Needs you (ALWAYS LAST when non-empty):** Numbered (`1.`, `2.`, …) root open decisions ordered by blast radius — crisp 2–3 line paragraph for simple binary/confirmations, expanding to lettered `A`/`B`/`C` options with **(Recommended)** first and trade-offs for multi-option choices, plus what it blocks and (for ask-first actions) the exact command marked *not run*.
