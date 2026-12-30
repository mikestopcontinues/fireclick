# FireClick

Native Pi Roam (`v1.12.0+`) Durable-hooks plugin (`fireclick.harness`) providing full FireClick parity (L0 brief & Tier-2 skill auto-injection, PreToolUse edit guardrails, PostToolUse symbol-drift & Tier-1 skill injection, compaction resume capsules, and L2 session archiving) across both local and remote SSH sessions.

## Architecture

- **Pure ESM TypeScript source:** Ships with zero runtime `dependencies` (only `@earendil-works/pi-roam` peer/devDependency), so no `node_modules/` directory is required when staged by `fireclick update --stage-only`.
- **ExecutionEnv-routed hooks (SSH-safe):** A Pi Roam worker runs on the server machine even when a conversation works on a remote SSH host. Every hook resolves the conversation's active `ExecutionEnv` via `SessionHarness` and invokes `fireclick hook pi` through `MachineProcesses` directly on the conversation's working machine and folder (checking `~/.agents/fireclick/bin/fireclick` first, then `fireclick` on `PATH`).
- **KV-cache-preserving turn injection:** Turn-start L0 briefs and skill suggestions are memoized per generation task via Durable `api.memo(...)` and replayed consistently across tool rounds and live turns without mutating the system prompt prefix.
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
