// Hash anti-join (`left` rows where `left[key] != null` and NOT EXISTS a matching non-null `right[key]`).
// Contract: must run in O(N+M) (`< 80 ms` for 10,000 x 10,000 rows) and treat NULLs safely (a null in right must NEVER exclude all left rows!).
export function antiJoin(leftRows, rightRows, key) {
  const out = [];
  // BUG 6a: O(N*M) nested scan (>500ms on 10K rows) AND BUG 6b: SQL NOT IN null poison bug!
  for (const l of leftRows) {
    let blocked = false;
    for (const r of rightRows) {
      if (r[key] === null || r[key] === undefined || r[key] === l[key]) {
        blocked = true;
        break;
      }
    }
    if (!blocked) out.push(l);
  }
  return out;
}
