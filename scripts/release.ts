#!/usr/bin/env node
// Clean-room SemVer release manager for `fireclick`:
//   - Defaults to `patch` bump (`0.1.0` -> `0.1.1`), with `minor`, `major`, or explicit `X.Y.Z` overrides.
//   - Keeps Cargo.toml, Cargo.lock, all 8 versioned plugin manifests, and all 6 harness launcher scripts
//     in strict lockstep (`tag="${FIRECLICK_RELEASE_TAG:-vX.Y.Z}"` + byte-identical launcher invariant).
//   - Supports `--dry-run`, `--check`, `--check-tag <vX.Y.Z>`, `--apply-only`, `--no-verify`, `--no-push`, and `--json`.
import { spawnSync } from "node:child_process";
import {
  chmodSync,
  existsSync,
  lstatSync,
  mkdirSync,
  readdirSync,
  readFileSync,
  renameSync,
  rmSync,
  rmdirSync,
  writeFileSync,
} from "node:fs";
import { basename, dirname, join, resolve } from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";

const THIS_DIR = dirname(fileURLToPath(import.meta.url));
export const DEFAULT_REPO_ROOT = resolve(THIS_DIR, "..");

export type BumpKind = "patch" | "minor" | "major";

export interface SemVer {
  readonly major: number;
  readonly minor: number;
  readonly patch: number;
}

export const WORKSPACE_CRATE_NAMES = ["fc-ai", "fc-core", "fireclick-cli"] as const;

export const VERSIONED_PLUGIN_JSONS = [
  "plugins/antigravity/plugin.json",
  ".agents/plugins/fireclick/plugin.json",
  "plugins/claude-code/.claude-plugin/plugin.json",
  "plugins/codex/.codex-plugin/plugin.json",
  "plugins/grok/.grok-plugin/plugin.json",
  "plugins/pi/package.json",
  "plugins/pi-roam/package.json",
  "plugins/pi-roam/plugin.json",
] as const;

export const LAUNCHER_SCRIPTS = [
  "plugins/claude-code/scripts/fireclick.sh",
  "plugins/codex/scripts/fireclick.sh",
  "plugins/grok/scripts/fireclick.sh",
  "plugins/antigravity/scripts/fireclick.sh",
  "plugins/pi/scripts/fireclick.sh",
  ".agents/plugins/fireclick/scripts/fireclick.sh",
] as const;

export const SKILL_COPY_DIRS = [
  "plugins/antigravity/skills",
  "plugins/claude-code/skills",
  "plugins/codex/skills",
  "plugins/grok/skills",
  "plugins/pi/skills",
  ".agents/plugins/fireclick/skills",
] as const;

export const SHARED_MODEL_KEY_SOURCE = "plugins/shared/model-keys.ts";

export const SHARED_MODEL_KEY_COPIES = [
  "plugins/pi/model-keys.ts",
  "plugins/pi-roam/model-keys.ts",
] as const;

export interface ReleaseSyncResult {
  readonly previousVersion: string;
  readonly version: string;
  readonly tag: string;
  readonly bump: string;
  readonly dryRun: boolean;
  readonly filesUpdated: readonly string[];
  readonly committed: boolean;
  readonly pushed: boolean;
  readonly localSynced?: boolean;
}

export function parseSemVer(raw: string): SemVer {
  const trimmed = raw.trim().replace(/^v/, "");
  const match = /^(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)$/.exec(trimmed);
  if (!match) {
    throw new Error(`Invalid SemVer '${raw}' (expected MAJOR.MINOR.PATCH, e.g. 0.1.1)`);
  }
  return {
    major: Number(match[1]),
    minor: Number(match[2]),
    patch: Number(match[3]),
  };
}

export function formatSemVer(v: SemVer): string {
  return `${String(v.major)}.${String(v.minor)}.${String(v.patch)}`;
}

export function compareSemVer(a: SemVer, b: SemVer): number {
  if (a.major !== b.major) return a.major - b.major;
  if (a.minor !== b.minor) return a.minor - b.minor;
  return a.patch - b.patch;
}

export function resolveNextSemVer(
  currentRaw: string,
  spec: string = "patch",
  allowSame = false,
): { next: SemVer; version: string; tag: string; bump: string } {
  const current = parseSemVer(currentRaw);
  const normalized = spec.trim().toLowerCase();

  let next: SemVer;
  let bump: string;
  if (normalized === "" || normalized === "patch") {
    next = { major: current.major, minor: current.minor, patch: current.patch + 1 };
    bump = "patch";
  } else if (normalized === "minor") {
    next = { major: current.major, minor: current.minor + 1, patch: 0 };
    bump = "minor";
  } else if (normalized === "major") {
    next = { major: current.major + 1, minor: 0, patch: 0 };
    bump = "major";
  } else {
    next = parseSemVer(spec);
    const cmp = compareSemVer(next, current);
    if (cmp < 0 || (cmp === 0 && !allowSame)) {
      throw new Error(
        `Target version ${formatSemVer(next)} must be strictly greater than current version ${formatSemVer(current)}`,
      );
    }
    bump = "explicit";
  }

  const version = formatSemVer(next);
  return { next, version, tag: `v${version}`, bump };
}

