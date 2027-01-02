---
name: docker-multi-stage-cache
description: "Docker BuildKit multi-stage image layering, cache mounts, and non-root users."
tags: ["docker", "containers", "buildkit"]
globs: ["**/Dockerfile*"]
---

# docker-multi-stage-cache

Copy lockfiles before source trees and run final images as an explicit non-root UID.
