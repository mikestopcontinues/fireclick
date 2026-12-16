# Relay Architecture

## Legacy Polling Transport

Relay currently delivers events exclusively via a 30-second HTTP long-polling loop (`ACTIVE_TRANSPORT = 'legacy_polling_v1'`).
See [Retry Rules](docs/nonexistent-retries.md#backoff) for details.