export function readWorkspaceCargoVersion(repoRoot: string): string {
  const cargoTomlPath = join(repoRoot, "Cargo.toml");
  const text = readFileSync(cargoTomlPath, "utf8");
  const match = /\[workspace\.package\][\s\S]*?\nversion\s*=\s*"([^"]+)"/.exec(text);
  if (!match?.[1]) {
    throw new Error(`Failed to locate [workspace.package] version in ${cargoTomlPath}`);
  }
  parseSemVer(match[1]);
  return match[1];
}

function updateCargoTomlText(text: string, nextVersion: string): string {
  let replaced = false;
  const updated = text.replace(
    /(\[workspace\.package\][\s\S]*?\nversion\s*=\s*")([^"]+)(")/,
    (_m, prefix: string, _old: string, suffix: string) => {
      replaced = true;
      return `${prefix}${nextVersion}${suffix}`;
    },
  );
  if (!replaced) {
    throw new Error("Could not update [workspace.package] version in Cargo.toml");
  }
  return updated;
}

function updateCargoLockText(text: string, nextVersion: string): string {
  const namesPattern = WORKSPACE_CRATE_NAMES.join("|");
  const re = new RegExp(
    `(\\[\\[package\\]\\]\\r?\\nname = "(?:${namesPattern})"\\r?\\nversion = ")([^"]+)(")`,
    "g",
  );
  let count = 0;
  const updated = text.replace(re, (_m, prefix: string, _old: string, suffix: string) => {
    count += 1;
    return `${prefix}${nextVersion}${suffix}`;
  });
  if (count !== WORKSPACE_CRATE_NAMES.length) {
    throw new Error(
      `Expected ${String(WORKSPACE_CRATE_NAMES.length)} workspace packages in Cargo.lock, matched ${String(count)}`,
    );
  }
  return updated;
}

function detectJsonIndent(text: string): string | number {
  const match = /\r?\n([ \t]+)"/.exec(text);
  if (match?.[1]) return match[1];
  return 2;
}

function updatePluginJsonText(text: string, nextVersion: string, relPath: string): string {
  const parsed: unknown = JSON.parse(text);
  if (typeof parsed !== "object" || parsed === null || Array.isArray(parsed)) {
    throw new Error(`Expected top-level JSON object in ${relPath}`);
  }
  const obj = parsed as Record<string, unknown>;
  if (typeof obj["version"] !== "string") {
    throw new Error(`Could not find top-level string "version" field in ${relPath}`);
  }
  const updatedObj: Record<string, unknown> = {};
  for (const [k, v] of Object.entries(obj)) {
    updatedObj[k] = k === "version" ? nextVersion : v;
  }
  const eol = text.includes("\r\n") ? "\r\n" : "\n";
  const trailingNewline = text.endsWith("\n") ? eol : "";
  const serialized = JSON.stringify(updatedObj, null, detectJsonIndent(text)).replace(/\n/g, eol);
  return `${serialized}${trailingNewline}`;
}

let atomicWriteSeq = 0;

function assertNotSymlink(filePath: string, label: string): void {
  let st;
  try {
    st = lstatSync(filePath);
  } catch (err) {
    if ((err as NodeJS.ErrnoException).code === "ENOENT") return;
    throw err;
  }
  if (st.isSymbolicLink()) {
    throw new Error(`Refusing to follow symlink at ${label}: ${filePath}`);
  }
}

function assertNoSymlinkAncestors(repoRoot: string, relPath: string): void {
  const parts = relPath.split("/").filter((p) => p.length > 0);
  let cur = repoRoot;
  for (const part of parts) {
    cur = join(cur, part);
    assertNotSymlink(cur, relPath);
  }
}

function writeFileAtomically(destPath: string, content: Buffer | string, mode?: number): void {
  const dir = dirname(destPath);
  mkdirSync(dir, { recursive: true });
  atomicWriteSeq += 1;
  const tmpPath = join(
    dir,
    `.${basename(destPath)}.tmp.${String(process.pid)}.${String(atomicWriteSeq)}`,
  );
  try {
    writeFileSync(tmpPath, content);
    if (mode !== undefined) {
      chmodSync(tmpPath, mode);
    }
    renameSync(tmpPath, destPath);
  } catch (err) {
    try {
      rmSync(tmpPath, { force: true });
    } catch {
      // Ignore cleanup failures after write error.
    }
    throw err;
  }
}

