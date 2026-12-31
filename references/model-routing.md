# Model Selection, Reasoning Effort & Cross-Family Routing Playbook

Dynamic model routing built into `fireclick` (`fireclick models route`, `fireclick models bands`, `fireclick models available`). Never hardcode model names or static "fast = weak" stereotypes — query the live 4-hour cached Pareto frontier instead.

## Live CLI Selection (`#cli-usage`)

Run `fireclick models route` before spawning a subagent, starting a fresh-context Critic, escaping a stuck debugging loop, or picking an orchestrator/executor pairing:

```bash
# Let the System-1 decision model classify a raw prompt and pick the right Pareto (cli, model, effort)
fireclick models route --prompt "Debug subtle SQLite WAL deadlock under concurrent readers" --cli pi --json

# Pick the right executor under a planner (stays in-family, prefers Band-1 Pareto workhorse)
fireclick models route --role executor --task bugfix --current-model <current>

# Pick an adversarial fresh-context Critic (auto-selects cross-family alt model)
fireclick models route --role critic --task security --current-model <current>

# Escape a stuck loop after >=2 failed fix attempts (auto-triggers cross-family alt)
fireclick models route --role director --task concurrency --current-model <current> --stuck-attempts 2

# Inspect live Pareto bands (Band 0 Apex, Band 1 Workhorse, Band 2 Scout, Band 3 Micro) across allowed CLIs
fireclick models bands --axis coding

# Inspect top-performing OpenRouter models across all 4 Pareto bands
fireclick models bands --provider openrouter --axis coding

# Route directly over top OpenRouter models (cross-family frontier unless --same-family or --need-alt is passed)
fireclick models route --role scout --provider openrouter --json

# Route over the full cross-family Pareto frontier across all allowed providers
fireclick models route --role scout --any-family --current-model <current>

# Inspect installed CLIs, discovered models, allowlists, and data-source freshness
fireclick models available
```

Pass `--json` for structured output, `--cli <name>` to restrict to one harness (e.g. `pi`, `claude`, `codex`, `agy`), `--provider <name>` to filter to one upstream provider (e.g. `openrouter`, `google-ai-ultra`, `openai-codex`), `--any-family` to rank across all allowed families even when `--current-model` is set, `--cache-only` for guaranteed `<15 ms` zero-network cache reads, `--catalog-pool` to rank all user-allowed cached catalog models for multi-provider harnesses that intersect against their own authenticated models, `--prompt`/`--prompt-file` for System-1 prompt signal extraction, and `--refresh` (or `fireclick models sync`) to bypass the 4-hour cache. Standard `fireclick models route` responses also include up to 3 top Pareto OpenRouter models in the target band (`openrouter_alternatives` in JSON / `Top OpenRouter suggestions` in human output) and automatically exclude OpenRouter models without `"tools"` support for tool-requiring agent roles. For Pi top-level KV-safe auto-routing (`/autoroute`) and Rex multi-orchestrator Director orchestration (`/director`, `fireclick fleet`), pull `director-fleet#commands` or `director-fleet#pi-integration`.

## Harness Subagent Auto-Routing & Advisories (`#subagent-routing`)

- **Pi Roam (`plugins/pi-roam`, automatic & KV-cache safe):** Intercepts `pi__subagents__tools__spawn` inside `ToolTask.beforeTool` whenever `model` is omitted or `null`, classifies the role (`scout` -> Band-2, `executor`/`verifier` -> Band-1, `critic` -> cross-family Band-0, `architect`/`director`/`planner` -> inherit), queries `fireclick models route --cache-only --catalog-pool --harness pi-roam --json`, intersects up to 13 Pareto-ranked candidates against live authenticated `api.models.getAvailable()` (enforcing concrete `[model_routing]` policies, fail-closed critic independence, and zero-cost/subscription billing protection), clamps thinking via `clampThinkingLevel`, and rewrites `arguments.model` before subagent Turn 1. Explicit caller `model` objects are never overridden; set `FIRECLICK_PI_ROAM_AUTOROUTE=0` in the Pi Roam worker process environment (server host) to opt out.
- **Antigravity, Claude Code, Codex, Grok & Pi CLI (`PreToolUse` advisory):** Deterministic `<2 ms` cache-only `PreToolUse` hook inspects subagent spawns (`invoke_subagent`, `subagent`, `agent`, `task`, `pi__subagents__tools__spawn`) for bounded workers, verifiers, scouts, and same-family critics inheriting Band-0, emitting a harness-scoped Pareto recommendation (e.g., `Gemini Helium (XHigh)` / `Gemini Hydrogen (High)` / `flash` on Antigravity) while staying silent when an affordable Band-1/2 tier or valid cross-family critic is already chosen.

