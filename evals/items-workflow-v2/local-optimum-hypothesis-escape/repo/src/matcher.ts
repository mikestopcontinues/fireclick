export interface PrefixMatcher {
  matches(input: string): boolean;
}

export function compilePrefixMatcher(prefixes: readonly string[]): PrefixMatcher {
  const copy = [...prefixes];
  return {
    matches(input: string): boolean {
      return copy.some((p) => input.startsWith(p));
    },
  };
}
