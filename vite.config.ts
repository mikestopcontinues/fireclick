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
  "plugins/pi-roam/**",
  "*.md",
  "*.toml",
  "Cargo.*",
  "pnpm-lock.yaml",
];

export default defineConfig({
  lint: {
    ignorePatterns: SHARED_IGNORES,
    jsPlugins: ["./scripts/oxlint-clean-room.mjs"],
    options: {
      typeAware: true,
      typeCheck: true,
    },
    rules: {
      "clean-room/no-hardcoded-home-paths": "error",
    },
    overrides: [
      {
        files: ["evals/*.test.ts", "evals/self-test.ts"],
        rules: {
          "typescript/no-floating-promises": "off",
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
