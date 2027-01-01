import { defineConfig } from "vite-plus";

const SHARED_IGNORES = [
  "target/**",
  "crates/**",
  "docs/**",
  "evals/out/**",
  "evals/items-*/**/repo/**",
  "evals/items-*/**/*.md",
  "evals/items-*/**/*.json",
  ".agents/**",
  ".claude-plugin/**",
  ".grok-plugin/**",
  ".fireclick/**",
  "plugins/claude-code/**",
  "plugins/codex/**",
  "plugins/grok/**",
  "plugins/antigravity/**",
  "plugins/pi/skills/**",
  "plugins/pi/scripts/**",
  "plugins/pi/package.json",
  "plugins/pi/README.md",
  "plugins/pi-roam/worker.ts",
  "plugins/pi-roam/plugin.ts",
  "plugins/pi-roam/package.json",
  "plugins/pi-roam/plugin.json",
  "plugins/pi-roam/tsconfig.json",
  "plugins/pi-roam/README.md",
  "*.md",
  "*.toml",
  "Cargo.*",
  "pnpm-lock.yaml",
];

export default defineConfig({
  lint: {
    // `tsgolint` walks up from `plugins/pi-roam/{core,model-keys}.ts` and fails on
    // `plugins/pi-roam/tsconfig.json` extending the runtime-only
    // `@earendil-works/pi-roam/tsconfig.plugin.json`. `core.ts` remains
    // checked by `fmt` and root `tsconfig.json` (and via `evals/pi-roam-plugin.test.ts`),
    // while `model-keys.ts` is checked directly via `plugins/shared/model-keys.ts`.
    ignorePatterns: [...SHARED_IGNORES, "plugins/pi-roam/core.ts", "plugins/pi-roam/model-keys.ts"],
    jsPlugins: ["./scripts/oxlint-clean-room.mjs"],
    options: {
      typeAware: true,
      typeCheck: true,
    },
    rules: {
      "clean-room/no-hardcoded-home-paths": "error",
      "clean-room/no-legacy-fabrikit": "error",
    },
    overrides: [
      {
        files: ["evals/*.test.ts", "evals/self-test.ts"],
        rules: {
          "typescript/no-floating-promises": "off",
        },
      },
      {
        files: ["evals/parity-runner.ts"],
        rules: {
          "clean-room/no-legacy-fabrikit": "off",
        },
      },
    ],
  },
  fmt: {
    ignorePatterns: [
      ...SHARED_IGNORES,
      "evals/items-*/**/check.ts",
      "*.json",
      "*.yaml",
      "*.yml",
      "evals/package.json",
    ],
  },
});