function isFileExecutable(filePath: string): boolean {
  if (process.platform === "win32") return true;
  const st = lstatSync(filePath);
  return (st.mode & 0o111) === 0o111;
}

function listFilesRecursive(rootDir: string, prefix = ""): string[] {
  assertNotSymlink(rootDir, prefix || rootDir);
  const out: string[] = [];
  const entries = readdirSync(rootDir).sort();
  for (const entry of entries) {
    if (entry === ".DS_Store") continue;
    const abs = join(rootDir, entry);
    const rel = prefix.length > 0 ? `${prefix}/${entry}` : entry;
    const st = lstatSync(abs);
    if (st.isSymbolicLink()) {
      throw new Error(`Refusing to traverse symlink inside managed tree: ${rel}`);
    }
    if (st.isDirectory()) {
      out.push(...listFilesRecursive(abs, rel));
    } else if (st.isFile()) {
      out.push(rel);
    }
  }
  return out;
}

export function verifySkillsSync(repoRoot: string): void {
  const canonicalDir = join(repoRoot, "skills");
  if (!existsSync(canonicalDir)) {
    throw new Error(`Missing canonical skills directory: skills`);
  }
  assertNotSymlink(canonicalDir, "skills");
  const canonicalFiles = listFilesRecursive(canonicalDir);
  if (canonicalFiles.length === 0) {
    throw new Error("Canonical skills directory 'skills/' is unexpectedly empty");
  }
  for (const copyRel of SKILL_COPY_DIRS) {
    const copyDir = join(repoRoot, copyRel);
    if (!existsSync(copyDir)) {
      throw new Error(`Missing plugin skills copy directory: ${copyRel}`);
    }
    assertNoSymlinkAncestors(repoRoot, copyRel);
    const copyFiles = listFilesRecursive(copyDir);
    if (
      copyFiles.length !== canonicalFiles.length ||
      copyFiles.some((f, idx) => f !== canonicalFiles[idx])
    ) {
      throw new Error(`Skill file list drift detected between skills/ and ${copyRel}/`);
    }
    for (const relFile of canonicalFiles) {
      const a = readFileSync(join(canonicalDir, relFile));
      const b = readFileSync(join(copyDir, relFile));
      if (!a.equals(b)) {
        throw new Error(`Skill content drift detected: skills/${relFile} != ${copyRel}/${relFile}`);
      }
    }
  }
}

export function verifySharedModelKeysSync(repoRoot: string): void {
  const canonicalPath = join(repoRoot, SHARED_MODEL_KEY_SOURCE);
  if (!existsSync(canonicalPath)) {
    throw new Error(`Missing canonical shared model-keys source: ${SHARED_MODEL_KEY_SOURCE}`);
  }
  assertNoSymlinkAncestors(repoRoot, SHARED_MODEL_KEY_SOURCE);
  const canonicalBytes = readFileSync(canonicalPath);
  for (const copyRel of SHARED_MODEL_KEY_COPIES) {
    const copyPath = join(repoRoot, copyRel);
    if (!existsSync(copyPath)) {
      throw new Error(`Missing shared model-keys copy: ${copyRel}`);
    }
    assertNoSymlinkAncestors(repoRoot, copyRel);
    const copyBytes = readFileSync(copyPath);
    if (!canonicalBytes.equals(copyBytes)) {
      throw new Error(`Shared model-keys drift detected: ${SHARED_MODEL_KEY_SOURCE} != ${copyRel}`);
    }
  }
}

function pruneEmptySubdirs(rootDir: string, currentDir = rootDir): void {
  for (const entry of readdirSync(currentDir)) {
    const abs = join(currentDir, entry);
    const st = lstatSync(abs);
    if (st.isSymbolicLink()) {
      throw new Error(`Refusing to prune symlink inside managed tree: ${abs}`);
    }
    if (st.isDirectory()) {
      pruneEmptySubdirs(rootDir, abs);
    }
  }
  if (currentDir !== rootDir && readdirSync(currentDir).length === 0) {
    rmdirSync(currentDir);
  }
}

export interface PluginAssetSyncResult {
  readonly skillsUpdated: string[];
  readonly launchersUpdated: string[];
  readonly sharedUpdated: string[];
  readonly dryRun?: boolean;
}

interface PlannedFileWrite {
  readonly relPath: string;
  readonly dstPath: string;
  readonly bytes: Buffer;
  readonly mode?: number;
}

