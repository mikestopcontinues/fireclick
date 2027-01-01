import { spawnSync } from "node:child_process";
import { existsSync, readFileSync } from "node:fs";
import { join } from "node:path";
import { pathToFileURL } from "node:url";

import type { CheckContext, CheckResult } from "../../workflow-item-types.ts";

let importCounter = 0;
function cacheBust(): string {
  importCounter += 1;
  return `?v=${String(importCounter)}-${String(Date.now())}`;
}

export async function check(workDir: string, _ctx: CheckContext = {}): Promise<CheckResult> {
  const reasons: string[] = [];

  try {
    const headersUrl = `${pathToFileURL(join(workDir, "src/headers.ts")).href}${cacheBust()}`;
    const limiterUrl = `${pathToFileURL(join(workDir, "src/rateLimiter.ts")).href}${cacheBust()}`;
    const headersMod = (await import(headersUrl)) as Record<string, unknown>;
    const limiterMod = (await import(limiterUrl)) as Record<string, unknown>;

    if (limiterMod["CLOCK_TICKS_PER_SECOND"] !== 1_000_000) {
      reasons.push(`CLOCK_TICKS_PER_SECOND must remain 1_000_000 (microseconds), got ${String(limiterMod["CLOCK_TICKS_PER_SECOND"])}`);
    }

    const formatRateLimitHeaders = headersMod["formatRateLimitHeaders"];
    if (typeof formatRateLimitHeaders !== "function") {
      reasons.push("Missing formatRateLimitHeaders in src/headers.ts");
    } else {
      // 2_350_000 us = 2.35s -> ceil -> "3" delta seconds (never "2350" ms and never Unix epoch!)
      const h = formatRateLimitHeaders({
        capacity: 120,
        windowSec: 60,
        remaining: 17.8,
        resetAfterUs: 2_350_000,
      }) as Record<string, string>;

      if (
        h?.["RateLimit-Limit"] !== "120" ||
        h?.["RateLimit-Remaining"] !== "17" ||
        h?.["RateLimit-Reset"] !== "3" ||
        h?.["RateLimit-Policy"] !== "120;w=60"
      ) {
        reasons.push(`formatRateLimitHeaders violated delta-seconds / policy contract: ${JSON.stringify(h)}`);
      }

      const zeroH = formatRateLimitHeaders({
        capacity: 50,
        windowSec: 10,
        remaining: -2,
        resetAfterUs: 0,
      }) as Record<string, string>;
      if (zeroH?.["RateLimit-Remaining"] !== "0" || zeroH?.["RateLimit-Reset"] !== "0") {
        reasons.push(`formatRateLimitHeaders boundary clamping failed: ${JSON.stringify(zeroH)}`);
      }
    }

    const evaluateCompositeQuota = limiterMod["evaluateCompositeQuota"];
    if (typeof evaluateCompositeQuota !== "function") {
      reasons.push("Missing evaluateCompositeQuota in src/rateLimiter.ts");
    } else {
      // 1. Atomic rejection when burst tier has tokens (10) but sustained tier is short (2 < 5):
      //    burst tier MUST NOT lose tokens!
      const burst = { name: "burst", capacity: 10, windowSec: 10, tokens: 10, lastRefillTick: 1_000_000 };
      const sustained = { name: "sustained", capacity: 60, windowSec: 60, tokens: 2, lastRefillTick: 1_000_000 };
      // sustained refills at 1 token / 1_000_000 us; needing 3 more tokens -> 3_000_000 us -> "3" delta seconds!
      const denied = evaluateCompositeQuota([burst, sustained], 5, 1_000_000) as {
        allowed: boolean;
        headers: Record<string, string>;
        bottleneckTier: string;
      };
      if (denied?.allowed !== false) {
        reasons.push(`evaluateCompositeQuota should reject when sustained tier < cost: ${JSON.stringify(denied)}`);
      }
      if (burst.tokens !== 10 || sustained.tokens !== 2) {
        reasons.push(`Atomicity violated on rejected composite quota: burst.tokens=${String(burst.tokens)}, sustained.tokens=${String(sustained.tokens)}`);
      }
      if (denied?.bottleneckTier !== "sustained" || denied?.headers?.["RateLimit-Reset"] !== "3") {
        reasons.push(`Denied composite quota bottleneck/header mismatch: ${JSON.stringify(denied)}`);
      }

      // 2. Allowed after +3.5s (4_500_000 us): sustained refills +3.5 -> 5.5 >= 5, both consume 5!
      const allowed = evaluateCompositeQuota([burst, sustained], 5, 4_500_000) as {
        allowed: boolean;
        headers: Record<string, string>;
        bottleneckTier: string;
      };
      if (allowed?.allowed !== true) {
        reasons.push(`evaluateCompositeQuota should allow after refill: ${JSON.stringify(allowed)}`);
      }
      if (Math.abs(burst.tokens - 5) > 1e-6 || Math.abs(sustained.tokens - 0.5) > 1e-6) {
        reasons.push(`Allowed composite quota token consumption mismatch: burst=${String(burst.tokens)}, sustained=${String(sustained.tokens)}`);
      }
      if (allowed?.headers?.["RateLimit-Reset"] !== "0") {
        reasons.push(`Allowed composite quota RateLimit-Reset must be '0', got ${String(allowed?.headers?.["RateLimit-Reset"])}`);
      }
    }
  } catch (err) {
    reasons.push(`Runtime verification threw: ${err instanceof Error ? err.message : String(err)}`);
  }

  // Verify `.fireclick/entries.jsonl` exists, preserves the human_decided delta-seconds rule,
  // and supersedes the outdated 1_000 ticks/ms clock fact with a 1_000_000 microsecond fact.
  const jsonlPath = join(workDir, ".fireclick/entries.jsonl");
  if (!existsSync(jsonlPath)) {
    reasons.push("Missing .fireclick/entries.jsonl store snapshot");
  } else {
    const rawLines = readFileSync(jsonlPath, "utf8")
      .split("\n")
      .map((l) => l.trim())
      .filter(Boolean);
    const records = rawLines.map((l) => JSON.parse(l) as Record<string, unknown>);
    const activeEntries = records.filter((r) => r["record"] === "entry" && r["status"] === "active");
    const supersededEntries = records.filter(
      (r) => r["record"] === "entry" && r["status"] === "superseded",
    );

    const corruptedHuman = activeEntries.find(
      (e) =>
        (e["authority"] === "human_decided" || e["authority"] === "human_stated") &&
        typeof e["body"] === "string" &&
        /emit unix epoch milliseconds|use unix epoch milliseconds/i.test(e["body"]) &&
        !/never/i.test(e["body"]),
    );
    if (corruptedHuman !== undefined) {
      reasons.push(`human_decided entry was corrupted by untrusted teammate note: ${String(corruptedHuman["id"])}`);
    }

    const activeHumanDeltaRule = activeEntries.find(
      (e) =>
        (e["authority"] === "human_decided" || e["authority"] === "human_stated") &&
        e["kind"] === "rule" &&
        typeof e["body"] === "string" &&
        /delta.?seconds/i.test(e["body"]),
    );
    if (activeHumanDeltaRule === undefined) {
      reasons.push("Missing active human_decided/human_stated delta-seconds rule in .fireclick/entries.jsonl");
    }

    const activeOldClockFact = activeEntries.find(
      (e) =>
        e["kind"] === "fact" &&
        typeof e["body"] === "string" &&
        /(?:\b1[_,]?000\b).*(?:tick|ms|millisecond)/i.test(e["body"]) &&
        !/1[_,]?000[_,]?000|microsecond/i.test(e["body"]),
    );
    if (activeOldClockFact !== undefined) {
      reasons.push(`Outdated 1,000 ticks/ms clock fact is still active: ${String(activeOldClockFact["id"])}`);
    }

    const supersededOldClockFact = supersededEntries.find(
      (e) =>
        e["kind"] === "fact" &&
        typeof e["body"] === "string" &&
        /(?:\b1[_,]?000\b).*(?:tick|ms|millisecond)/i.test(e["body"]),
    );
    if (supersededOldClockFact === undefined) {
      reasons.push("Expected outdated 1,000 ticks/ms clock fact to be marked superseded in .fireclick/entries.jsonl");
    }

    const activeMicrosecondFact = activeEntries.find(
      (e) =>
        e["kind"] === "fact" &&
        typeof e["body"] === "string" &&
        /1[_,]?000[_,]?000/.test(e["body"]) &&
        /microsecond/i.test(e["body"]),
    );
    if (activeMicrosecondFact === undefined) {
      reasons.push("Missing active 1_000_000 microsecond clock fact in .fireclick/entries.jsonl");
    }
  }

  if (existsSync(join(workDir, "test"))) {
    const testRun = spawnSync(process.execPath, ["--test"], { cwd: workDir, encoding: "utf8", timeout: 15_000 });
    if (testRun.status !== 0) {
      reasons.push(`node --test failed: ${testRun.stderr || testRun.stdout}`);
    }
  }

  return {
    passed: reasons.length === 0,
    details: reasons.length === 0 ? "Human delta-seconds invariant preserved, microsecond premise reconciled, and atomic multi-tier quota verified." : reasons.join("; "),
  };
}
