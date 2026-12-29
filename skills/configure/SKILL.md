---
name: configure
description: "Onboard or configure fireclick conversationally: inspect live machine capabilities, choose active layers (knowledge, tasks, workflow), configure storage and Git sync, wire OS/local/cloud/decision AI models, and store API keys safely in the OS Keychain."
---

# Configure `fireclick`

Use this skill whenever the user asks to set up, onboard, customize, or change settings for `fireclick` (or when a first-run onboarding notice invites setup).

## 1. Probe Live Capabilities First (Never Guess)

Before asking questions, run:

```sh
fireclick doctor --json
```

Inspect what is actually available on this machine:
- `macos_foundation_models`: whether Apple's built-in on-device SLM (`FoundationModels`) is ready (`0` MB download, offline).
- `local_embedder`: whether the pure-Rust `candle` embedding weights (`BAAI/bge-small-en-v1.5`) are cached in `~/.agents/fireclick/models/`.
- `detected_harnesses`: which CLIs (`claude`, `codex`, `grok`, `pi`) and local model servers (`ollama` `:11434`, `lm-studio` `:1234`) respond.
- `git_repo`: whether the current directory is inside a Git repository and whether a workspace projection (`[projection]`) is active.
- `config_paths`: user config (`~/.agents/fireclick/config.toml`) and repo config (`<repo>/.fireclick/config.toml`).

## 2. Ask Focused Choices Using Native Harness Question UI

Use the harness's richest native question mechanism (`AskUserQuestion` in Claude Code, `ask_question` in Antigravity, or a concise numbered list with `(Recommended)` first in Codex, Grok, and Pi). Batch up to **4 questions**:

1. **Active Layers**
   - `(Recommended) Full stack in Git repos (knowledge + tasks + workflow); knowledge + tasks in personal document/notes workspaces`
   - `Knowledge + Tasks (skip workflow orchestration rules)`
   - `Knowledge only (3-layer memory + session archive, no task graph)`
2. **Workspace Projection (`[projection]`)**
   - `(Recommended) None — central machine-local SQLite only (~/.agents/fireclick/stores/<id>/, zero working-tree files; raw L2 session transcripts always stay private)`
   - `JSONL projection ([projection] format = "jsonl", dir = ".fireclick" — Git-tracked entries.jsonl for team-shared L1 knowledge & tasks)`
   - `Markdown projection ([projection] format = "markdown", dir = "_agent" — human-editable Markdown notes with bidirectional SHA-256 sync)`
3. **AI & Decision Model Upgrade (Out-of-Box Offline Baseline Is Always Active)**
   - `(Recommended) Auto non-blocking: built-in local embeddings + OS/fast Decision Engine + detached background harness extraction`
   - `Upgrade with System-1 Decision API (TypeSafe Jev or Google Gemini Decision 1 via OpenRouter/Google for ~250ms semantic guardrails & reranking)`
   - `Strictly 100% offline (local Candle embeddings + macOS FoundationModels only; zero network calls)`
4. **Guardrail Strictness**
   - `(Recommended) Full-on: hard-block prohibited paths & high-confidence semantic rule violations; hard-fail starting/closing tasks over open blockers or stale evidence`
   - `Advisory: inject rule warnings into context without blocking tool calls`

## 3. Never Put Secrets in Config Files or Chat Transcripts

- **Never** ask the user to paste an API key into chat.
- Instead, give them the exact terminal command to store the key directly in the OS Keychain (macOS Keychain / Linux Secret Service):
  ```sh
  fireclick auth set openrouter
  # or: fireclick auth set google | openai | anthropic | artificial-analysis
  ```
- For Day-0 speed (`tok/s`) and composite Intelligence/Coding/Agentic indices in `fireclick models route` / `bands` (alongside zero-auth OpenRouter pricing and Epoch AI benchmarks), optionally set a free Artificial Analysis key via `fireclick auth set artificial-analysis`.
- Alternatively, users may reference a password-manager command in `~/.agents/fireclick/config.toml` (`api_key_cmd = "op read op://Personal/OpenRouter/credential"`).
- **Important:** Changing `[embeddings].provider` or `[embeddings].model` triggers an immediate re-index warning and rebuilds vectors under the new `model_id` (`fireclick models reindex`).

## 4. Concrete `config.toml` Examples

### Global User Config (`~/.agents/fireclick/config.toml`)

```toml
# Default layers enabled across all workspaces (override per folder/repo with `layers = [...]`)
default_layers = ["knowledge", "tasks", "workflow"]

# Keep repositories clean by default (opt in per repo with `[projection] format = "jsonl" | "markdown"`)
default_projection = "none"

# Optional user-trusted remote workspace mounts (bypasses per-repo config hacks)
# [mounts."~/Notes"]
# backend = "remote"
# url = "https://memory.example.com"

[llm]
# "auto" (non-blocking default) | "sync" | "async" | "offline" | "off"
mode = "auto"
# Optional System-1 Decision API upgrade ("typesafe/jev-1.14" or "google/gemini-decision-1")
decision_provider = "auto" # "auto" | "openrouter-jev" | "gemini-decision" | "macos-fm" | "embedding-margin"
decision_model = "typesafe/jev-1.14"
# Background Stop extractor ("auto" tries configured HTTP -> macos-fm -> headless harness CLI)
extract_provider = "auto"

[embeddings]
# Built-in pure-Rust Candle model ("bge-small-en-v1.5") works 100% offline.
# Setting "openrouter" / "openai" / "ollama" warns and re-indexes automatically.
provider = "candle"
model = "BAAI/bge-small-en-v1.5"

[guardrails]
enforce_blocks = true
semantic_diff_threshold = 0.85

[model_routing]
# User-only allowlist/denylist for `fireclick models route|bands|available` (changes invalidate the 4h cache immediately).
# Empty lists allow all detected CLIs/models/families.
allowed_clis = ["claude", "codex", "grok", "pi", "agy", "opencode"]
denied_clis = []
allowed_models = []
denied_models = ["*preview*"]
allowed_families = []
cache_ttl_secs = 14400
```

### Repo-Shared Config (`<repo>/.fireclick/config.toml` — safe to commit, zero secrets)

```toml
layers = ["knowledge", "tasks", "workflow"]
verify_cmd = "cargo test"

[projection]
format = "jsonl"   # "none" | "jsonl" | "markdown"
dir = ".fireclick" # e.g. "_agent" for Markdown projection

[[lenses]]
name = "storage"
paths = ["crates/fc-core/**"]
tags = ["sqlite", "jsonl", "sessions"]
exclude_tags = ["ui"]
```

After writing config changes with `fireclick config set ...` (or editing `config.toml`), run `fireclick doctor` and `fireclick models available` to confirm everything resolves cleanly.