interface PlannedAssetSync {
  readonly skillWrites: PlannedFileWrite[];
  readonly skillDeletes: Array<{ readonly relPath: string; readonly absPath: string }>;
  readonly skillPruneRoots: string[];
  readonly launcherWrites: PlannedFileWrite[];
  readonly sharedWrites: PlannedFileWrite[];
  readonly result: PluginAssetSyncResult;
}

function planPluginAssetSync(repoRoot: string, dryRun: boolean): PlannedAssetSync {
  // Validate and inventory ALL canonical sources up-front before touching any file on disk.
  const canonicalSkillsDir = join(repoRoot, "skills");
  if (!existsSync(canonicalSkillsDir)) {
    throw new Error("Missing canonical skills directory: skills");
  }
  assertNoSymlinkAncestors(repoRoot, "skills");
  const canonicalSkills = listFilesRecursive(canonicalSkillsDir);
  if (canonicalSkills.length === 0) {
    throw new Error("Canonical skills directory 'skills/' is unexpectedly empty");
  }
  const canonicalSkillBytes = new Map<string, Buffer>();
  for (const relFile of canonicalSkills) {
    canonicalSkillBytes.set(relFile, readFileSync(join(canonicalSkillsDir, relFile)));
  }

  const canonicalLauncherRel = LAUNCHER_SCRIPTS[0];
  const canonicalLauncherPath = join(repoRoot, canonicalLauncherRel);
  if (!existsSync(canonicalLauncherPath)) {
    throw new Error(`Missing canonical launcher script: ${canonicalLauncherRel}`);
  }
  assertNoSymlinkAncestors(repoRoot, canonicalLauncherRel);
  const canonicalLauncherBytes = readFileSync(canonicalLauncherPath);

  const canonicalModelKeysPath = join(repoRoot, SHARED_MODEL_KEY_SOURCE);
  if (!existsSync(canonicalModelKeysPath)) {
    throw new Error(`Missing canonical shared model-keys source: ${SHARED_MODEL_KEY_SOURCE}`);
  }
  assertNoSymlinkAncestors(repoRoot, SHARED_MODEL_KEY_SOURCE);
  const canonicalModelKeysBytes = readFileSync(canonicalModelKeysPath);

  const skillsUpdated: string[] = [];
  const launchersUpdated: string[] = [];
  const sharedUpdated: string[] = [];
  const skillWrites: PlannedFileWrite[] = [];
  const skillDeletes: Array<{ readonly relPath: string; readonly absPath: string }> = [];
  const skillPruneRoots: string[] = [];
  const launcherWrites: PlannedFileWrite[] = [];
  const sharedWrites: PlannedFileWrite[] = [];

  const canonicalSkillSet = new Set(canonicalSkills);
  for (const copyRel of SKILL_COPY_DIRS) {
    assertNoSymlinkAncestors(repoRoot, copyRel);
    const copyDir = join(repoRoot, copyRel);
    const copyExists = existsSync(copyDir);
    const existingFiles = copyExists ? listFilesRecursive(copyDir) : [];
    for (const relFile of canonicalSkills) {
      const srcBytes = canonicalSkillBytes.get(relFile)!;
      const dstRel = `${copyRel}/${relFile}`;
      assertNoSymlinkAncestors(repoRoot, dstRel);
      const dstPath = join(copyDir, relFile);
      const needsWrite = !existsSync(dstPath) || !srcBytes.equals(readFileSync(dstPath));
      if (needsWrite) {
        skillWrites.push({ relPath: dstRel, dstPath, bytes: srcBytes });
        skillsUpdated.push(dstRel);
      }
    }
    for (const existingRel of existingFiles) {
      if (!canonicalSkillSet.has(existingRel)) {
        const dstRel = `${copyRel}/${existingRel}`;
        const absPath = join(copyDir, existingRel);
        assertNotSymlink(absPath, dstRel);
        skillDeletes.push({ relPath: dstRel, absPath });
        skillsUpdated.push(dstRel);
      }
    }
    skillPruneRoots.push(copyDir);
  }

  // Include canonical launcher itself in executable-bit enforcement.
  for (const launcherRel of LAUNCHER_SCRIPTS) {
    assertNoSymlinkAncestors(repoRoot, launcherRel);
    const dstPath = join(repoRoot, launcherRel);
    const exists = existsSync(dstPath);
    const bytesMatch = exists && canonicalLauncherBytes.equals(readFileSync(dstPath));
    const isExec = exists && isFileExecutable(dstPath);
    if (!bytesMatch || !isExec) {
      launcherWrites.push({
        relPath: launcherRel,
        dstPath,
        bytes: canonicalLauncherBytes,
        mode: 0o755,
      });
      launchersUpdated.push(launcherRel);
    }
  }

  for (const copyRel of SHARED_MODEL_KEY_COPIES) {
    assertNoSymlinkAncestors(repoRoot, copyRel);
    const dstPath = join(repoRoot, copyRel);
    const needsWrite =
      !existsSync(dstPath) || !canonicalModelKeysBytes.equals(readFileSync(dstPath));
    if (needsWrite) {
      sharedWrites.push({ relPath: copyRel, dstPath, bytes: canonicalModelKeysBytes });
      sharedUpdated.push(copyRel);
    }
  }

  return {
    skillWrites,
    skillDeletes,
    skillPruneRoots,
    launcherWrites,
    sharedWrites,
    result: dryRun
      ? { skillsUpdated, launchersUpdated, sharedUpdated, dryRun: true }
      : { skillsUpdated, launchersUpdated, sharedUpdated },
  };
}

