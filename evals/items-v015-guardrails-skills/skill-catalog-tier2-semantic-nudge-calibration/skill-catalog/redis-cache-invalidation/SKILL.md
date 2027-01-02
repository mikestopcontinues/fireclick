---
name: redis-cache-invalidation
description: "Redis keyspace versioning, jittered TTLs, and stampede protection for hot keys."
tags: ["redis", "caching", "distributed"]
---

# redis-cache-invalidation

Add 10-20% TTL jitter and singleflight locks to prevent cache stampedes.
