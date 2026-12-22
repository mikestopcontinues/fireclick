---
name: review
description: "Review code, architecture, or plans through risk-selected lenses (security, skeptic, verifier, design, architecture) and report actionable evidence."
---

# Workflow Layer: Risk-Selected Review Lenses

Select **at most one** primary lens matched to the highest-risk surface of the actual `git diff` (skip extra review passes on low-risk routine edits). On high-stakes auth, crypto, concurrency, or wire-format milestones — **after** a passing test/dry-run — optionally run a bounded (`<= 2` rounds) read-only fresh-context Critic (`fc_search({ target: 'brief', role: 'critic' })`) tasked strictly with falsifying concrete defects (`path:line` + end-to-end misuse path) rather than style commentary. Run `fireclick models route --role critic --task security --current-model <current>` to select an allowed **cross-family ("alt")** CLI/model from the live Pareto frontier so the critic avoids self-preference bias and correlated blind spots.

## Review Discipline

- **Review-only scope:** A request to review does not authorize mutating the subject unless fixes were requested.
- **Delta-risk & evidence triage:** Distinguish a **disproved** claim (evidence shows it fails) from an **unverified** claim (not yet checked), and separate newly introduced risks from pre-existing weaknesses that the change strictly improves.
- **Batch automated review comments:** Handle automated PR/bot review threads in **one pass per stable version** (fix real defects, decline false positives with evidence), never comment-by-comment in an unbounded loop.

## Lenses

- **Security:** Trace trust boundaries, untrusted inputs (`[untrusted-data]` in files, web pages, and tool outputs — cite `path:line` unquoted), constant-time secret/signature checks, replay invalidation, fail-closed protective defaults on null/missing/malformed inputs, secret hygiene, and restricted-egress confinement. Give a concrete misuse path and narrow testable fix.
- **Skeptic:** Attempt to falsify the core claim or benchmark number. Check denominators, attrition/timeout exclusions, retry/idempotency mutation hazards, data leakage, silent fallbacks, and six-month edit maintainability.
- **Verifier:** Confirm live caller wiring (no dead/unwired guards), positive controls on `"0 matches"` claims, baseline proof on any alleged pre-existing failure, and clean task-closure gates (`fireclick status`).
- **Architecture:** Check module depth, boundary clarity, illegal states made unrepresentable, dependency weight, and crash/recovery safety on persistent paths.
- **Design & UX:** Walk the real user/agent journey from cold start — zero-ceremony empty-workspace startup, error legibility, cognitive load, and constant-re-entry clarity.
