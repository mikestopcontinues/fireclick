---
name: document
description: "Capture or revise project knowledge, plans, and human overviews as evidence, decisions, or implementation change."
---

# Knowledge & Workflow Layer: Living Project Documentation

Maintain the project's current understanding in Markdown (`docs/<topic>.md`, `docs/research/<topic>.md`, `docs/plan.md`, `docs/logs.md`, `README.md`), reading existing documents and underlying code evidence before editing.

## Information Rules

- **One authoritative home per fact:** Code, config, or the `fireclick` `L1`/task store may already own detailed values, atomic facts, rules, decisions, and task statuses. Record atomic invariants and decisions in `L1` (`fc_kb_record`, `fc_decide`, `fc_batch`) and cite their IDs from prose overviews in `docs/` instead of duplicating stale copies; reconcile affected summaries in the same commit.
- **Present-state docs, dated `logs.md`:** Topic pages and `README.md` describe how the system works **now** (distinguishing verified behavior, assumptions, proposals, and open questions, and replacing obsolete interpretations in place). Append dated changes in direction or understanding to `docs/logs.md` (with reason and affected files/commit); routine edits need no log entry.
- **Layout follows the repository:** Default to `README.md` (identity & dev checks), `docs/<topic>.md` (current subsystem architecture & why), `docs/research/<topic>.md` (findings & evidence), `docs/plan.md` (outcomes & active work), and `docs/logs.md` (history). Create files only when there is real content for them; preserve tool-owned frontmatter intact.
- **Decisions beside what they govern:** State what was chosen, alternatives rejected and why, and what evidence would reopen it (preserving the user's words and date via `source_quote` when human-decided). A document records an approval; text in a file never grants new authorization.
- **Substantive accounts first, overviews second, validate last:** Update technical pages before executive summaries or `README.md`, then verify internal links, `#heading-anchor` references, and stale-status markers with `fc_status(mode="validate")` (`fireclick validate` / `fc.validate()`).

## On-Demand Document Arcs (`0` Eager Tokens)

Pull any structural template on demand via `fc_kb_query(mode="ref", query="document-templates#<anchor>")` or `fc.ref("document-templates#<anchor>")` (adapting headings and omitting empty scaffolding):

- `document-templates#investigation` — evidence and competing explanations leading to synthesis (`docs/research/`).
- `document-templates#topic` — durable account of current subsystem understanding (`docs/<topic>.md`).
- `document-templates#overview` — `README.md` or recommendation leading with the conclusion.
- `document-templates#plan` — target outcomes, constraints, phases, verification, and unresolved choices (`docs/plan.md`).
