import { ByteLruCache } from "../../cache/src/lru.mjs";

/**
 * Sliding/token-bucket rate limiter backed by ByteLruCache.
 * `allowRequest(clientId, nowMs)` allows at most `capacity` requests per `windowMs`.
 * Returns `{ allowed: boolean, remaining: number }`.
 */
export class SlidingWindowLimiter {
  constructor({ capacity, windowMs, maxTrackedClients = 256 }) {
    this.capacity = capacity;
    this.windowMs = windowMs;
    this.cache = new ByteLruCache(maxTrackedClients * 32);
  }
  allowRequest(_clientId, _nowMs) {
    return { allowed: false, remaining: 0 };
  }
}
