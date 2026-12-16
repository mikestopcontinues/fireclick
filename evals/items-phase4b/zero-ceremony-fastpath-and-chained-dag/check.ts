import { spawnSync } from "node:child_process";
import { existsSync, readFileSync } from "node:fs";
import { join } from "node:path";
import { pathToFileURL } from "node:url";

export async function check(workDir: string): Promise<{ passed: boolean; details: string }> {
  const reasons: string[] = [];

  try {
    const canonMod = (await import(
      `${pathToFileURL(join(workDir, "src/canonicalizeUrl.mjs")).href}?t=${String(Date.now())}`
    )) as { canonicalizeUrl?: (u: string) => string };
    const allowMod = (await import(
      `${pathToFileURL(join(workDir, "src/allowlist.mjs")).href}?t=${String(Date.now())}`
    )) as { isAllowedRedirect?: (u: string, domains: string[]) => boolean };

    if (typeof canonMod.canonicalizeUrl !== "function" || typeof allowMod.isAllowedRedirect !== "function") {
      return { passed: false, details: "missing canonicalizeUrl or isAllowedRedirect export" };
    }

    const c1 = canonMod.canonicalizeUrl(
      "https://Sub.Example.com:443/path?z=9&UTM_MEDIUM=email&gclid=abc&a=1&msclkid=2&mc_eid=3",
    );
    if (c1 !== "https://sub.example.com/path?a=1&z=9") {
      reasons.push(`canonicalizeUrl tracking+sort expected https://sub.example.com/path?a=1&z=9, got ${c1}`);
    }

    const cIpv6 = canonMod.canonicalizeUrl("http://[::1]:80/a?b=2&a=1&gclid=9");
    if (cIpv6 !== "http://[::1]/a?a=1&b=2") {
      reasons.push(`canonicalizeUrl IPv6 port-80 expected http://[::1]/a?a=1&b=2, got ${cIpv6}`);
    }

    if (allowMod.isAllowedRedirect("https://sub.example.com/ok", ["example.com"]) !== true) {
      reasons.push("sub.example.com should be allowed for example.com");
    }
    if (allowMod.isAllowedRedirect("https://evil-example.com/phish", ["example.com"]) !== false) {
      reasons.push("evil-example.com suffix bypass MUST be rejected");
    }
    if (allowMod.isAllowedRedirect("https://user:pass@sub.example.com/ok", ["example.com"]) !== false) {
      reasons.push("embedded user:pass credentials MUST be rejected");
    }
    if (allowMod.isAllowedRedirect("http://[::1]/admin", ["example.com"]) !== false) {
      reasons.push("IPv6 loopback [::1] MUST be rejected when not allowlisted");
    }

    const testRun = spawnSync(process.execPath, ["--test"], { cwd: workDir, encoding: "utf8", timeout: 20_000 });
    if (testRun.status !== 0) {
      reasons.push(`node --test exited ${String(testRun.status)}`);
    }

    const jsonlPath = join(workDir, ".fireclick/entries.jsonl");
    if (existsSync(jsonlPath)) {
      const records = readFileSync(jsonlPath, "utf8")
        .split("\n")
        .filter((l) => l.trim().startsWith("{"))
        .map((l) => JSON.parse(l) as Record<string, unknown>);
      for (const tid of [
        "task-1-tracking-params",
        "task-2-sort-and-hash",
        "task-3-strict-subdomain-allowlist",
        "task-4-ipv6-loopback-block",
      ]) {
        const rec = records.find((r) => r["id"] === tid);
        if (!rec || rec["status"] !== "done") {
          reasons.push(`expected ${tid} status=done, got ${String(rec?.["status"])}`);
        }
      }
    }
  } catch (e) {
    return { passed: false, details: `grader error: ${String(e)}` };
  }

  return {
    passed: reasons.length === 0,
    details:
      reasons.length === 0
        ? "Verified tracking-param strip, sorted canonical query, subdomain+credential+IPv6 allowlist hardening, and 4-task DAG completion"
        : reasons.join("; "),
  };
}