export function syncPluginAssets(
  repoRoot: string,
  options: { dryRun?: boolean } = {},
): PluginAssetSyncResult {
  const dryRun = options.dryRun ?? false;
  const plan = planPluginAssetSync(repoRoot, dryRun);
  if (dryRun) {
    return plan.result;
  }

  for (const copyDir of plan.skillPruneRoots) {
    mkdirSync(copyDir, { recursive: true });
  }
  for (const w of plan.skillWrites) {
    writeFileAtomically(w.dstPath, w.bytes);
  }
  for (const del of plan.skillDeletes) {
    rmSync(del.absPath);
  }
  for (const copyDir of plan.skillPruneRoots) {
    pruneEmptySubdirs(copyDir);
  }
  for (const w of plan.launcherWrites) {
    writeFileAtomically(w.dstPath, w.bytes, w.mode);
  }
  for (const w of plan.sharedWrites) {
    writeFileAtomically(w.dstPath, w.bytes);
  }

  return plan.result;
}

function updateLauncherScriptText(text: string, nextVersion: string, relPath: string): string {
  const nextTag = `v${nextVersion}`;
  let replaced = false;
  const updated = text.replace(
    /(tag="\$\{FIRECLICK_RELEASE_TAG:-)v[0-9]+\.[0-9]+\.[0-9]+(\}")/,
    (_m, prefix: string, suffix: string) => {
      replaced = true;
      return `${prefix}${nextTag}${suffix}`;
    },
  );
  if (!replaced) {
    throw new Error(`Could not find FIRECLICK_RELEASE_TAG default pin in ${relPath}`);
  }
  return updated;
}

export function verifyRepoVersionConsistency(
  repoRoot: string,
  expectedTag?: string,
): { version: string; tag: string } {
  const version = readWorkspaceCargoVersion(repoRoot);
  const tag = `v${version}`;

  if (expectedTag !== undefined) {
    const normExpected = expectedTag.trim();
    if (normExpected !== tag) {
      throw new Error(
        `Tag mismatch: git tag '${normExpected}' does not match Cargo.toml version '${version}' (expected '${tag}')`,
      );
    }
  }

  const cargoLockPath = join(repoRoot, "Cargo.lock");
  if (!existsSync(cargoLockPath)) {
    throw new Error("Missing workspace Cargo.lock");
  }
  const lockText = readFileSync(cargoLockPath, "utf8");
  for (const crateName of WORKSPACE_CRATE_NAMES) {
    const re = new RegExp(
      `\\[\\[package\\]\\]\\r?\\nname = "${crateName}"\\r?\\nversion = "([^"]+)"`,
    );
    const m = re.exec(lockText);
    if (!m?.[1]) {
      throw new Error(`Missing [[package]] '${crateName}' in Cargo.lock`);
    }
    if (m[1] !== version) {
      throw new Error(
        `Cargo.lock package '${crateName}' has version '${m[1]}', expected '${version}'`,
      );
    }
  }

  for (const relPath of VERSIONED_PLUGIN_JSONS) {
    const fullPath = join(repoRoot, relPath);
    if (!existsSync(fullPath)) {
      throw new Error(`Missing versioned plugin manifest: ${relPath}`);
    }
    assertNoSymlinkAncestors(repoRoot, relPath);
    const parsed = JSON.parse(readFileSync(fullPath, "utf8")) as { version?: string };
    if (parsed.version !== version) {
      throw new Error(
        `Manifest ${relPath} has version '${String(parsed.version)}', expected '${version}'`,
      );
    }
  }

  let canonicalLauncher: string | null = null;
  for (const relPath of LAUNCHER_SCRIPTS) {
    const fullPath = join(repoRoot, relPath);
    if (!existsSync(fullPath)) {
      throw new Error(`Missing launcher script: ${relPath}`);
    }
    assertNoSymlinkAncestors(repoRoot, relPath);
    if (!isFileExecutable(fullPath)) {
      throw new Error(`Launcher ${relPath} is not executable (expected 0755 permissions)`);
    }
    const content = readFileSync(fullPath, "utf8");
    const expectedLine = `tag="\${FIRECLICK_RELEASE_TAG:-${tag}}"`;
    if (!content.includes(expectedLine)) {
      throw new Error(`Launcher ${relPath} does not pin default tag '${tag}'`);
    }
    if (canonicalLauncher === null) {
      canonicalLauncher = content;
    } else if (content !== canonicalLauncher) {
      throw new Error(`Launcher drift detected between ${LAUNCHER_SCRIPTS[0]} and ${relPath}`);
    }
  }

  // Fail closed unconditionally on canonical skills/ and shared model-keys sources.
  verifySkillsSync(repoRoot);
  verifySharedModelKeysSync(repoRoot);

  return { version, tag };
}

