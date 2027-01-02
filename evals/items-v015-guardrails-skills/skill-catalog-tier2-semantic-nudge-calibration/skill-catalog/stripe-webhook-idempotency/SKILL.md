---
name: stripe-webhook-idempotency
description: "Stripe webhook signature verification, event replay dedupe, and billing sync."
tags: ["stripe", "payments", "webhooks"]
globs: ["**/stripe*.ts", "**/webhooks/**/*.ts"]
---

# stripe-webhook-idempotency

Verify Stripe-Signature against raw request bytes before parsing JSON payloads.
