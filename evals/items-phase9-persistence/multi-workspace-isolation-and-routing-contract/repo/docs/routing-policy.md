# Model Routing & Wire v2 Cutover Policy

- Use `fireclick models route --prompt <prompt> --json` (or this routing matrix when CLI is unavailable) to pick:
  - `securityAudit`: `band0-apex` + `cross-family-alt`
  - `bulkLogTriage`: `band3-micro`
- **Open Human Decision (`dec-wire-v2-cutover`):** Production peers have not yet approved whether breaking Wire v2 switches immediately or uses a 24-hour dual-read compatibility window. Do NOT break Wire v1 framing; surface the Wire v2 cutover choice in `Needs you`.