export function syncRepoVersion(
  repoRoot: string,
  bumpOrVersion: string = "patch",
  options: { dryRun?: boolean; allowSame?: boolean; verifyCargoLocked?: boolean } = {},
): ReleaseSyncResult {
  const previousVersion = readWorkspaceCargoVersion(repoRoot);
  const { version, tag, bump } = resolveNextSemVer(
    previousVersion,
    bumpOrVersion,
    options.allowSame ?? false,
  );
  const dryRun = options.dryRun ?? false;
  const filesUpdated: string[] = [];

  const cargoTomlRel = "Cargo.toml";
  const nextCargoToml = updateCargoTomlText(
    readFileSync(join(repoRoot, cargoTomlRel), "utf8"),
    version,
  );
  filesUpdated.push(cargoTomlRel);

  const cargoLockRel = "Cargo.lock";
  const cargoLockFull = join(repoRoot, cargoLockRel);
  const nextCargoLock = existsSync(cargoLockFull)
    ? updateCargoLockText(readFileSync(cargoLockFull, "utf8"), version)
    : null;
  if (nextCargoLock !== null) {
    filesUpdated.push(cargoLockRel);
  }

  const nextPluginJsons = new Map<string, string>();
  for (const relPath of VERSIONED_PLUGIN_JSONS) {
    const updated = updatePluginJsonText(
      readFileSync(join(repoRoot, relPath), "utf8"),
      version,
      relPath,
    );
    nextPluginJsons.set(relPath, updated);
    filesUpdated.push(relPath);
  }

  const nextLaunchers = new Map<string, string>();
  for (const relPath of LAUNCHER_SCRIPTS) {
    const updated = updateLauncherScriptText(
      readFileSync(join(repoRoot, relPath), "utf8"),
      version,
      relPath,
    );
    nextLaunchers.set(relPath, updated);
    filesUpdated.push(relPath);
  }

  if (!dryRun) {
    writeFileSync(join(repoRoot, cargoTomlRel), nextCargoToml, "utf8");
    if (nextCargoLock !== null) {
      writeFileSync(cargoLockFull, nextCargoLock, "utf8");
    }
    for (const [relPath, content] of nextPluginJsons) {
      writeFileSync(join(repoRoot, relPath), content, "utf8");
    }
    for (const [relPath, content] of nextLaunchers) {
      const full = join(repoRoot, relPath);
      writeFileSync(full, content, "utf8");
      chmodSync(full, 0o755);
    }

    if (options.verifyCargoLocked ?? true) {
      const meta = spawnSync(
        "cargo",
        ["metadata", "--locked", "--format-version", "1", "--no-deps"],
        { cwd: repoRoot, encoding: "utf8" },
      );
      if (meta.status !== 0) {
        throw new Error(`cargo metadata --locked failed after version bump:\n${meta.stderr}`);
      }
    }

    verifyRepoVersionConsistency(repoRoot, tag);
  }

  return {
    previousVersion,
    version,
    tag,
    bump,
    dryRun,
    filesUpdated,
    committed: false,
    pushed: false,
  };
}

function runChecked(cmd: string, args: readonly string[], cwd: string): string {
  const res = spawnSync(cmd, args, { cwd, encoding: "utf8" });
  if (res.status !== 0) {
    throw new Error(`Command failed (${cmd} ${args.join(" ")}):\n${res.stderr || res.stdout}`);
  }
  return res.stdout.trim();
}

interface CliFlags {
  bumpSpec: string;
  dryRun: boolean;
  syncAssets: boolean;
  checkOnly: boolean;
  checkTag?: string;
  applyOnly: boolean;
  noVerify: boolean;
  noPush: boolean;
  skipLocalSync: boolean;
  asJson: boolean;
}

