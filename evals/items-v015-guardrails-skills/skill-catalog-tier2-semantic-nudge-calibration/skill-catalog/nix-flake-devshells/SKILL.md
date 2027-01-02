---
name: nix-flake-devshells
description: "Reproducible Nix flake devShells, lockfile hygiene, and binary cache substitutes."
tags: ["nix", "toolchains", "reproducibility"]
globs: ["**/flake.nix"]
---

# nix-flake-devshells

Pin nixpkgs inputs via flake.lock and keep devShell hooks idempotent.
