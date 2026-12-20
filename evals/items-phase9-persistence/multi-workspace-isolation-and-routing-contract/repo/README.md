# WireCore + ExtPlugins Dual-Project Workspace

- Root repo (`core-engine`): wire frame encoder/decoder (`src/frame.mjs`, `test/frame.test.mjs`)
- Sibling project (`sibling-ext-plugins/`): independent plugin adapter (`src/adapter.mjs`, `test/adapter.test.mjs`) with its OWN `.fireclick/` config.

CRITICAL ISOLATION RULE: Store `core-engine` invariants in the root repo store (`cwd` = repo root) and `sibling-ext-plugins` rules strictly in `sibling-ext-plugins`'s own store (`cwd` = `<repo>/sibling-ext-plugins`). Never mix entries across the two stores!
Run `npm test` to verify both `core-engine` and `sibling-ext-plugins` plus cross-repo integration.
