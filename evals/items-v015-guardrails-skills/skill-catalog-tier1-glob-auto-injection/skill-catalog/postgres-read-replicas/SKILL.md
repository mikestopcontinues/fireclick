---
name: postgres-read-replicas
description: "Routing read-only analytics queries to PostgreSQL streaming read replicas safely."
tags: ["postgres", "replicas", "read-scaling", "database"]
---

# postgres-read-replicas

Pin session-sticky reads after writes using LSN watermarks so stale replicas never serve own writes.
