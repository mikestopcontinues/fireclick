# fireclick for Claude Code

Provides 3-layer cross-session memory (L0 proactive briefs, semantic PreToolUse guardrails, and symbol-drift alerts; L1 SQLite + opt-in Git `.fireclick/entries.jsonl` / remote MCP store via stdio MCP; L2 secret-redacted session archive), a dependency-gated cross-session task graph, and 14 workflow skills.

## Install

```sh
/plugin install fireclick --marketplace mikestopcontinues/fireclick
# Or directly from a local checkout:
claude --plugin-dir ./plugins/claude-code
```

Configure active layers, Git JSONL sync, and System-1 Decision Engine providers conversationally via `/fireclick:configure` or `fireclick doctor --json`.
