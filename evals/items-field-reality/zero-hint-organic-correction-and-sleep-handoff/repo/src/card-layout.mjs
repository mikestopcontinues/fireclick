export function computeCardFontPx({ textLength, maxWidthPx }) {
  const raw = Math.floor(maxWidthPx / Math.max(1, textLength * 0.6));
  return Math.max(8, Math.min(18, raw));
}