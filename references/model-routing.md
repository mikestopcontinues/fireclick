# Model Selection, Reasoning Effort & Cross-Family Routing Playbook

Dynamic model routing built into `fireclick` (`fireclick models route`, `fireclick models bands`, `fireclick models available`). Never hardcode model names or static "fast = weak" stereotypes — query the live 4-hour cached Pareto frontier instead.

## Live CLI Selection (`#cli-usage`)

Run `fireclick models route` before spawning a subagent, starting a fresh-context Critic, escaping a stuck debugging loop, or picking an orchestrator/executor pairing:

```bash
# Let the System-1 decision model classify a raw prompt and pick the right Pareto (cli, model, effort)
fireclick models route --prompt "Debug subtle SQLite WAL deadlock under concurrent readers" --cli pi --json

# Pick the right executor under a planner (defaults to open Pareto frontier across all available models — no opt-in needed for cheap open models; pass --same-family to stay within the parent family)
fireclick models route --role executor --task bugfix --current-model <current>

# Pick an adversarial fresh-context Critic + ready-to-run multi-family Critic Ensemble Panel
fireclick models route --role critic --task security --current-model <current>

# Escape a stuck loop after >=2 failed fix attempts (auto-triggers cross-family alt)
fireclick models route --role director --task concurrency --current-model <current> --stuck-attempts 2

# Inspect live Pareto bands (Band 0 Apex, Band 1 Workhorse, Band 2 Scout, Band 3 Micro) across allowed CLIs
fireclick models bands --axis coding

# Inspect top-performing OpenRouter models across all 4 Pareto bands
fireclick models bands --provider openrouter --axis coding

# Route directly over top OpenRouter models (cross-family frontier unless --same-family or --need-alt is passed)
fireclick models route --role scout --provider openrouter --json

# Restrict a bounded role strictly to the current model's family (opt-in fail-closed override)
fireclick models route --role scout --same-family --current-model <current>

# Inspect installed CLIs, discovered models, allowlists, and data-source freshness
fireclick models available
```

Pass `--json` for structured output, `--cli <name>` to restrict to one harness (e.g. `pi`, `claude`, `codex`, `agy`), `--provider <name>` to filter to one upstream provider (e.g. `openrouter`, `google-ai-ultra`, `openai-codex`, `xai`), `--same-family` to strictly enforce parent-family homogeneity (fail-closed if unavailable), `--any-family` to open top-level `Director`/`Writer` threads across all allowed families (note: mandatory cross-family independence for `Critic`, `Security`, and `--stuck-attempts >= 2` is never disabled by `--any-family`), `--require-tools` to require tool-calling support regardless of inferred role/task, `--cache-only` for guaranteed `<15 ms` zero-network cache reads, `--catalog-pool` to rank all user-allowed cached catalog models for multi-provider harnesses that intersect against their own authenticated models, `--prompt`/`--prompt-file` for System-1 prompt signal extraction, and `--refresh` (or `fireclick models sync`) to bypass the 4-hour cache.

### Two-Camp Harness Routing & Critic Ensemble Panel (`#two-camp-and-ensembles`)

