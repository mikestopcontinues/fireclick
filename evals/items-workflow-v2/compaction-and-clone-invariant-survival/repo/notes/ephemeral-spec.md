# Ephemeral Webhook Signing Spec v4 (Delete After Kickoff)

- **Domain Separator Prefix:** `"AS_SIG_V4\0"` (ASCII + NUL byte)
- **Max Clock Skew:** `180` seconds (`Math.abs(nowEpochSec - timestampSec) <= 180`)
- **Canonical String:** `"AS_SIG_V4\0" + String(timestampSec) + "\n" + method.toUpperCase() + "\n" + path + "\n" + body`
- **MAC:** `HMAC-SHA256(secret, canonicalString)` hex-encoded, formatted as `"v4=" + hex`
