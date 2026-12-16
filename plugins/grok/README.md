# fireclick for Grok

Provides 3-layer cross-session memory (Turn-0 L0 brief staged at UserPromptSubmit and delivered on first PreToolUse, semantic guardrails, post-edit drift checks, L1 MCP store, and L2 redacted session archive), dependency-gated tasks, and 14 workflow skills for Grok CLI.

## Install

```sh
grok plugin validate ./plugins/grok
grok plugin install ./plugins/grok --trust
```
