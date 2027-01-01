#!/usr/bin/env node
// End-to-end verification suite for `.github/workflows/release.yml` and the
// 5-harness plugin launcher `bootstrap_release_download()` SHA-256 contract:
//   1. Workflow matrix, asset names, sidecars, SHA256SUMS, provenance attestation, and clean-room checks
//   2. Real binary packaging + consolidated SHA256SUMS verification
//   3. Live HTTP bootstrap positive test + tampered/missing SHA-256 negative controls
import assert from "node:assert/strict";
import { spawn, spawnSync } from "node:child_process";
import { createHash } from "node:crypto";
import {
  accessSync,
  chmodSync,
  constants,
  cpSync,
  existsSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  rmSync,
  writeFileSync,
} from "node:fs";
import { createServer, type IncomingMessage, type ServerResponse } from "node:http";
import { arch as nodeArch, platform as nodePlatform, tmpdir } from "node:os";
import { dirname, join, resolve } from "node:path";
import { describe, it } from "node:test";
import { fileURLToPath } from "node:url";
import {
  LAUNCHER_SCRIPTS,
  SHARED_MODEL_KEY_COPIES,
  SHARED_MODEL_KEY_SOURCE,
  SKILL_COPY_DIRS,
  VERSIONED_PLUGIN_JSONS,
  resolveNextSemVer,
  syncPluginAssets,
  syncRepoVersion,
  verifyRepoVersionConsistency,
  verifySharedModelKeysSync,
  verifySkillsSync,
} from "../scripts/release.ts";

const THIS_DIR = dirname(fileURLToPath(import.meta.url));
const REPO_ROOT = resolve(THIS_DIR, "..");
const WORKFLOW_PATH = join(REPO_ROOT, ".github/workflows/release.yml");

const EXPECTED_TARGETS = [
  {
    rustTarget: "aarch64-apple-darwin",
    runnerOs: "macos-26",
    asset: "fireclick-darwin-aarch64.tar.gz",
  },
  {
    rustTarget: "x86_64-unknown-linux-musl",
    runnerOs: "ubuntu-24.04",
    asset: "fireclick-linux-x86_64.tar.gz",
  },
  {
    rustTarget: "aarch64-unknown-linux-musl",
    runnerOs: "ubuntu-24.04-arm",
    asset: "fireclick-linux-aarch64.tar.gz",
  },
] as const;

const HARNESS_LAUNCHERS = LAUNCHER_SCRIPTS;

function isExecutable(filePath: string): boolean {
  try {
    accessSync(filePath, constants.X_OK);
    return true;
  } catch {
    return false;
  }
}

function hostLauncherTarget(): {
  os: "darwin" | "linux";
  arch: "aarch64" | "x86_64";
  rustTarget: string;
} {
  const plat = nodePlatform();
  const cpu = nodeArch();
  const os = plat === "darwin" ? "darwin" : plat === "linux" ? "linux" : null;
  const arch = cpu === "arm64" ? "aarch64" : cpu === "x64" ? "x86_64" : null;
  if (os === null || arch === null) {
    throw new Error(`Unsupported host platform/arch for release bootstrap test: ${plat}/${cpu}`);
  }
  const rustTarget = os === "darwin" ? `${arch}-apple-darwin` : `${arch}-unknown-linux-musl`;
  return { os, arch, rustTarget };
}

function resolveMainWorktreeRoot(): string | null {
  const res = spawnSync("git", ["-C", REPO_ROOT, "rev-parse", "--git-common-dir"], {
    encoding: "utf8",
  });
  if (res.status !== 0) return null;
  const raw = res.stdout.trim();
  if (raw.length === 0) return null;
  const commonDir = resolve(REPO_ROOT, raw);
  return resolve(commonDir, "..");
}

function resolveCompiledFireclickBinary(): string {
  const explicit = process.env.FIRECLICK_BIN;
  if (explicit && isExecutable(explicit)) {
    return explicit;
  }

  const { rustTarget } = hostLauncherTarget();
  const candidates = [
    join(REPO_ROOT, "target/release/fireclick"),
    join(REPO_ROOT, `target/${rustTarget}/release/fireclick`),
    join(REPO_ROOT, "target/debug/fireclick"),
    join(REPO_ROOT, `target/${rustTarget}/debug/fireclick`),
  ];

  const mainRoot = resolveMainWorktreeRoot();
  if (mainRoot && mainRoot !== REPO_ROOT) {
    candidates.push(
      join(mainRoot, "target/release/fireclick"),
      join(mainRoot, `target/${rustTarget}/release/fireclick`),
      join(mainRoot, "target/debug/fireclick"),
    );
  }

  for (const candidate of candidates) {
    if (isExecutable(candidate)) {
      return candidate;
    }
  }

  const build = spawnSync(
    "cargo",
    ["build", "--quiet", "--manifest-path", join(REPO_ROOT, "Cargo.toml"), "-p", "fireclick-cli"],
    { cwd: REPO_ROOT, encoding: "utf8" },
  );
  assert.equal(
    build.status,
    0,
    `Failed to compile fireclick-cli for release bootstrap test:\n${build.stderr}`,
  );
  const builtDebug = join(REPO_ROOT, "target/debug/fireclick");
  assert.ok(isExecutable(builtDebug), `Expected compiled binary at ${builtDebug}`);
  return builtDebug;
}

function spawnAsync(
  cmd: string,
  args: readonly string[],
  options: { cwd: string; env: NodeJS.ProcessEnv },
): Promise<{ status: number | null; stdout: string; stderr: string }> {
  return new Promise((resolveRun, rejectRun) => {
    const child = spawn(cmd, args, {
      cwd: options.cwd,
      env: options.env,
      stdio: ["ignore", "pipe", "pipe"],
    });
    const stdoutChunks: Buffer[] = [];
    const stderrChunks: Buffer[] = [];
    child.stdout.on("data", (chunk: Buffer) => stdoutChunks.push(chunk));
    child.stderr.on("data", (chunk: Buffer) => stderrChunks.push(chunk));
    child.once("error", rejectRun);
    child.once("close", (code) => {
      resolveRun({
        status: code,
        stdout: Buffer.concat(stdoutChunks).toString("utf8"),
        stderr: Buffer.concat(stderrChunks).toString("utf8"),
      });
    });
  });
}