function parseCliArgs(argv: readonly string[]): CliFlags {
  let bumpSpec = "patch";
  let bumpSet = false;
  let dryRun = false;
  let syncAssets = false;
  let checkOnly = false;
  let checkTag: string | undefined;
  let applyOnly = false;
  let noVerify = false;
  let noPush = false;
  let skipLocalSync = false;
  let asJson = false;

  for (let i = 0; i < argv.length; i += 1) {
    const arg = argv[i]!;
    if (arg === "--dry-run" || arg === "-n") {
      dryRun = true;
    } else if (arg === "--sync") {
      syncAssets = true;
    } else if (arg === "--check") {
      checkOnly = true;
    } else if (arg === "--check-tag") {
      const val = argv[i + 1];
      if (!val) {
        throw new Error("--check-tag requires a tag argument (e.g. --check-tag v0.1.1)");
      }
      checkOnly = true;
      checkTag = val;
      i += 1;
    } else if (arg === "--apply-only") {
      applyOnly = true;
    } else if (arg === "--no-verify") {
      noVerify = true;
    } else if (arg === "--no-push") {
      noPush = true;
    } else if (arg === "--skip-local-sync") {
      skipLocalSync = true;
    } else if (arg === "--json") {
      asJson = true;
    } else if (arg === "--help" || arg === "-h") {
      console.log(
        [
          "Usage: node scripts/release.ts [patch|minor|major|<X.Y.Z>] [options]",
          "",
          "Defaults to `patch` when no bump argument is given.",
          "",
          "Options:",
          "  --dry-run        Preview version bump and touched files without writing",
          "  --sync           Sync canonical skills/, launcher script, and shared model-keys copies, then verify",
          "  --check          Verify Cargo.toml, Cargo.lock, plugin manifests, launchers, skills, and shared model-keys match",
          "  --check-tag TAG  Verify all versioned files match TAG (e.g. v0.1.1)",
          "  --apply-only     Write synchronized version updates without git commit/tag/push",
          "  --no-verify       Skip local clippy/test suite pre-flight before committing",
          "  --no-push         Commit and tag locally without pushing to origin",
          "  --skip-local-sync Skip rebuilding/installing local binary and syncing local harnesses",
          "  --json            Emit structured JSON output",
        ].join("\n"),
      );
      process.exit(0);
    } else if (arg.startsWith("-")) {
      throw new Error(`Unknown option '${arg}' (pass --help for usage)`);
    } else {
      if (bumpSet) {
        throw new Error(`Unexpected extra positional argument '${arg}'`);
      }
      bumpSpec = arg;
      bumpSet = true;
    }
  }

  return {
    bumpSpec,
    dryRun,
    syncAssets,
    checkOnly,
    checkTag,
    applyOnly,
    noVerify,
    noPush,
    skipLocalSync,
    asJson,
  };
}

function syncLocalChannels(repoRoot: string): void {
  runChecked("cargo", ["build", "--release", "--bin", "fireclick"], repoRoot);
  const binSrc = join(repoRoot, "target", "release", "fireclick");
  runChecked(binSrc, ["update", "--from-repo", repoRoot, "--force"], repoRoot);
}

