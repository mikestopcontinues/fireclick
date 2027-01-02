---
name: grpc-deadline-propagation
description: "gRPC deadline propagation, retry budgets, and idempotent status codes."
tags: ["grpc", "protobuf", "rpc"]
globs: ["**/*.proto"]
---

# grpc-deadline-propagation

Only retry UNAVAILABLE on explicitly idempotent methods and cap total retry amplification.
