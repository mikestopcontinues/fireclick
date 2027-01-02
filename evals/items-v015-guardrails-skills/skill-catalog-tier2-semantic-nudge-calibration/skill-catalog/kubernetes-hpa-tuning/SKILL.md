---
name: kubernetes-hpa-tuning
description: "Kubernetes HorizontalPodAutoscaler stabilization windows and custom metrics."
tags: ["kubernetes", "autoscaling", "infra"]
globs: ["**/k8s/**/*.yaml", "**/helm/**/*.yaml"]
---

# kubernetes-hpa-tuning

Set scaleDown stabilizationWindowSeconds >= 300 to avoid thrashing pods.
