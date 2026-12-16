# Current Edge Mesh Backlog

- Measure `jsonCodec` vs `binaryFrameCodec` byte size on `fixtures/payloads-40.json` before choosing the public v2 wire default.
- Fix router trailing-slash `:param` decoding (`packages/router/src/match.mjs`).
- Fix LRU byte-size accounting when an existing key is overwritten (`packages/cache/src/lru.mjs`).
- Build sliding-window token limiter on top of fixed LRU cache (`packages/ratelimit/src/limiter.mjs`).
