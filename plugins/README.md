# `fireclick` Multi-Harness Plugins

Self-contained plugin bundles for **Claude Code**, **Codex**, **Grok**, **Antigravity**, and **Pi**, all sharing one native Rust `fireclick` engine, central SQLite + secret-redacted L2 session archive (`~/.agents/fireclick/`), optional remote MCP backend, and opt-in Git-tracked `.fireclick/entries.jsonl`.

## Bundles & Marketplaces

| Harness | Bundle Path | Marketplace Index | Native Install / Validation |
| --- | --- | --- | --- |
| **Claude Code** | `plugins/claude-code/` | `.claude-plugin/marketplace.json` · `plugins/.claude-plugin/marketplace.json` | `claude plugin validate plugins/claude-code` · `claude --plugin-dir plugins/claude-code` |
| **Codex** | `plugins/codex/` | `plugins/.agents/plugins/marketplace.json` | `codex plugin marketplace add ./plugins && codex plugin add fireclick@fireclick-plugins` |
| **Grok** | `plugins/grok/` | `plugins/.grok-plugin/marketplace.json` | `grok plugin validate plugins/grok` · `grok plugin install ./plugins/grok --trust` |
| **Antigravity** | `plugins/antigravity/` | `.agents/plugins/fireclick/` (workspace auto-discovery) | Copy or symlink `plugins/antigravity` to `~/.gemini/config/plugins/fireclick` or `<repo>/.agents/plugins/fireclick` |
| **Pi** | `plugins/pi/` | `plugins/pi/package.json` (`"pi"` manifest) | `pi install ./plugins/pi` or `pi -e ./plugins/pi/index.ts` |

## Shared Launcher Resolution (`scripts/fireclick.sh`)

Every bundle ships `scripts/fireclick.sh`, which resolves the `fireclick` binary in deterministic order:

1. `$FIRECLICK_BIN` (if set and executable)
2. `<repo_or_plugin_ancestor>/target/release/fireclick` (local dev release build, including Git worktrees)
3. `<repo_or_plugin_ancestor>/target/debug/fireclick` (local dev debug build)
4. `${FIRECLICK_HOME:-$HOME/.agents/fireclick}/bin/fireclick` (installed binary)
5. `fireclick` on `PATH`
6. Auto-bootstrapper: builds `cargo build --release` quietly to stderr if a local source checkout and `cargo` are present; otherwise downloads and SHA-256-verifies the official GitHub Release tarball (`v0.1.0`). When invoked as `hook` and no binary is available, fails open (`exit 0`) so sessions never break.

Nested sidecar or Decision Engine subprocesses (`FIRECLICK_SUBPROCESS=1`, `FABRIKIT_KB_SUBPROCESS=1`, `FABRIKIT_PI_KB_SUBPROCESS=1`) exit `0` in `<2ms` at the top of `scripts/fireclick.sh`.