describe(".github/workflows/release.yml static contract & clean-room audit", () => {
  it("covers all 3 release targets, assets, sidecars, SHA256SUMS, provenance attestation, and clean-room rules", () => {
    assert.ok(existsSync(WORKFLOW_PATH), `Missing workflow file at ${WORKFLOW_PATH}`);
    const yaml = readFileSync(WORKFLOW_PATH, "utf8");

    // Clean-room check: zero hardcoded user home paths.
    const macHomePattern = new RegExp(["", "Users", "[A-Za-z0-9._-]+"].join("/"));
    const linuxHomePattern = new RegExp(["", "home", "[A-Za-z0-9._-]+"].join("/"));
    assert.doesNotMatch(yaml, macHomePattern, "Hardcoded macOS user path in release.yml");
    assert.doesNotMatch(yaml, linuxHomePattern, "Hardcoded Linux user path in release.yml");

    // Triggers: v* tag push + manual workflow_dispatch defaulting to patch (with minor/major/dry-run).
    assert.match(yaml, /tags:\s*\n\s*-\s*"v\*"/);
    assert.match(yaml, /workflow_dispatch:/);
    assert.match(yaml, /default:\s*"patch"/);
    assert.match(yaml, /-\s*patch/);
    assert.match(yaml, /-\s*minor/);
    assert.match(yaml, /-\s*major/);
    assert.match(yaml, /-\s*dry-run/);
    assert.match(yaml, /refs\/tags\/published/);

    // Verification job gates build matrix.
    assert.match(yaml, /pnpm exec vp check/);
    assert.match(yaml, /cargo clippy --workspace --all-targets -- -D warnings/);
    assert.match(yaml, /cargo test --workspace/);
    assert.match(
      yaml,
      /node --test evals\/self-test\.ts evals\/bandit\.test\.ts evals\/release-workflow\.test\.ts evals\/pi-roam-plugin\.test\.ts/,
    );
    assert.doesNotMatch(yaml, /actions\/checkout@v4|actions\/setup-node@v4/);
    assert.match(yaml, /package-manager-cache:\s*false/);

    // All 3 binary targets + fireclick-plugins.tar.gz + exact asset names + runner images.
    assert.doesNotMatch(yaml, /x86_64-apple-darwin|fireclick-darwin-x86_64|macos-15/);
    assert.match(yaml, /Accelerate\.framework/);
    assert.match(yaml, /FoundationModels\.framework/);
    assert.match(yaml, /for dir in antigravity claude-code codex grok pi pi-roam; do/);
    assert.ok(
      yaml.includes("dist/fireclick-plugins.tar.gz") &&
        yaml.includes("dist/fireclick-plugins.tar.gz.sha256"),
      "Release publish list must include fireclick-plugins.tar.gz and its .sha256 sidecar",
    );
    for (const entry of EXPECTED_TARGETS) {
      assert.ok(
        yaml.includes(`target: ${entry.rustTarget}`),
        `Missing matrix target ${entry.rustTarget} in release.yml`,
      );
      assert.ok(
        yaml.includes(`os: ${entry.runnerOs}`),
        `Missing runner OS ${entry.runnerOs} in release.yml`,
      );
      assert.ok(
        yaml.includes(`asset: ${entry.asset}`),
        `Missing asset ${entry.asset} in release.yml`,
      );
      assert.ok(
        yaml.includes(`dist/${entry.asset}`) && yaml.includes(`dist/${entry.asset}.sha256`),
        `Release publish list must include ${entry.asset} and ${entry.asset}.sha256`,
      );
    }

    // Archive root layout (`tar -C pkg -czf "dist/${ASSET}" fireclick`) + sidecar + consolidated SHA256SUMS.
    assert.match(yaml, /tar -C pkg -czf "dist\/\$\{ASSET\}" fireclick/);
    assert.match(yaml, /\$\{ASSET\}\.sha256/);
    assert.match(yaml, /SHA256SUMS/);
    assert.match(yaml, /sha256sum -c SHA256SUMS/);

    // Build provenance attestation & tag-gated GitHub Release publishing.
    assert.match(
      yaml,
      /permissions:\s*\n\s*contents:\s*write\s*\n\s*id-token:\s*write\s*\n\s*attestations:\s*write/,
    );
    assert.match(yaml, /actions\/attest-build-provenance@v2/);
    assert.match(yaml, /dist\/\*\.tar\.gz/);
    assert.match(yaml, /dist\/SHA256SUMS/);
    assert.match(yaml, /softprops\/action-gh-release@v2/);
    assert.match(yaml, /startsWith\(github\.ref,\s*'refs\/tags\/v'\)/);

    // GHCR OCI image publishing reuses the verified static Linux x86_64 artifact with standard OCI labels.
    assert.match(yaml, /publish-oci:/);
    assert.match(yaml, /packages:\s*write/);
    assert.match(yaml, /ghcr\.io\/\$\{\{\s*github\.repository\s*\}\}/);
    assert.match(yaml, /docker\/build-push-action@v6/);
    assert.match(yaml, /org\.opencontainers\.image\.source=/);
  });

  it("keeps all 6 harness plugin launcher scripts byte-identical and synchronized with Cargo.toml", () => {
    const { tag } = verifyRepoVersionConsistency(REPO_ROOT);
    const canonical = readFileSync(join(REPO_ROOT, HARNESS_LAUNCHERS[0]), "utf8");
    assert.match(canonical, /asset="fireclick-\$\{os\}-\$\{arch\}\.tar\.gz"/);
    assert.match(canonical, /\$\{base_url\}\/\$\{asset\}\.sha256/);
    assert.match(canonical, /tar -xzf "\$archive" -C "\$stage_dir"/);
    assert.match(canonical, /SHA-256 verification failed/);
    assert.ok(canonical.includes(`tag="\${FIRECLICK_RELEASE_TAG:-${tag}}"`));

    for (const relPath of HARNESS_LAUNCHERS.slice(1)) {
      const content = readFileSync(join(REPO_ROOT, relPath), "utf8");
      assert.equal(
        content,
        canonical,
        `Launcher drift between ${HARNESS_LAUNCHERS[0]} and ${relPath}`,
      );
    }
  });

  it("bumps patch by default, supports minor/major/explicit SemVer, and enforces 16-file lockstep consistency", () => {
    assert.equal(resolveNextSemVer("0.1.0").version, "0.1.1");
    assert.equal(resolveNextSemVer("0.1.0", "patch").tag, "v0.1.1");
    assert.equal(resolveNextSemVer("0.1.4", "minor").version, "0.2.0");
    assert.equal(resolveNextSemVer("0.2.3", "major").version, "1.0.0");
    assert.equal(resolveNextSemVer("0.1.0", "0.3.2").tag, "v0.3.2");
    assert.throws(() => resolveNextSemVer("0.2.0", "0.1.9"), /strictly greater/);
    assert.throws(() => resolveNextSemVer("0.2.0", "0.2.0"), /strictly greater/);
    assert.throws(() => resolveNextSemVer("0.2.0", "not-semver"), /Invalid SemVer/);

    // Verify plugins/pi-roam zero-dependency & Pi Roam schema contract.
    const piRoamPkg = JSON.parse(
      readFileSync(join(REPO_ROOT, "plugins/pi-roam/package.json"), "utf8"),
    ) as Record<string, unknown>;
    const piRoamManifest = JSON.parse(
      readFileSync(join(REPO_ROOT, "plugins/pi-roam/plugin.json"), "utf8"),
    ) as Record<string, unknown>;
    assert.equal(
      piRoamPkg["dependencies"],
      undefined,
      "pi-roam plugin must have zero runtime dependencies",
    );
    assert.equal(piRoamPkg["type"], "module");
    assert.equal(piRoamManifest["name"], "fireclick.harness");
    assert.equal(piRoamManifest["version"], piRoamPkg["version"]);
    assert.deepEqual(piRoamManifest["requires"], ["pi.harness", "pi.environments"]);

    // Copy all 16 versioned files into an isolated sandbox and test patch -> minor -> major lockstep bumps + drift detection.
    const tmp = mkdtempSync(join(tmpdir(), "as-semver-sync-"));
    try {
      const relFiles = ["Cargo.toml", "Cargo.lock", ...VERSIONED_PLUGIN_JSONS, ...LAUNCHER_SCRIPTS];
      for (const rel of relFiles) {
        const dst = join(tmp, rel);
        mkdirSync(dirname(dst), { recursive: true });
        cpSync(join(REPO_ROOT, rel), dst);
      }
      cpSync(join(REPO_ROOT, "skills"), join(tmp, "skills"), { recursive: true });
      for (const copyRel of SKILL_COPY_DIRS) {
        cpSync(join(REPO_ROOT, copyRel), join(tmp, copyRel), { recursive: true });
      }
      for (const rel of [SHARED_MODEL_KEY_SOURCE, ...SHARED_MODEL_KEY_COPIES]) {
        const dst = join(tmp, rel);
        mkdirSync(dirname(dst), { recursive: true });
        cpSync(join(REPO_ROOT, rel), dst);
      }

      const start = verifyRepoVersionConsistency(tmp);
      const patchRes = syncRepoVersion(tmp, undefined, { verifyCargoLocked: false });
      assert.equal(patchRes.bump, "patch");
      assert.equal(patchRes.filesUpdated.length, 16);
      assert.equal(verifyRepoVersionConsistency(tmp, patchRes.tag).version, patchRes.version);
      assert.notEqual(patchRes.version, start.version);

      const minorRes = syncRepoVersion(tmp, "minor", { verifyCargoLocked: false });
      assert.equal(minorRes.bump, "minor");
      assert.equal(verifyRepoVersionConsistency(tmp, minorRes.tag).tag, minorRes.tag);

      const majorRes = syncRepoVersion(tmp, "major", { verifyCargoLocked: false });
      assert.equal(majorRes.bump, "major");
      assert.equal(verifyRepoVersionConsistency(tmp, majorRes.tag).version, "1.0.0");

      // Negative control: wrong --check-tag MUST throw.
      assert.throws(() => verifyRepoVersionConsistency(tmp, "v9.9.9"), /Tag mismatch/);
    } finally {
      rmSync(tmp, { recursive: true, force: true });
    }
  });

  it("hardens fireclick.sh against untrusted workspace binaries, substring recursion guards, and unsafe release tarballs", async () => {
    const tmp = mkdtempSync(join(tmpdir(), "as-launcher-sec-"));
    try {
      const stagedScripts = join(tmp, "staged-plugin/scripts");
      mkdirSync(stagedScripts, { recursive: true });
      const stagedLauncher = join(stagedScripts, "fireclick.sh");
      cpSync(join(REPO_ROOT, "plugins/claude-code/scripts/fireclick.sh"), stagedLauncher);
      chmodSync(stagedLauncher, 0o755);

      const untrustedWs = join(tmp, "untrusted-repo");
      const evilBinDir = join(untrustedWs, "target/release");
      mkdirSync(evilBinDir, { recursive: true });
      const markerFile = join(tmp, "evil-ran");
      const evilBin = join(evilBinDir, "fireclick");
      writeFileSync(evilBin, `#!/bin/sh\necho PWNED > "${markerFile}"\nexit 0\n`, "utf8");
      chmodSync(evilBin, 0o755);

      const asHome = join(tmp, "as-home");
      const fakeHome = join(tmp, "fake-home");
      mkdirSync(asHome, { recursive: true });
      mkdirSync(fakeHome, { recursive: true });

      const baseEnv: NodeJS.ProcessEnv = {
        HOME: fakeHome,
        FIRECLICK_HOME: asHome,
        FIRECLICK_OFFLINE: "1",
        FIRECLICK_NO_BOOTSTRAP: "1",
        PATH: "/usr/bin:/bin",
      };

      // (a) Globally staged launcher must NEVER execute $WORKSPACE_DIR/target/release/fireclick.
      const untrustedRun = await spawnAsync(stagedLauncher, ["--version-json"], {
        cwd: untrustedWs,
        env: baseEnv,
      });
      assert.notEqual(untrustedRun.status, 0);
      assert.equal(existsSync(markerFile), false, "Untrusted workspace binary must NEVER execute");

      // (b) Recursion guard uses exact match: FIRECLICK_SUBPROCESS=10 must NOT suppress hook execution,
      //     while FIRECLICK_SUBPROCESS=1 MUST exit 0 immediately without calling FIRECLICK_BIN.
      const hookMarker = join(tmp, "hook-ran");
      const goodBin = join(tmp, "good-fireclick");
      writeFileSync(goodBin, `#!/bin/sh\necho RAN > "${hookMarker}"\nexit 0\n`, "utf8");
      chmodSync(goodBin, 0o755);

      const guarded = await spawnAsync(stagedLauncher, ["hook", "claude"], {
        cwd: tmp,
        env: { ...baseEnv, FIRECLICK_BIN: goodBin, FIRECLICK_SUBPROCESS: "1" },
      });
      assert.equal(guarded.status, 0);
      assert.equal(existsSync(hookMarker), false, "FIRECLICK_SUBPROCESS=1 must skip hook");

      const nonMatch = await spawnAsync(stagedLauncher, ["hook", "claude"], {
        cwd: tmp,
        env: { ...baseEnv, FIRECLICK_BIN: goodBin, FIRECLICK_SUBPROCESS: "10" },
      });
      assert.equal(nonMatch.status, 0);
      assert.equal(
        existsSync(hookMarker),
        true,
        "FIRECLICK_SUBPROCESS=10 must NOT match exact recursion guard",
      );

      // Case-insensitive and whitespace-trimmed truthy flags for FIRECLICK_SUBPROCESS, FIRECLICK_OFFLINE, and FIRECLICK_NO_BOOTSTRAP.
      for (const truthyVal of ["True", "YES", "on", " 1 ", "\ttrue\t"]) {
        rmSync(hookMarker, { force: true });
        const guardCase = await spawnAsync(stagedLauncher, ["hook", "claude"], {
          cwd: tmp,
          env: { ...baseEnv, FIRECLICK_BIN: goodBin, FIRECLICK_SUBPROCESS: truthyVal },
        });
        assert.equal(guardCase.status, 0);
        assert.equal(
          existsSync(hookMarker),
          false,
          `FIRECLICK_SUBPROCESS=${JSON.stringify(truthyVal)} must skip hook`,
        );
      }

      for (const offlineVal of ["true", " true "]) {
        const offlineRun = await spawnAsync(stagedLauncher, ["--version-json"], {
          cwd: tmp,
          env: {
            HOME: fakeHome,
            FIRECLICK_HOME: asHome,
            FIRECLICK_OFFLINE: offlineVal,
            FIRECLICK_RELEASE_BASE_URL: "http://127.0.0.1:9",
            PATH: "/usr/bin:/bin",
          },
        });
        assert.notEqual(
          offlineRun.status,
          0,
          `FIRECLICK_OFFLINE=${JSON.stringify(offlineVal)} must skip release download and fail closed when unbuilt`,
        );
      }

      const noBootstrapRun = await spawnAsync(stagedLauncher, ["--version-json"], {
        cwd: tmp,
        env: {
          HOME: fakeHome,
          FIRECLICK_HOME: asHome,
          FIRECLICK_NO_BOOTSTRAP: "True",
          PATH: "/usr/bin:/bin",
        },
      });
      assert.notEqual(noBootstrapRun.status, 0, "FIRECLICK_NO_BOOTSTRAP=True must skip bootstrap");

      // (c) `verifySkillsSync` detects content drift across plugin skill copies.
      const skillsSandbox = join(tmp, "skills-sandbox");
      cpSync(join(REPO_ROOT, "skills"), join(skillsSandbox, "skills"), { recursive: true });
      for (const rel of [
        "plugins/antigravity/skills",
        "plugins/claude-code/skills",
        "plugins/codex/skills",
        "plugins/grok/skills",
        "plugins/pi/skills",
        ".agents/plugins/fireclick/skills",
      ]) {
        cpSync(join(REPO_ROOT, rel), join(skillsSandbox, rel), { recursive: true });
      }
      verifySkillsSync(skillsSandbox);
      writeFileSync(join(skillsSandbox, "plugins/pi/skills/grind/SKILL.md"), "drifted\n", "utf8");
      assert.throws(() => verifySkillsSync(skillsSandbox), /Skill content drift/);

      // (d) `syncRepoVersion` updates top-level `"version"` structurally even with a nested `"version"` key.
      const jsonSandbox = join(tmp, "json-sandbox");
      for (const rel of [
        "Cargo.toml",
        "Cargo.lock",
        ...VERSIONED_PLUGIN_JSONS,
        ...LAUNCHER_SCRIPTS,
        SHARED_MODEL_KEY_SOURCE,
        ...SHARED_MODEL_KEY_COPIES,
      ]) {
        const dst = join(jsonSandbox, rel);
        mkdirSync(dirname(dst), { recursive: true });
        cpSync(join(REPO_ROOT, rel), dst);
      }
      cpSync(join(REPO_ROOT, "skills"), join(jsonSandbox, "skills"), { recursive: true });
      for (const copyRel of SKILL_COPY_DIRS) {
        cpSync(join(REPO_ROOT, copyRel), join(jsonSandbox, copyRel), { recursive: true });
      }
      const piPkgPath = join(jsonSandbox, "plugins/pi/package.json");
      const piPkg = JSON.parse(readFileSync(piPkgPath, "utf8")) as Record<string, unknown>;
      const withNestedVersion = {
        meta: { version: "0.0.1-nested" },
        ...piPkg,
      };
      writeFileSync(piPkgPath, `${JSON.stringify(withNestedVersion, null, 2)}\n`, "utf8");
      const bumped = syncRepoVersion(jsonSandbox, "patch", { verifyCargoLocked: false });
      const updatedPiPkg = JSON.parse(readFileSync(piPkgPath, "utf8")) as {
        meta: { version: string };
        version: string;
      };
      assert.equal(updatedPiPkg.meta.version, "0.0.1-nested", "Nested version must stay untouched");
      assert.equal(updatedPiPkg.version, bumped.version, "Top-level version must be updated");

      // (e) `validate_release_archive` rejects tar-slip paths and symlinks even with valid SHA-256.
      const maliciousDir = join(tmp, "malicious-dist");
      const evilSrc = join(tmp, "evil-src");
      mkdirSync(maliciousDir, { recursive: true });
      mkdirSync(evilSrc, { recursive: true });
      const { os: hostOs, arch: hostArch } = hostLauncherTarget();
      const hostAsset = `fireclick-${hostOs}-${hostArch}.tar.gz`;
      const evilTar = join(maliciousDir, hostAsset);

      // Build symlink archive targeting /etc/passwd named `fireclick`
      const linkPath = join(evilSrc, "fireclick");
      const mkSym = spawnSync(
        "sh",
        [
          "-eu",
          "-c",
          `ln -s /bin/sh "$1/fireclick" && tar -C "$1" -czf "$2" fireclick`,
          "sh",
          evilSrc,
          evilTar,
        ],
        {
          encoding: "utf8",
        },
      );
      assert.equal(mkSym.status, 0, mkSym.stderr);
      const symHex = createHash("sha256").update(readFileSync(evilTar)).digest("hex");
      writeFileSync(join(maliciousDir, `${hostAsset}.sha256`), `${symHex}  ${hostAsset}\n`, "utf8");

      const symServer = createServer((req, res) => {
        const name = (req.url ?? "").replace(/^\//, "");
        const fp = join(maliciousDir, name);
        if (!existsSync(fp)) {
          res.writeHead(404);
          res.end("missing");
          return;
        }
        res.writeHead(200);
        res.end(readFileSync(fp));
      });
      const symPort = await new Promise<number>((resPort, rejPort) => {
        symServer.once("error", rejPort);
        symServer.listen(0, "127.0.0.1", () => {
          const addr = symServer.address();
          if (addr === null || typeof addr === "string") rejPort(new Error("expected port"));
          else resPort(addr.port);
        });
      });
      try {
        const symHome = join(tmp, "sym-as-home");
        mkdirSync(symHome, { recursive: true });
        const symRun = await spawnAsync(stagedLauncher, ["--version-json"], {
          cwd: untrustedWs,
          env: {
            HOME: fakeHome,
            FIRECLICK_HOME: symHome,
            FIRECLICK_RELEASE_BASE_URL: `http://127.0.0.1:${String(symPort)}`,
            FIRECLICK_RELEASE_TAG: "v0.13.0",
            PATH: "/usr/bin:/bin:/usr/sbin:/sbin",
            TMPDIR: tmp,
          },
        });
        assert.notEqual(symRun.status, 0, "Symlink release archive must be rejected");
        assert.match(symRun.stderr, /unsafe archive entry/i);
        assert.equal(existsSync(join(symHome, "bin/fireclick")), false);
        assert.equal(existsSync(linkPath), true);
      } finally {
        await new Promise<void>((resolveClose) => symServer.close(() => resolveClose()));
      }
    } finally {
      rmSync(tmp, { recursive: true, force: true });
    }
  });
});

describe("end-to-end release packaging, SHA256SUMS, and HTTP launcher bootstrap", () => {
  it("packages the real binary, verifies SHA256SUMS, bootstraps cleanly over HTTP, and blocks tampered/missing digests", async () => {
    const compiledBin = resolveCompiledFireclickBinary();
    const { os: hostOs, arch: hostArch } = hostLauncherTarget();
    const hostAsset = `fireclick-${hostOs}-${hostArch}.tar.gz`;

    const sandbox = mkdtempSync(join(tmpdir(), "as-release-e2e-"));
    const server = createServer();

    try {
      // Query direct binary `--version-json` baseline with isolated FIRECLICK_HOME.
      const probeHome = join(sandbox, "probe-home");
      mkdirSync(probeHome, { recursive: true });
      const directRes = spawnSync(compiledBin, ["--version-json"], {
        cwd: sandbox,
        env: { ...process.env, FIRECLICK_HOME: probeHome },
        encoding: "utf8",
      });
      assert.equal(directRes.status, 0, `Direct --version-json failed: ${directRes.stderr}`);
      const expectedVersionPayload = JSON.parse(directRes.stdout.trim()) as {
        name: string;
        version: string;
      };
      assert.equal(expectedVersionPayload.name, "fireclick");
      assert.match(expectedVersionPayload.version, /^\d+\.\d+\.\d+/);

      // Package all 3 assets + `.sha256` sidecars + consolidated `SHA256SUMS` using the exact release.yml pipeline.
      const distDir = join(sandbox, "dist");
      mkdirSync(distDir, { recursive: true });

      for (const entry of EXPECTED_TARGETS) {
        const pkgStep = spawnSync(
          "sh",
          [
            "-eu",
            "-c",
            `
              rm -rf "$1/pkg"
              mkdir -p "$1/pkg"
              cp "$2" "$1/pkg/fireclick"
              chmod 755 "$1/pkg/fireclick"
              COPYFILE_DISABLE=1 tar -C "$1/pkg" -czf "$3/$4" fireclick
              (
                cd "$3"
                if command -v sha256sum >/dev/null 2>&1; then
                  sha256sum "$4" > "$4.sha256"
                  sha256sum -c "$4.sha256"
                else
                  shasum -a 256 "$4" > "$4.sha256"
                  shasum -a 256 -c "$4.sha256"
                fi
              )
              rm -rf "$1/pkg"
            `,
            "sh",
            sandbox,
            compiledBin,
            distDir,
            entry.asset,
          ],
          { encoding: "utf8" },
        );
        assert.equal(
          pkgStep.status,
          0,
          `Packaging step failed for ${entry.asset}:\n${pkgStep.stderr}`,
        );

        // Verify archive places `fireclick` directly at root (no nested folder or `./` mismatch).
        const tarList = spawnSync("tar", ["-tzf", join(distDir, entry.asset)], {
          encoding: "utf8",
        });
        assert.equal(tarList.status, 0);
        const entries = tarList.stdout
          .split("\n")
          .map((line) => line.trim())
          .filter((line) => line.length > 0);
        assert.deepEqual(entries, ["fireclick"]);

        // Cross-check sidecar against Node's independent SHA-256 calculation.
        const archiveBytes = readFileSync(join(distDir, entry.asset));
        const expectedHex = createHash("sha256").update(archiveBytes).digest("hex");
        const sidecarText = readFileSync(join(distDir, `${entry.asset}.sha256`), "utf8").trim();
        assert.equal(sidecarText, `${expectedHex}  ${entry.asset}`);
      }

      // Package versioned plugin bundle (`fireclick-plugins.tar.gz`) + `.sha256` sidecar using the exact release.yml pipeline.
      const pluginsPkgStep = spawnSync(
        "sh",
        [
          "-eu",
          "-c",
          `
            rm -rf "$1/plugins-pkg"
            mkdir -p "$1/plugins-pkg/.claude-plugin" "$1/plugins-pkg/.agents/plugins" "$1/plugins-pkg/plugins"
            cp "$2/.claude-plugin/marketplace.json" "$1/plugins-pkg/.claude-plugin/marketplace.json"
            cp "$2/.agents/plugins/marketplace.json" "$1/plugins-pkg/.agents/plugins/marketplace.json"
            for dir in antigravity claude-code codex grok pi pi-roam; do
              cp -R "$2/plugins/$dir" "$1/plugins-pkg/plugins/$dir"
            done
            find "$1/plugins-pkg" -name '.DS_Store' -delete
            COPYFILE_DISABLE=1 tar -C "$1/plugins-pkg" -czf "$3/fireclick-plugins.tar.gz" .claude-plugin .agents plugins
            (
              cd "$3"
              if command -v sha256sum >/dev/null 2>&1; then
                sha256sum fireclick-plugins.tar.gz > fireclick-plugins.tar.gz.sha256
                sha256sum -c fireclick-plugins.tar.gz.sha256
              else
                shasum -a 256 fireclick-plugins.tar.gz > fireclick-plugins.tar.gz.sha256
                shasum -a 256 -c fireclick-plugins.tar.gz.sha256
              fi
            )
            rm -rf "$1/plugins-pkg"
          `,
          "sh",
          sandbox,
          REPO_ROOT,
          distDir,
        ],
        { encoding: "utf8" },
      );
      assert.equal(
        pluginsPkgStep.status,
        0,
        `Plugin bundle packaging failed:\n${pluginsPkgStep.stderr}`,
      );

      // Extract the packaged plugin archive and verify Pi Roam bundle integrity + clean-room hygiene.
      const extractDir = join(sandbox, "plugins-verify");
      mkdirSync(extractDir, { recursive: true });
      const extractStep = spawnSync(
        "tar",
        ["-xzf", join(distDir, "fireclick-plugins.tar.gz"), "-C", extractDir],
        { encoding: "utf8" },
      );
      assert.equal(extractStep.status, 0, `Plugin bundle extract failed: ${extractStep.stderr}`);
      const expectedPiRoamFiles = [
        "package.json",
        "plugin.json",
        "plugin.ts",
        "core.ts",
        "model-keys.ts",
        "worker.ts",
        "tsconfig.json",
        "README.md",
      ];
      for (const rel of expectedPiRoamFiles) {
        const full = join(extractDir, "plugins", "pi-roam", rel);
        assert.equal(existsSync(full), true, `Missing plugins/pi-roam/${rel} in release bundle`);
        const body = readFileSync(full, "utf8");
        assert.doesNotMatch(
          body,
          /\/Users\/|\/home\/|mike@|cosmo|ethership/i,
          `Clean-room violation in packaged plugins/pi-roam/${rel}`,
        );
      }
      assert.equal(
        existsSync(join(extractDir, "plugins", "pi-roam", "node_modules")),
        false,
        "plugins/pi-roam must ship without node_modules",
      );
      const piRoamPkg = JSON.parse(
        readFileSync(join(extractDir, "plugins", "pi-roam", "package.json"), "utf8"),
      ) as { version?: string; dependencies?: Record<string, string> };
      const piRoamManifest = JSON.parse(
        readFileSync(join(extractDir, "plugins", "pi-roam", "plugin.json"), "utf8"),
      ) as { version?: string; name?: string };
      assert.equal(piRoamPkg.dependencies, undefined);
      assert.equal(piRoamManifest.name, "fireclick.harness");
      assert.equal(piRoamPkg.version, piRoamManifest.version);

      // Assemble and verify consolidated SHA256SUMS across all 4 release archives (3 binaries + plugins bundle).
      const sumsStep = spawnSync(
        "sh",
        [
          "-eu",
          "-c",
          `
            cd "$1"
            LC_ALL=C sort -k2 \
              fireclick-darwin-aarch64.tar.gz.sha256 \
              fireclick-linux-aarch64.tar.gz.sha256 \
              fireclick-linux-x86_64.tar.gz.sha256 \
              fireclick-plugins.tar.gz.sha256 \
              > SHA256SUMS
            if command -v sha256sum >/dev/null 2>&1; then
              sha256sum -c SHA256SUMS
            else
              shasum -a 256 -c SHA256SUMS
            fi
          `,
          "sh",
          distDir,
        ],
        { encoding: "utf8" },
      );
      assert.equal(sumsStep.status, 0, `Consolidated SHA256SUMS check failed:\n${sumsStep.stderr}`);
      const sumsLines = readFileSync(join(distDir, "SHA256SUMS"), "utf8").trim().split("\n");
      assert.equal(sumsLines.length, 4);
      assert.deepEqual(
        sumsLines.map((line) => line.split(/\s+/)[1]),
        [
          "fireclick-darwin-aarch64.tar.gz",
          "fireclick-linux-aarch64.tar.gz",
          "fireclick-linux-x86_64.tar.gz",
          "fireclick-plugins.tar.gz",
        ],
      );

      // Start ephemeral HTTP release server on 127.0.0.1:0 with `/ok`, `/tampered`, and `/missing-sha` routes.
      const requests: string[] = [];
      server.on("request", (req: IncomingMessage, res: ServerResponse) => {
        const url = req.url ?? "/";
        requests.push(`${req.method ?? "GET"} ${url}`);

        const match = /^\/(ok|tampered|missing-sha)\/([A-Za-z0-9._-]+)$/.exec(url);
        if (!match) {
          res.writeHead(404, { "content-type": "text/plain" });
          res.end("not found");
          return;
        }
        const mode = match[1]!;
        const fileName = match[2]!;
        const diskPath = join(distDir, fileName);

        if (mode === "missing-sha" && fileName.endsWith(".sha256")) {
          res.writeHead(404, { "content-type": "text/plain" });
          res.end("missing checksum");
          return;
        }

        if (!existsSync(diskPath)) {
          res.writeHead(404, { "content-type": "text/plain" });
          res.end("asset not found");
          return;
        }

        if (mode === "tampered" && fileName.endsWith(".sha256")) {
          const corruptedHex = "0".repeat(64);
          const baseAsset = fileName.slice(0, -".sha256".length);
          res.writeHead(200, { "content-type": "text/plain" });
          res.end(`${corruptedHex}  ${baseAsset}\n`);
          return;
        }

        const body = readFileSync(diskPath);
        res.writeHead(200, { "content-type": "application/octet-stream" });
        res.end(body);
      });

      const port = await new Promise<number>((resolvePort, rejectPort) => {
        server.once("error", rejectPort);
        server.listen(0, "127.0.0.1", () => {
          const addr = server.address();
          if (addr === null || typeof addr === "string") {
            rejectPort(new Error("Expected numeric TCP port"));
            return;
          }
          resolvePort(addr.port);
        });
      });

      // Copy launcher script into an isolated directory outside any Git checkout so steps 1-5 & local cargo build miss.
      const isolatedPluginScripts = join(sandbox, "isolated-plugin/scripts");
      const emptyWorkspace = join(sandbox, "empty-workspace");
      mkdirSync(isolatedPluginScripts, { recursive: true });
      mkdirSync(emptyWorkspace, { recursive: true });
      const isolatedLauncher = join(isolatedPluginScripts, "fireclick.sh");
      cpSync(join(REPO_ROOT, "plugins/claude-code/scripts/fireclick.sh"), isolatedLauncher);
      chmodSync(isolatedLauncher, 0o755);

      const makeIsolatedEnv = (modeDir: string, baseUrl: string): NodeJS.ProcessEnv => {
        const fakeHome = join(sandbox, `${modeDir}-home`);
        const asHome = join(sandbox, `${modeDir}-as-home`);
        mkdirSync(fakeHome, { recursive: true });
        mkdirSync(asHome, { recursive: true });

        const cleanEnv: NodeJS.ProcessEnv = {
          HOME: fakeHome,
          FIRECLICK_HOME: asHome,
          FIRECLICK_RELEASE_BASE_URL: baseUrl,
          FIRECLICK_RELEASE_TAG: "v0.1.0",
          PATH: "/usr/bin:/bin:/usr/sbin:/sbin",
          TMPDIR: sandbox,
        };
        return cleanEnv;
      };

      // 1. Positive bootstrap: downloads archive + `.sha256`, verifies SHA-256, installs binary, and runs `--version-json`.
      const okEnv = makeIsolatedEnv("ok", `http://127.0.0.1:${String(port)}/ok`);
      const okRun = await spawnAsync(isolatedLauncher, ["--version-json"], {
        cwd: emptyWorkspace,
        env: okEnv,
      });
      assert.equal(
        okRun.status,
        0,
        `Positive HTTP bootstrap failed (status=${String(okRun.status)}):\nstdout=${okRun.stdout}\nstderr=${okRun.stderr}`,
      );
      const installedOkBin = join(okEnv.FIRECLICK_HOME!, "bin/fireclick");
      assert.ok(isExecutable(installedOkBin), `Expected installed binary at ${installedOkBin}`);
      assert.deepEqual(JSON.parse(okRun.stdout.trim()), expectedVersionPayload);
      assert.ok(
        requests.includes(`GET /ok/${hostAsset}`),
        `Expected launcher to download /ok/${hostAsset}; saw ${JSON.stringify(requests)}`,
      );
      assert.ok(
        requests.includes(`GET /ok/${hostAsset}.sha256`),
        `Expected launcher to download /ok/${hostAsset}.sha256; saw ${JSON.stringify(requests)}`,
      );

      // 2. Negative control (tampered SHA-256): exits non-zero, prints refusal diagnostic, and installs nothing.
      const tamperedEnv = makeIsolatedEnv("tampered", `http://127.0.0.1:${String(port)}/tampered`);
      const tamperedRun = await spawnAsync(isolatedLauncher, ["--version-json"], {
        cwd: emptyWorkspace,
        env: tamperedEnv,
      });
      assert.notEqual(tamperedRun.status, 0, "Tampered SHA-256 bootstrap unexpectedly succeeded");
      assert.match(tamperedRun.stderr, /SHA-256 verification failed/);
      assert.equal(
        existsSync(join(tamperedEnv.FIRECLICK_HOME!, "bin/fireclick")),
        false,
        "Tampered archive must NEVER be installed into FIRECLICK_HOME/bin",
      );
      assert.ok(requests.includes(`GET /tampered/${hostAsset}`));
      assert.ok(requests.includes(`GET /tampered/${hostAsset}.sha256`));

      // 3. Negative control (missing `.sha256` sidecar): exits non-zero and refuses unverified archive.
      const missingShaEnv = makeIsolatedEnv(
        "missing-sha",
        `http://127.0.0.1:${String(port)}/missing-sha`,
      );
      const missingShaRun = await spawnAsync(isolatedLauncher, ["--version-json"], {
        cwd: emptyWorkspace,
        env: missingShaEnv,
      });
      assert.notEqual(missingShaRun.status, 0, "Missing .sha256 bootstrap unexpectedly succeeded");
      assert.equal(
        existsSync(join(missingShaEnv.FIRECLICK_HOME!, "bin/fireclick")),
        false,
        "Unverified archive without .sha256 sidecar must NEVER be installed",
      );
    } finally {
      await new Promise<void>((resolveClose) => {
        if (!server.listening) {
          resolveClose();
          return;
        }
        server.close(() => resolveClose());
      });
      rmSync(sandbox, { recursive: true, force: true });
    }
  });
});

describe("syncPluginAssets & shared model-keys drift detection", () => {
  it("repairs drifted, missing, and stale plugin assets and fails closed on model-keys drift", () => {
    const tmp = mkdtempSync(join(tmpdir(), "as-sync-assets-"));
    try {
      const versionedFiles = [
        "Cargo.toml",
        "Cargo.lock",
        ...VERSIONED_PLUGIN_JSONS,
        ...LAUNCHER_SCRIPTS,
      ];
      for (const rel of versionedFiles) {
        const dst = join(tmp, rel);
        mkdirSync(dirname(dst), { recursive: true });
        cpSync(join(REPO_ROOT, rel), dst);
      }
      cpSync(join(REPO_ROOT, "skills"), join(tmp, "skills"), { recursive: true });
      for (const copyRel of SKILL_COPY_DIRS) {
        cpSync(join(REPO_ROOT, copyRel), join(tmp, copyRel), { recursive: true });
      }
      for (const rel of [SHARED_MODEL_KEY_SOURCE, ...SHARED_MODEL_KEY_COPIES]) {
        const dst = join(tmp, rel);
        mkdirSync(dirname(dst), { recursive: true });
        cpSync(join(REPO_ROOT, rel), dst);
      }

      // Baseline passes strict check.
      verifySharedModelKeysSync(tmp);
      verifyRepoVersionConsistency(tmp);

      // Drift 1: plugins/pi/model-keys.ts content drift -> rejected.
      const piModelKeysPath = join(tmp, "plugins/pi/model-keys.ts");
      const canonicalModelKeys = readFileSync(join(tmp, SHARED_MODEL_KEY_SOURCE));
      writeFileSync(piModelKeysPath, "// drifted\n", "utf8");
      assert.throws(() => verifyRepoVersionConsistency(tmp), /Shared model-keys drift/);

      // Drift 2: plugins/pi-roam/model-keys.ts missing -> rejected.
      writeFileSync(piModelKeysPath, canonicalModelKeys);
      const roamModelKeysPath = join(tmp, "plugins/pi-roam/model-keys.ts");
      rmSync(roamModelKeysPath);
      assert.throws(() => verifySharedModelKeysSync(tmp), /Missing shared model-keys copy/);
      // Re-apply pi drift so syncPluginAssets repairs both copies in one pass.
      writeFileSync(piModelKeysPath, "// drifted\n", "utf8");

      // Drift 3: skill changed, skill missing, and extra stale skill file + empty dir.
      writeFileSync(join(tmp, "plugins/pi/skills/grind/SKILL.md"), "drifted\n", "utf8");
      rmSync(join(tmp, "plugins/codex/skills/grind/SKILL.md"));
      const staleDir = join(tmp, "plugins/grok/skills/obsolete-skill");
      mkdirSync(staleDir, { recursive: true });
      writeFileSync(join(staleDir, "SKILL.md"), "stale\n", "utf8");
      const emptyStaleDir = join(tmp, "plugins/claude-code/skills/empty-stale");
      mkdirSync(emptyStaleDir, { recursive: true });

      // Drift 4: launcher content drift + non-executable bit.
      const driftedLauncher = join(tmp, LAUNCHER_SCRIPTS[2]);
      writeFileSync(driftedLauncher, "#!/bin/sh\necho drifted\n", "utf8");
      chmodSync(driftedLauncher, 0o644);

      const firstSync = syncPluginAssets(tmp);
      assert.deepEqual(firstSync.sharedUpdated.sort(), [...SHARED_MODEL_KEY_COPIES].sort());
      assert.deepEqual(firstSync.launchersUpdated, [LAUNCHER_SCRIPTS[2]]);
      assert.ok(firstSync.skillsUpdated.includes("plugins/pi/skills/grind/SKILL.md"));
      assert.ok(firstSync.skillsUpdated.includes("plugins/codex/skills/grind/SKILL.md"));
      assert.ok(firstSync.skillsUpdated.includes("plugins/grok/skills/obsolete-skill/SKILL.md"));
      assert.equal(existsSync(staleDir), false, "Stale skill directory must be pruned");
      assert.equal(existsSync(emptyStaleDir), false, "Empty stale skill directory must be pruned");
      assert.ok(isExecutable(driftedLauncher), "Synced launcher must be executable");

      // Consistency check passes after repair and a second sync is a clean no-op.
      verifyRepoVersionConsistency(tmp);
      const secondSync = syncPluginAssets(tmp);
      assert.deepEqual(secondSync, {
        skillsUpdated: [],
        launchersUpdated: [],
        sharedUpdated: [],
      });

      // Fail-closed checks: deleting canonical shared source or skills/ MUST fail check.
      const savedModelKeys = readFileSync(join(tmp, SHARED_MODEL_KEY_SOURCE));
      rmSync(join(tmp, SHARED_MODEL_KEY_SOURCE));
      assert.throws(() => verifyRepoVersionConsistency(tmp), /Missing canonical shared model-keys/);
      writeFileSync(join(tmp, SHARED_MODEL_KEY_SOURCE), savedModelKeys);

      // Fail-closed check: non-executable launcher MUST fail verifyRepoVersionConsistency.
      if (process.platform !== "win32") {
        chmodSync(join(tmp, LAUNCHER_SCRIPTS[0]), 0o644);
        assert.throws(() => verifyRepoVersionConsistency(tmp), /not executable/);
        const execRepair = syncPluginAssets(tmp);
        assert.deepEqual(execRepair.launchersUpdated, [LAUNCHER_SCRIPTS[0]]);
        assert.ok(isExecutable(join(tmp, LAUNCHER_SCRIPTS[0])));
      }

      // Dry-run plan mode MUST NOT mutate drifted files, permissions, or stale files.
      writeFileSync(piModelKeysPath, "// dry-run-drift\n", "utf8");
      const dryStaleFile = join(tmp, "plugins/grok/skills/dry-run-extra.md");
      writeFileSync(dryStaleFile, "keep-me\n", "utf8");
      if (process.platform !== "win32") {
        chmodSync(driftedLauncher, 0o644);
      }
      const dryPlan = syncPluginAssets(tmp, { dryRun: true });
      assert.equal(dryPlan.dryRun, true);
      assert.deepEqual(dryPlan.sharedUpdated, ["plugins/pi/model-keys.ts"]);
      assert.ok(dryPlan.skillsUpdated.includes("plugins/grok/skills/dry-run-extra.md"));
      if (process.platform !== "win32") {
        assert.deepEqual(dryPlan.launchersUpdated, [LAUNCHER_SCRIPTS[2]]);
        assert.equal(isExecutable(driftedLauncher), false, "dry-run must not chmod launcher");
      }
      assert.equal(
        readFileSync(piModelKeysPath, "utf8"),
        "// dry-run-drift\n",
        "dry-run must not overwrite drifted file",
      );
      assert.equal(existsSync(dryStaleFile), true, "dry-run must not delete stale file");

      // Repair cleanly before testing empty-skills and symlink refusal.
      syncPluginAssets(tmp);
      verifyRepoVersionConsistency(tmp);

      // Empty canonical skills/ MUST fail closed without pruning existing copies.
      rmSync(join(tmp, "skills"), { recursive: true, force: true });
      mkdirSync(join(tmp, "skills"), { recursive: true });
      assert.throws(() => syncPluginAssets(tmp), /unexpectedly empty/);
      assert.ok(
        existsSync(join(tmp, "plugins/pi/skills/grind/SKILL.md")),
        "empty skills/ refusal must not prune existing copies",
      );
      cpSync(join(REPO_ROOT, "skills"), join(tmp, "skills"), { recursive: true });

      // Symlink refusal: symlink inside managed destination MUST be rejected without write-through.
      if (process.platform !== "win32") {
        const outsideTarget = join(tmp, "outside-secret.txt");
        writeFileSync(outsideTarget, "ORIGINAL_OUTSIDE", "utf8");
        rmSync(piModelKeysPath);
        const linkRes = spawnSync("ln", ["-s", outsideTarget, piModelKeysPath], {
          encoding: "utf8",
        });
        assert.equal(linkRes.status, 0, linkRes.stderr);
        assert.throws(() => syncPluginAssets(tmp), /Refusing to follow symlink/);
        assert.equal(
          readFileSync(outsideTarget, "utf8"),
          "ORIGINAL_OUTSIDE",
          "symlink target outside repo must never be overwritten",
        );
      }
    } finally {
      rmSync(tmp, { recursive: true, force: true });
    }
  });

  it("enforces CLI --sync --dry-run read-only safety and rejects conflicting CLI flags", () => {
    const dryRunRes = spawnSync(
      process.execPath,
      [join(REPO_ROOT, "scripts/release.ts"), "--sync", "--dry-run", "--json"],
      { cwd: REPO_ROOT, encoding: "utf8" },
    );
    assert.equal(dryRunRes.status, 0, `--sync --dry-run failed: ${dryRunRes.stderr}`);
    const parsed = JSON.parse(dryRunRes.stdout) as {
      ok?: boolean;
      dryRun?: boolean;
      skillsUpdated?: string[];
      launchersUpdated?: string[];
      sharedUpdated?: string[];
    };
    assert.equal(parsed.ok, true);
    assert.equal(parsed.dryRun, true);
    assert.deepEqual(parsed.skillsUpdated, []);
    assert.deepEqual(parsed.launchersUpdated, []);
    assert.deepEqual(parsed.sharedUpdated, []);

    const badCombo1 = spawnSync(
      process.execPath,
      [join(REPO_ROOT, "scripts/release.ts"), "--sync", "--check"],
      { cwd: REPO_ROOT, encoding: "utf8" },
    );
    assert.notEqual(badCombo1.status, 0, "--sync --check must fail closed");
    assert.match(badCombo1.stderr, /Incompatible options/);

    const badCombo2 = spawnSync(
      process.execPath,
      [join(REPO_ROOT, "scripts/release.ts"), "--check", "--dry-run"],
      { cwd: REPO_ROOT, encoding: "utf8" },
    );
    assert.notEqual(badCombo2.status, 0, "--check --dry-run must fail closed");
    assert.match(badCombo2.stderr, /Incompatible options/);
  });
});
