# FireClick

Native Pi Roam (`v1.12.0+`) Durable-hooks plugin (`fireclick.harness`) providing full FireClick parity (L0 brief & Tier-2 skill auto-injection, PreToolUse edit guardrails, PostToolUse symbol-drift & Tier-1 skill injection, compaction resume capsules, and L2 session archiving) across both local and remote SSH sessions.

## Architecture

- **Pure ESM TypeScript source:** Ships with zero runtime `dependencies` (only `@earendil-works/pi-roam` peer/devDependency), so no `node_modules/` directory is required when staged by `fireclick update --stage-only`.
- **ExecutionEnv-routed hooks (SSH-safe):** A Pi Roam worker runs on the server machine even when a conversation works on a remote SSH host. Every hook resolves the conversation's active `ExecutionEnv` via `SessionHarness` and invokes `fireclick hook pi` through `MachineProcesses` directly on the conversation's working machine and folder (checking `~/.agents/fireclick/bin/fireclick` first, then `fireclick` on `PATH`).
- **KV-cache-preserving turn injection:** Turn-start L0 briefs and skill suggestions are memoized per generation task via Durable `api.memo(...)` and replayed consistently across tool rounds and live turns without mutating the system prompt prefix.
- **Automatic KV-safe subagent model routing:** Intercepts `pi__subagents__tools__spawn` in `ToolTask.beforeTool` (including nested Code Mode calls) when `model` is omitted or `null`, classifies the role (`scout` -> Band-2, `executor`/`verifier` -> Band-1, `critic` -> cross-family Band-0, `architect`/`director` -> Band-0 inherit), queries `fireclick models route --cache-only --catalog-pool --harness pi-roam --json` on the working machine, intersects up to 13 Pareto candidates against live authenticated `api.models.getAvailable()` and `clampThinkingLevel` (enforcing concrete allow/deny policies, fail-closed critic independence, and zero-cost/subscription billing protection), and rewrites `arguments.model` before subagent Turn 1. Explicit non-null `model` overrides are always preserved; set `FIRECLICK_PI_ROAM_AUTOROUTE=0` in the **Pi Roam worker process environment** (server host, not the remote SSH shell) to disable.
- **Code Mode & abort safe:** Nested Code Mode tool calls enforce `PreToolUse` guardrails directly while bubbling `PostToolUse` notices up to the outer tool output; synthetic/aborted harness results skip subprocess work so `Conversation.abort()` remains immediate.

## Configuration (`pi.json`)

Stage plugins with `fireclick update --stage-only`, then add the staged `plugins/pi-roam` folder to `~/.config/pi/server/default/pi.json`:

```jsonc
{
  "$schema": "https://pi.dev/schemas/pi-roam.schema.json",
  "plugins": {
    "sources": [
      "~/.agents/fireclick/plugins/plugins/pi-roam"
    ]
  }
}
```

Pair with `fireclick mcp` in `~/.config/pi/mcp.json` (and `~/.config/pi/skills/fireclick` -> `~/.agents/fireclick/plugins/plugins/pi/skills`) for the 4-tool MCP surface (`fc_status`, `fc_search`, `fc_batch`, `fc_code`) and skills.

## Validation

```sh
pi-roam plugin check plugins/pi-roam
```