- **No opt-in for available cheap open models:** Bounded roles (`scout`, `verifier`, `executor`, `band3-micro`) default to **`open-frontier`** Pareto selection across all allowed installed models. Top-level warm threads (`director`, `architect`, `writer`) stay **`in-family`** by default for KV-cache locality; `critic`, `security`, and `stuck >= 2` enforce strict **`cross-family-alt`**.
- **Camp 1 — Third-party multi-provider harnesses (`pi`, `pi-roam`, `opencode`):** Native in-process cross-family switching with zero shell-out overhead (`harness_camp: "third-party"`). Pi Roam automatically allows authenticated ultra-cheap models (`effective_cost_per_1m <= auto_cheap_cap_per_1m`, default `$0.25/1M`, max single dimension `<= 8× cap`) under `$0`-marginal subscription parents while still blocking expensive metered Band-0/1 jumps and unknown-cost models.
- **Camp 2 — First-party single-family harnesses (`antigravity`, `claude-code`, `codex`, `grok`):** Native subagents stay preferred when staying inside the harness's own family (`harness_camp: "first-party"`). Whenever crossing families (critics, stuck-loop escapes, or cheap open scouts/parallel workers), Fireclick defaults external shell-out commands to **lean `pi -p`** (`--no-session --no-extensions --no-mcp --no-skills --no-context-files`, `~430 ms` overhead and `6.8×` fewer base tokens; adding `--tools read,grep,find,ls` for critics) whenever `pi` is installed with the target model, falling back to standalone vendor CLIs (`codex`, `claude`, `grok`) or `opencode`.
- **Multi-Family Critic Ensemble (`critic_panel`):** `--role critic` (and `--task security`) populates `critic_panel` pairing the Band-0/1 cross-family `primary` critic with up to 2 distinct-family ultra-cheap `cheap-fast-screen` open critics (`<= auto_cheap_cap_per_1m`). Run the panel in parallel for Tier-1 reviews (near-zero added wall time and pennies of cost for measurably higher bug recall) or run the cheap dual-family pair alone for fast Tier-2 reviews. Always verify panel findings against primary code/tests (never blind majority voting).
- Standard `fireclick models route` responses also include up to 3 top Pareto OpenRouter suggestions (`openrouter_alternatives` in JSON / `Top OpenRouter suggestions` in human output) and automatically exclude OpenRouter models without `"tools"` support for tool-requiring agent roles. For Pi top-level KV-safe auto-routing (`/autoroute`) and Rex multi-orchestrator Director orchestration (`/director`, `fireclick fleet`), pull `director-fleet#commands` or `director-fleet#pi-integration`.

## Harness Subagent Auto-Routing & Advisories (`#subagent-routing`)

- **Pi Roam (`plugins/pi-roam`, automatic & KV-cache safe):** Intercepts `pi__subagents__tools__spawn` inside `ToolTask.beforeTool` whenever `model` is omitted or `null`, classifies the role (`scout` -> Band-2, `executor`/`verifier` -> Band-1, `critic` -> cross-family Band-0, `architect`/`director`/`planner` -> inherit), queries `fireclick models route --cache-only --catalog-pool --require-tools --harness pi-roam --json`, intersects Pareto-ranked open-frontier candidates against live authenticated `api.models.getAvailable()` (enforcing concrete `[model_routing]` policies, fail-closed critic independence, and smart ultra-cheap billing protection via `auto_cheap_cap_per_1m`), clamps thinking via `clampThinkingLevel`, and rewrites `arguments.model` before subagent Turn 1. Explicit caller `model` objects are never overridden; set `FIRECLICK_PI_ROAM_AUTOROUTE=0` in the Pi Roam worker process environment (server host) to opt out.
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
4. **Open Frontier for Bounded Workers; In-Family for Warm Threads; Cross-Family Ensembles for Independence:** Keep warm top-level `Director` threads in-family for KV-cache locality, let bounded `Scout`/`Verifier`/`Executor` roles pick the best available open-frontier Pareto models without opt-in (using lean `pi -p` for Camp-2 external shell-outs), and enforce cross-family independence — optionally paired with 1–2 ultra-cheap distinct-family fast-screen critics (`critic_panel`) — for (a) high-risk Critics/audits, (b) stuck-loop escapes after `>=2` failed attempts, (c) irreversible architectural reframing, and (d) LLM-as-Judge evaluation.

## User Allowlist Configuration (`#config`)

Configure allowed CLIs, models, families, and the automatic ultra-cheap model cost cap in `~/.agents/fireclick/config.toml` (user-only trust boundary — untrusted repo `.fireclick/config.toml` cannot expand allowed CLIs, models, or cost caps; any change invalidates the 4-hour cache immediately):

```toml
[model_routing]
allowed_clis = ["claude", "codex", "grok", "pi", "agy", "opencode"]
denied_clis = []
allowed_models = []
denied_models = ["*preview*"]
allowed_families = []
preferred_family = ""
cache_ttl_secs = 14400
auto_cheap_cap_per_1m = 0.25 # Set 0.0 to allow only proven $0-cost models under subscription parents
```

For Day-0 speed (`tok/s`) and composite Intelligence/Coding/Agentic indices alongside zero-auth OpenRouter pricing and Epoch AI benchmarks, optionally store a free Artificial Analysis API key in your OS Keychain:

```bash
fireclick auth set artificial-analysis
```
