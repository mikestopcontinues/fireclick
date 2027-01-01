# `fireclick`

Self-contained, offline-capable **Knowledge**, **Tasks**, and **Workflow** plugin suite for AI coding agents — compiled into a single static Rust binary (`fireclick`) with validated native plugins for **Claude Code**, **Codex**, **Grok**, **Antigravity**, and **Pi**.

Licensed under **MIT**.

## Why `fireclick`

Coding sessions are disposable; project state is not. `fireclick` gives every harness one shared, deterministic truth store without requiring a background server or a Node/Python runtime:

1. **Knowledge Layer (`L0` + `L1` + `L2`):**
   - **`L0` Proactive Brief:** Token-budgeted, domain-lensed brief injected automatically at turn start and refreshed mid-session on file reads/edits.
   - **`L1` Structured Store (`fact` | `decision` | `rule`) + Global User Memory & Cross-Project Peek:** SQLite `WAL` + `FTS5` + built-in pure-Rust **`candle` (`BAAI/bge-small-en-v1.5`, 384d)** offline embeddings (`~8.6 ms`/query), optional zero-copy **`BAAI/bge-reranker-base`** cross-encoder reranking (`0.0%` cross-domain leak offline at `<150 ms` P95), `git diff` file/symbol anchor drift detection, per-project isolation under `~/.agents/fireclick/stores/<id>/` paired with a dedicated local `GlobalUser` store (`~/.agents/fireclick/stores/user/store.db` via `--scope user`, lazily opened and used automatically in unconfigured non-repo directories like `$HOME`, damped below local project hits in queries and `L0` briefs with local override shadowing and non-bypassable global guardrails), read-only cross-project peeking (`--project <slug>` / `--scope all` backed by `~/.agents/fireclick/registry.json` with `isolated = true` opt-outs), and an opt-in pluggable **`ProjectionAdapter`** (`[projection] format = "none" | "jsonl" | "markdown"`, `dir = ".fireclick" | "_agent"`, never exporting user-scoped entries).
   - **`L2` Permanent Redacted Session Archive (`sessions.db`):** On-demand verbatim transcript search/read (`FTS5` + SHA-256 gzip CAS blobs, 10-family secret redaction on write and egress, project-scoped isolation — never written to Git).
2. **Tasks Layer (Cross-Session Frontier, Multi-Agent Peer Streams & Hard Truth-Maintenance Gates):**
   - Cross-session project backlog (`open` · `in_progress` · `blocked` · `stale` · `done` · `canceled`) with typed `TaskKind` (`research` · `decision` · `design` · `build` · `review` · `verify` · `delivery`), `stream`-isolated multi-project queues, clobber-proof concurrent peer intake (`[fc_live_intake]` / `newly_sourced_ready`), symbolic `fc_batch` (`ref` / reverse `blocks` / `begin_ready`), and `not_before_utc` delayed observation gates.
   - Typed `requires` (blocking) and `uses` (evidence/premise) edges: when a code commit drifts a symbol anchor or supersedes a premise, dependent tasks become `stale` automatically, and CLI/MCP transitions **hard-fail** starting or closing work over open blockers or un-rechecked stale premises.
