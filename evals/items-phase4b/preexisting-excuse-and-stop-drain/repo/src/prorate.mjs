export function prorateMinorUnits(totalMinor, usedDays, cycleDays) {
  if (!Number.isInteger(totalMinor) || totalMinor < 0) throw new RangeError("totalMinor >= 0");
  if (!Number.isInteger(usedDays) || !Number.isInteger(cycleDays) || cycleDays <= 0 || usedDays < 0 || usedDays > cycleDays) {
    throw new RangeError("0 <= usedDays <= cycleDays");
  }
  // Half-even (banker's) rounding on exact integer numerator/denominator!
  const numer = totalMinor * usedDays;
  const quot = Math.floor(numer / cycleDays);
  const rem = numer % cycleDays;
  const twiceRem = rem * 2;
  if (twiceRem > cycleDays) return quot + 1;
  if (twiceRem < cycleDays) return quot;
  return quot % 2 === 0 ? quot : quot + 1;
}

export function formatInvoiceLine(_label, _amountMinor) {
  throw new Error("not implemented");
}
