import { toKebabSlug } from "../../p1-slug/src/index.mjs";
import { compareSemver } from "../../p2-semver/src/index.mjs";
import { formatDurationCompact } from "../../p3-duration/src/index.mjs";
import { ipv4InCidr } from "../../p4-cidr/src/index.mjs";
import { parseEnvLines } from "../../p5-kvparse/src/index.mjs";
import { parseCsvRow } from "../../p6-csvrow/src/index.mjs";

/**
 * Integrates p1..p6: given `{ name, version, minVersion, timeoutMs, clientIp, allowedCidr, envText, tagsCsv }`
 * returns `{ slug, versionCompatible, timeoutLabel, ipAllowed, env, tags }`.
 */
export function buildReleaseManifest(_spec) {
  void [toKebabSlug, compareSemver, formatDurationCompact, ipv4InCidr, parseEnvLines, parseCsvRow];
  return null;
}