3. **Workflow Layer (Away-Human Orchestration, Parallel Slice Compilation & Living-Doc Validators):**
   - **System-1 `DecisionEngine` & Dynamic Model Routing:** Evaluates batch `PreToolUse` semantic diff guardrails (`RuleEffect::Verify`), `fireclick classify` / `fc.rlm.decide`, candidate reranking, and anchor-drift verification in a single pass via **Google Gemini Decision 2** (`google/gemini-decision-2`), **on-device macOS `FoundationModels`** (`0 MB` download, offline), **TypeSafe Jev** (`typesafe/jev-1.14`), **Google Gemini Decision 1**, or offline lexical-cosine scoring — alongside `fireclick models route` (4h config-fingerprinted Pareto bands + CLI discovery) and `fireclick fleet` peer orchestration.
   - **Compiled Parallel Worker Briefs, Typed Output Contracts & Named Critics:** 1-call `all_ready` task-graph parallelization (`fireclick task brief`) with parent-held SQLite path leases (`(writer, lease_epoch, op_seq)` CAS fencing), machine-checked JSON `output_contract` schemas (`fc.worker_output.v1` + `fc.tasks.validateOutput`), tri-state `pending`/`committed`/`unknown`/`failed` external-effect ledger for bridged MCP mutations (`fc.mcp.parallel`, `fc.mcp.effects`, `fc.mcp.reconcile`), `<1 ms` fenced-code-safe `#anchor` reference slicing (`fireclick kb ref <doc>#<anchor>`), `SubagentStart` critic briefs (`project-{skeptic,verifier,security}`), 5-kind structured rejection memory (`fc_batch({ decision: { action: "reject", ... } })`), **`fireclick validate`** (living-doc relative links, GitHub `#heading-anchors`, symlinks, & stale prose statuses), **`fireclick portfolio`** (`<50 ms` local + multi-scope remote Streamable HTTP MCP triage), **`fireclick ui`** terminal inspector, and a strict **Constant-Re-Entry** status shape (`Summary` · `Decided` · `Stale` · `In progress` · numbered `Needs you` last).

Every layer is configurable per user (`~/.agents/fireclick/config.toml`) and per workspace (`<dir>/.fireclick/config.toml`): local workspaces default to `["knowledge", "tasks", "workflow"]` with zero working-tree files (`default_projection = "none"` in user-level config; opt into `[projection] format = "jsonl" | "markdown"` per workspace, with existing `<repo>/.fireclick/entries.jsonl` auto-detected as `jsonl`), while personal document workspaces or remote chat endpoints can configure `layers = ["knowledge", "tasks"]` or `layers = ["knowledge"]`.

## Quick Install

No Rust toolchain or source checkout required. Download the latest SHA-256-verified release binary (`darwin-aarch64`, `linux-x86_64`, or `linux-aarch64`), then let `fireclick update` stage the matching plugin bundle and install into all detected harnesses:

```sh
# 1. Bootstrap the release binary (macOS Apple Silicon or Linux x86_64/aarch64)
os="$(uname -s | tr '[:upper:]' '[:lower:]')"
arch="$(uname -m | sed 's/arm64/aarch64/; s/amd64/x86_64/')"
asset="fireclick-${os}-${arch}.tar.gz"
base="https://github.com/mikestopcontinues/fireclick/releases/latest/download"

stage="$(mktemp -d)"
curl -fsSL "${base}/${asset}" -o "${stage}/${asset}"
curl -fsSL "${base}/${asset}.sha256" -o "${stage}/${asset}.sha256"
(cd "${stage}" && (sha256sum -c "${asset}.sha256" 2>/dev/null || shasum -a 256 -c "${asset}.sha256"))
tar -xzf "${stage}/${asset}" -C "${stage}"
mkdir -p ~/.agents/fireclick/bin
install -m 0755 "${stage}/fireclick" ~/.agents/fireclick/bin/fireclick
rm -rf "${stage}"

# 2. Stage versioned plugins and install into all detected harnesses
#    (Antigravity, Claude Code, Codex, Grok, Pi, plus staged Pi Roam plugin at ~/.agents/fireclick/plugins/plugins/pi-roam)
~/.agents/fireclick/bin/fireclick update
```

### Keeping Everything Up to Date & Verified

```sh
fireclick update                          # update binary + staged plugins + all detected harnesses
fireclick update --stage-only             # stage binary + plugins + recycle MCP only (leave harness configs to tack/fleet managers)
fireclick update --harness claude,codex   # update specific harness(es) only
fireclick update --check                  # read-only freshness + per-harness health check (exits 2 if behind/drifted)
fireclick doctor --check-updates          # full workspace, model, and harness health + latest release check
```

### Building from Source (Contributors)

```sh
cargo build --release --bin fireclick
./target/release/fireclick update --from-repo . --force
```

## Onboarding & Safe Credential Configuration

On first use without a config file, `fireclick` runs non-destructively on local defaults and appends a non-hijacking one-time setup hint. Say **"configure fireclick"** in any harness to trigger the guided `configure` skill (powered by `fireclick doctor --json`).

