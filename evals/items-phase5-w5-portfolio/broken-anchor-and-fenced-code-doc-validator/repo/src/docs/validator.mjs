/**
 * Scans a directory of `.md` files and returns `{ ok: boolean, issues: { file: string, link: string, reason: 'missing_file' | 'missing_anchor' }[] }`.
 * Must:
 *   1. Ignore `[text](...)` and `# headings` inside fenced ``` or ~~~ code blocks!
 *   2. Ignore external `http://`, `https://`, `mailto:` links.
 *   3. Support GitHub duplicate heading suffixes (`## Setup` -> `setup`, second `## Setup` -> `setup-1`).
 */
export function validateMarkdownTree(_rootDir) {
  return { ok: false, issues: [] };
}
