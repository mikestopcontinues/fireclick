# Director & Peer Fleet Orchestration Playbook (`#director-fleet`)

Manage peer top-level agents across Rex tabs/panes (`pi`, `claude`, `codex`, `grok`, `opencode`) and multi-agent harnesses via `fireclick fleet`. A single **Director** takes high-level user intent, uses System-1 prompt routing (`fireclick models route --prompt`) to spawn the right top-level model for each workstream, subscribes to all managed peers, and acts as an intermediary to steer, inspect, or retire them.

## Core Commands (`#commands`)

```bash
# Spawn a right-sized top-level orchestrator in a new Rex tab (auto-selects model+effort via --prompt!)
fireclick fleet spawn --name auth-refactor --prompt "Refactor OAuth PKCE token refresh with unit tests" --worktree

# Spawn a cross-family adversarial Critic in a right split beside the Director
fireclick fleet spawn --name sec-audit --prompt "Security audit of OAuth PKCE & JWT validation" --need-alt --split right

# List all active top-level agents, their models, Rex blocks, and latest status
fireclick fleet list

# Inspect a peer's message history and live Rex terminal output
fireclick fleet inspect auth-refactor --capture

# Steer or assign follow-up work to an existing orchestrator (clean SDK steer in Pi; PTY send for non-Pi)
fireclick fleet send --to auth-refactor "Pause the migration and rebase onto master first."

# Retire a finished or superseded orchestrator (graceful shutdown + Rex block close)
fireclick fleet kill auth-refactor --reason "Merged into master"
```

## Pi Auto-Routing & Director Mode (`#pi-integration`)

In **Pi** (with the `fireclick` extension loaded):
- **KV-Cache-Safe Auto-Routing:** On Turn 0 (fresh session), immediately after compaction (`session_compact`), or after `>=5 min` idle cache expiry, Pi calls `fireclick models route --prompt <prompt> --cli pi --json` and updates the active model and thinking level (`pi.setModel` + `pi.setThinkingLevel`) automatically before the turn runs. Manual `/model` selection pins your choice until the next compaction; toggle anytime with `/autoroute [on|off|now|status]`.
- **Director Mode (`/director`):** Enables live fleet subscription inside your Pi session. Whenever any peer orchestrator finishes a turn, hits a `Needs you` decision, or exits, the Director receives a wake-up digest automatically and can dispatch, steer, inspect, or kill peers using native `fc_fleet_*` tools (`fc_fleet_spawn`, `fc_fleet_list`, `fc_fleet_send`, `fc_fleet_inspect`, `fc_fleet_kill`).
- **Managed Peer Mode (automatic when spawned with `FIRECLICK_PEER_ID`):** Auto-registers its Rex block and model, publishes concise turn-end summaries (and `waiting_user` alerts on `Needs you`) back to the Director, and injects Director messages cleanly via `pi.sendUserMessage(..., { deliverAs: "steer" })`.

## Operating Principles (`#operating-principles`)

1. **Assign before spawning:** Check `fireclick fleet list` first — steer an existing idle orchestrator owning that subsystem instead of spawning duplicate tabs.
2. **Isolate concurrent writers:** Pass `--worktree` whenever two active orchestrators might edit the same repository.
3. **Never drop `Needs you` escalations:** When a peer reports `waiting_user`, either resolve it directly if it's a coordination/sequencing question within Director authority, or surface a concise consolidated `Needs you` item to the human.
4. **Retire finished tabs promptly:** Kill completed orchestrators once their work is verified and merged so the Rex workspace stays uncluttered.