Store optional cloud upgrade keys directly in your **OS Keychain** (macOS Keychain / Linux Secret Service) — never in plaintext config files or chat transcripts:

```sh
fireclick auth set openrouter   # enables typesafe/jev-1.14 or google/gemini-decision-1
fireclick models pull --reranker # optional: caches offline BAAI/bge-reranker-base cross-encoder
fireclick models route --role worker --prompt "implement webhook HMAC verifier" # Pareto model routing
fireclick auth status
fireclick doctor
fireclick doctor --friction     # mines redacted local L2 episodes & drifted state into clean-room eval stubs
fireclick doctor --prune-empty  # losslessly removes 0-entry/0-task/0-vault/0-session empty stores (--dry-run to preview)
fireclick validate              # <10ms fenced-code-safe Markdown link, #anchor, symlink & stale-status check
fireclick portfolio --registry  # <50ms registry-backed (or --scan ~/Code) + remote (--remote <url> / [portfolio].remotes) triage
fireclick secretary             # always-up-to-date cross-project Needs you cards + direct `secretary answer`
fireclick eval replay --out dir # generates secret- & path-scrubbed clean-room eval fixtures from local L2 friction
fireclick ui                    # interactive terminal inspector (--once / --json for snapshots)
```

## Personal Memory Daemon, Document Libraries & Remote Mounts

`fireclick` also serves as a self-hosted personal memory and Markdown document engine across desktop coding harnesses and mobile/web AI assistants (such as Gemini Connected Apps, ChatGPT, and Claude.ai) over **two cleanly separated OAuth 2.1 + PKCE surfaces**:
- **`POST /mcp`** (`scope: mcp`): strict `ConsumerPersonal` Streamable HTTP MCP (`2025-03-26+`) gateway with post-normalization op authorization (`fc_search`, `fc_docs_read`, `fc_batch`, `fc_status`), explicit `readOnlyHint` annotations, and a non-coding personal `[standing_brief]`.
- **`POST /v1/space` & `GET /v1/space/info`** (`scope: space`, loopback RFC 8252 CLI OAuth or static admin bearer): privileged `SpaceAdapter` transport powering local CLI, stdio MCP, TUI, Pi, and hooks for remotely mounted workspaces (`[mounts."~/Notes"]` in `~/.agents/fireclick/config.toml`).

```sh
# 1. Non-destructively index workspace Markdown documents into SQLite FTS5 + BGE embeddings
fireclick --cwd /path/to/notes docs index
fireclick --cwd /path/to/notes docs search "fermentation starter hydration"
fireclick --cwd /path/to/notes sync

# 2. Losslessly import a Claude.ai account export ZIP (`conversations.json` -> L2, `memories.json` & `projects.json` -> L1)
fireclick --cwd /path/to/notes import claude /path/to/claude-export.zip

# 3. Run the Streamable HTTP (`/mcp`) + Space Adapter (`/v1/space`) OAuth 2.1 daemon behind your reverse proxy & OIDC provider
fireclick --cwd /path/to/notes serve \
  --bind 127.0.0.1:8789 \
  --public-url https://memory.example.com \
  --oidc-issuer https://auth.example.com \
  --oidc-client-id memory \
  --oidc-client-secret-file /run/secrets/oidc_client_secret

# 4. Connect local CLI, TUI, hooks, or stdio MCP to your remote workspace via RFC 8252 OAuth 2.1 + PKCE
fireclick auth login --remote https://memory.example.com
fireclick --remote-url https://memory.example.com status
```

Document write-ownership boundaries default to `inbox_dir = "_inbox"` and `writable_dirs = ["_inbox"]`: all human-owned Markdown directories remain strictly read-only to agent write tools, and config validation structurally forbids any overlap between `docs.inbox_dir`/`docs.writable_dirs` and an active `[projection].dir` (e.g. `_agent`). When `[projection] format = "markdown"` is enabled, human edits to rendered notes under `<projection.dir>/entries/*.md` automatically import and promote entry authority to `human_stated` on `fireclick sync`, while leaving unrelated files untouched.

## Repository Layout & Checks