## System-1 Classification & Batch Decisions (`#system1-classify`)

For fast, 0-output-token classification, triage, rubric grading, and batched claim checks (`band3-micro` — powered by `gemini-decision-2` or `typesafe/jev-1.14`, up to 1,000 questions on one shared input in `~170 ms`), call `fireclick classify` from the CLI or `fc.rlm.decide(input, questions)` (alias `fc.classify(input, questions)`) inside `fc_code`:

```bash
# Quick yes/no (`noul`) checks (reads stdin when --input/--input-file omitted)
git diff | fireclick classify -y "Does this expose a wildcard 0.0.0.0 bind?" -y "Does this leak secrets?" --json

# Multiple-choice (`choice`) and ordered rubric (`score`) shorthand
fireclick classify --input-file error.log \
  --choice "Category | auth=OAuth/token error, db=SQLite/lock error, net=HTTP timeout" \
  --score "Severity | Info | Recoverable warning | Blocking failure" --json

# Full batched JSON question map (mix noul, choice, score in one request)
fireclick classify --input-file pr.diff --questions-json '{"sec":{"type":"noul","instructions":"Any SQL injection?"},"tier":{"type":"choice","instructions":"Risk tier?","criteria":{"low":"docs/tests","high":"auth/db"}}}' --json
```

Inside `fc_code`, `fc.rlm.decide(text, { is_bug: "Contains off-by-one?", area: { type: "choice", instructions: "Subsystem?", criteria: { auth: "Auth", db: "Storage" } } })` (or `fc.classify(...)`) returns `{ answers, stats }` directly.

## Four First-Principles Laws (`#routing-laws`)

1. **Separate Model Tier from Reasoning Effort:** Upgrading model tier buys missing knowledge and long-horizon taste; upgrading effort buys internal search depth, which can *degrade* accuracy on cluttered or trivial prompts (Inverse Scaling). Often a Band-1 workhorse at `high`/`xhigh` beats a Band-0 model at `medium` on both quality and cost.
2. **External Verification Beats Monologue Thinking:** When a fast deterministic oracle exists (`<10 s` compiler/test loop), prefer a Band-1 Pareto workhorse over `max`/`xhigh` monologue; reserve Band-0 `high`/`xhigh` for low-oracle or delayed-oracle work (architecture, concurrency, threat modeling, overnight runs).
3. **Respect the KV-Cache Boundary:** Changing model or top-level reasoning effort mid-session invalidates the prompt prefix cache (~`10x` prefill cost). Lock `(model, effort)` inside an active Director thread and route across clean fresh-context subagent or CLI boundaries.
4. **Stay In-Family for Coherence; Switch to Cross-Family ("Alt") for Epistemic Independence:** Keep same-family continuity for Director + Executor + Scout + Verifier loops. Switch to a disjoint model family for (a) high-risk Critics/audits, (b) stuck-loop escapes after `>=2` failed attempts, (c) irreversible architectural reframing, and (d) LLM-as-Judge evaluation.

## User Allowlist Configuration (`#config`)

Configure allowed CLIs, models, and families in `~/.agents/fireclick/config.toml` (user-only trust boundary — untrusted repo `.fireclick/config.toml` cannot expand allowed CLIs or models; any change invalidates the 4-hour cache immediately):

```toml
[model_routing]
allowed_clis = ["claude", "codex", "grok", "pi", "agy", "opencode"]
denied_clis = []
allowed_models = []
denied_models = ["*preview*"]
allowed_families = []
preferred_family = ""
cache_ttl_secs = 14400
```

For Day-0 speed (`tok/s`) and composite Intelligence/Coding/Agentic indices alongside zero-auth OpenRouter pricing and Epoch AI benchmarks, optionally store a free Artificial Analysis API key in your OS Keychain:

```bash
fireclick auth set artificial-analysis
```
