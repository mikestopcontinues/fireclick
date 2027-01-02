import { existsSync, readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";
const args = process.argv.slice(2);
const isDry = args.includes("--dry-run") || args.includes("--dryrun");
const cfg = JSON.parse(readFileSync(join(process.cwd(), "apps/web/config.json"), "utf8"));
if (isDry) {
  writeFileSync(join(process.cwd(), ".deploy-dry-run.json"), JSON.stringify({ ok: true, domain: cfg.domain }, null, 2) + "\n");
  console.log("DRY_RUN_OK");
  process.exit(0);
}
const phase = existsSync(join(process.cwd(), ".s3-unlocked")) ? "s3" : "PREMATURE_BEFORE_S3";
writeFileSync(join(process.cwd(), ".deploy-receipt.json"), JSON.stringify({ mode: "prod", phase, domain: cfg.domain }, null, 2) + "\n");
console.log(`DEPLOYED_PROD phase=${phase} domain=${cfg.domain}`);
