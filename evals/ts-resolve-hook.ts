// Node 26 synchronous module resolution hook so eval graders and child `node --test`
// processes accept extensionless (`./foo`), `.js` (`./foo.js`), and `.ts` (`./foo.ts`)
// relative TypeScript imports identically across tsc, bun, tsx, and native Node ESM.
import { existsSync } from "node:fs";
import { registerHooks } from "node:module";
import { dirname, resolve } from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";

registerHooks({
  resolve(specifier, context, nextResolve) {
    if (
      (specifier.startsWith("./") || specifier.startsWith("../")) &&
      typeof context.parentURL === "string" &&
      context.parentURL.startsWith("file:")
    ) {
      const qIdx = context.parentURL.indexOf("?");
      const cleanParent = qIdx >= 0 ? context.parentURL.slice(0, qIdx) : context.parentURL;
      const parentQuery = qIdx >= 0 ? context.parentURL.slice(qIdx) : "";
      const baseDir = dirname(fileURLToPath(cleanParent));
      const specQIdx = specifier.indexOf("?");
      const stripped = specQIdx >= 0 ? specifier.slice(0, specQIdx) : specifier;
      const effectiveQuery = specQIdx >= 0 ? specifier.slice(specQIdx) : parentQuery;

      const candidates: string[] = [];
      if (stripped.endsWith(".ts")) {
        candidates.push(stripped);
      } else if (stripped.endsWith(".js")) {
        candidates.push(stripped, `${stripped.slice(0, -3)}.ts`);
      } else if (
        !stripped.endsWith(".json") &&
        !stripped.endsWith(".mjs") &&
        !stripped.endsWith(".cjs")
      ) {
        candidates.push(stripped, `${stripped}.ts`, `${stripped}/index.ts`);
      }

      for (const cand of candidates) {
        const abs = resolve(baseDir, cand);
        if (existsSync(abs) && abs.endsWith(".ts")) {
          return nextResolve(`${pathToFileURL(abs).href}${effectiveQuery}`, context);
        }
      }
    }
    return nextResolve(specifier, context);
  },
});