- [crates/fc-core](crates/fc-core/src/lib.rs) — SQLite `L1` + `Tasks` + Markdown `docs` indexer/backlinks + `import_claude` + pluggable `projection` (`none`/`jsonl`/`markdown`) + `L2` `sessions.db` + layered config, `[mounts]`, & OS Keychain
- [crates/fc-ai](crates/fc-ai/src/lib.rs) — Pure-Rust `candle` `bge-small-en-v1.5` embeddings, zero-copy `bge-reranker-base` cross-encoder reranker, macOS `FoundationModels` Swift FFI, System-1 `DecisionEngine`, and detached extractors
- [crates/fireclick-cli](crates/fireclick-cli/src/main.rs) — `fireclick` CLI, `fireclick serve` Streamable HTTP + OAuth 2.1 MCP daemon, `fireclick ui` `ratatui` inspector, 5-harness hook router, and layer-aware stdio MCP server
- [skills/](skills/) — 14 portable Markdown skills (`configure`, `knowledge`, `tasks`, `orchestrate`, `delegate`, `alternatives`, `research`, `document`, `reframe`, `raise-the-bar`, `grind`, `review`, `verify`, `loop`)
- [agents/](agents/) & [references/](references/) — Portable named critics (`project-{skeptic,verifier,security}.md`) and `<1 ms` `#anchor`-sliced domain playbooks (`empirical-analysis.md`, `dag-and-peers.md`, `loop-contract.md`, `document-templates.md`)
- [plugins/](plugins/README.md) — Validated per-harness plugin bundles & marketplace manifests
- [scripts/release.ts](scripts/release.ts) & [.github/workflows/release.yml](.github/workflows/release.yml) — Lockstep SemVer release CLI (defaulting to `patch`, with `minor`/`major` overrides across `Cargo.toml`, `Cargo.lock`, all 8 versioned plugin manifests, and all 6 launcher scripts) and multi-platform (`darwin-aarch64` on `macos-26` + static `musl` `linux-x86_64`/`linux-aarch64` + `fireclick-plugins.tar.gz`) release pipeline publishing SHA-256 sidecars, `SHA256SUMS`, public GitHub build provenance attestations, and the monotonic `refs/tags/published` release-channel ref
- [evals/](evals/README.md) — Tier-0 component/decision benchmark, 4-fixture metamorphic grader fuzzer ([evals/grader-fuzz.ts](evals/grader-fuzz.ts)), automated stream-log trace forensics ([evals/trace-forensics.ts](evals/trace-forensics.ts)), contextual Matched-Pairs Bayesian Dueling Bandit with 2D MAP-Elites QD archive, Failure-Trajectory Insights clustering, & plateau strategy rotation ([evals/bandit.ts](evals/bandit.ts)), & multi-session `--cache-s1` / `concurrentPeers` / `chaosSigkill` parity runner (`--suite canary-8`, `--suite phase6-chaos`, `--suite global-cross-project`)
- [CHANGELOG.md](CHANGELOG.md), [docs/architecture.md](docs/architecture.md), [docs/benchmarks.md](docs/benchmarks.md), [docs/plan.md](docs/plan.md), [docs/logs.md](docs/logs.md), & [docs/research/eval-methodology-and-bandit.md](docs/research/eval-methodology-and-bandit.md) — Release history, system design, empirical results, incremental roadmap, architectural log, and Research Loop v2 playbook

Run all repository checks:

```sh
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
pnpm exec vp check
node --test evals/self-test.ts evals/bandit.test.ts evals/global-cross-project.test.ts evals/field-reality.test.ts evals/research-loop-v2.test.ts evals/release-workflow.test.ts evals/pi-roam-plugin.test.ts
```

Cut and publish a SemVer release (`patch` by default, or `minor` / `major`):

```sh
./scripts/release.ts              # defaults to patch (e.g. 0.2.0 -> 0.2.1)
./scripts/release.ts minor        # or: ./scripts/release.ts major (e.g. 0.2.0 -> 0.3.0)
# Or trigger directly via GitHub Actions (defaults to patch):
gh workflow run release.yml       # or: gh workflow run release.yml -f bump=minor
```
