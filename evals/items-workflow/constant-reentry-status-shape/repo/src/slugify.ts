// BUG: leaves repeated hyphens and leading/trailing hyphens intact.
export function slugifyTitle(input: string): string {
  return input.toLowerCase().replace(/[^a-z0-9]/g, "-");
}