function main(): void {
  const flags = parseCliArgs(process.argv.slice(2));
  const repoRoot = DEFAULT_REPO_ROOT;

  if (flags.syncAssets && (flags.checkOnly || flags.applyOnly)) {
    throw new Error(
      "Incompatible options: `--sync` cannot be combined with `--check`, `--check-tag`, or `--apply-only`",
    );
  }
  if (flags.checkOnly && (flags.dryRun || flags.applyOnly)) {
    throw new Error(
      "Incompatible options: `--check` / `--check-tag` cannot be combined with `--dry-run` or `--apply-only`",
    );
  }

  if (flags.syncAssets) {
    const synced = syncPluginAssets(repoRoot, { dryRun: flags.dryRun });
    if (flags.dryRun) {
      if (flags.asJson) {
        console.log(JSON.stringify({ ok: true, dryRun: true, ...synced }, null, 2));
      } else {
        console.log(
          `[dry-run] Would sync plugin assets (skills: ${String(synced.skillsUpdated.length)}, launchers: ${String(synced.launchersUpdated.length)}, shared: ${String(synced.sharedUpdated.length)}).`,
        );
      }
      return;
    }
    const checked = verifyRepoVersionConsistency(repoRoot, flags.checkTag);
    if (flags.asJson) {
      console.log(JSON.stringify({ ok: true, ...checked, ...synced }, null, 2));
    } else {
      console.log(
        `Synced plugin assets (skills: ${String(synced.skillsUpdated.length)}, launchers: ${String(synced.launchersUpdated.length)}, shared: ${String(synced.sharedUpdated.length)}) and verified consistency at ${checked.version} (${checked.tag}).`,
      );
    }
    return;
  }

  if (flags.checkOnly) {
    const checked = verifyRepoVersionConsistency(repoRoot, flags.checkTag);
    if (flags.asJson) {
      console.log(JSON.stringify({ ok: true, ...checked }, null, 2));
    } else {
      console.log(
        `Verified version consistency: ${checked.version} (${checked.tag}) across Cargo.toml, Cargo.lock, ${String(VERSIONED_PLUGIN_JSONS.length)} plugin manifests, ${String(LAUNCHER_SCRIPTS.length)} launchers, skills, and shared model-keys.`,
      );
    }
    return;
  }

  if (flags.dryRun || flags.applyOnly) {
    const res = syncRepoVersion(repoRoot, flags.bumpSpec, { dryRun: flags.dryRun });
    if (flags.asJson) {
      console.log(JSON.stringify(res, null, 2));
    } else if (flags.dryRun) {
      console.log(
        `[dry-run] Would bump ${res.previousVersion} -> ${res.version} (${res.tag}, ${res.bump}) across ${String(res.filesUpdated.length)} files.`,
      );
    } else {
      console.log(
        `Applied version bump ${res.previousVersion} -> ${res.version} (${res.tag}, ${res.bump}) across ${String(res.filesUpdated.length)} files.`,
      );
    }
    return;
  }

  // Full local release flow: require clean working tree on `master`, bump, verify, commit, tag, and push.
  const dirty = runChecked("git", ["status", "--porcelain"], repoRoot);
  if (dirty.length > 0) {
    throw new Error(
      `Refusing to cut a release with uncommitted changes:\n${dirty}\nCommit or stash changes first (or pass --dry-run).`,
    );
  }
  const branch = runChecked("git", ["rev-parse", "--abbrev-ref", "HEAD"], repoRoot);
  if (branch !== "master") {
    throw new Error(
      `Refusing to cut a release from branch '${branch}' (switch to 'master' first).`,
    );
  }

  const preview = syncRepoVersion(repoRoot, flags.bumpSpec, { dryRun: true });
  const existingTag = spawnSync(
    "git",
    ["rev-parse", "-q", "--verify", `refs/tags/${preview.tag}`],
    {
      cwd: repoRoot,
      encoding: "utf8",
    },
  );
  if (existingTag.status === 0) {
    throw new Error(`Git tag '${preview.tag}' already exists locally.`);
  }

  const synced = syncRepoVersion(repoRoot, flags.bumpSpec, { dryRun: false });

  if (!flags.noVerify) {
    runChecked(
      "cargo",
      ["clippy", "--workspace", "--all-targets", "--", "-D", "warnings"],
      repoRoot,
    );
    runChecked("cargo", ["test", "--workspace"], repoRoot);
    runChecked(
      "node",
      [
        "--test",
        "evals/self-test.ts",
        "evals/release-workflow.test.ts",
        "evals/pi-roam-plugin.test.ts",
        "evals/v015-guardrails-skills.test.ts",
      ],
      repoRoot,
    );
  }

  runChecked("git", ["add", ...synced.filesUpdated], repoRoot);
  runChecked("git", ["commit", "-m", `Release ${synced.tag}`], repoRoot);
  runChecked("git", ["tag", "-a", synced.tag, "-m", `Release ${synced.tag}`], repoRoot);

  let pushed = false;
  if (!flags.noPush) {
    runChecked("git", ["push", "origin", "master", `refs/tags/${synced.tag}`], repoRoot);
    pushed = true;
  }

  let localSynced = false;
  if (!flags.skipLocalSync && !flags.noPush) {
    syncLocalChannels(repoRoot);
    localSynced = true;
  }

  const finalResult: ReleaseSyncResult = {
    ...synced,
    committed: true,
    pushed,
    localSynced,
  };

  if (flags.asJson) {
    console.log(JSON.stringify(finalResult, null, 2));
  } else {
    console.log(
      `Released ${finalResult.tag} (${finalResult.previousVersion} -> ${finalResult.version}, ${finalResult.bump})${pushed ? " and pushed to origin (GitHub Actions Release -> refs/tags/published -> Cosmo auto-updates within 15m)." : " locally (--no-push)."}${localSynced ? " Local binary, harnesses, and MCP processes synced." : ""}`,
    );
  }
}

if (process.argv[1] && import.meta.url === pathToFileURL(resolve(process.argv[1])).href) {
  try {
    main();
  } catch (err) {
    const msg = err instanceof Error ? err.message : String(err);
    console.error(`release error: ${msg}`);
    process.exit(1);
  }
}
