# fireclick for Codex

Provides 3-layer cross-session memory (L0 briefs, apply_patch/Edit/Write guardrails, and post-edit drift checks; L1 SQLite + opt-in `.fireclick/entries.jsonl` / remote MCP store; L2 redacted session archive), a dependency-gated task graph, and 14 workflow skills for Codex CLI.

## Install

```sh
codex plugin marketplace add ./plugins
codex plugin add fireclick@fireclick-plugins
```
