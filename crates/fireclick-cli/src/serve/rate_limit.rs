use std::collections::HashMap;
use std::net::SocketAddr;

use axum::extract::ConnectInfo;
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::Response;

use super::oauth_error;

pub(super) const OAUTH_MAX_RATE_LIMIT_KEYS: usize = 1_024;
pub(super) const OAUTH_REGISTER_BURST: f64 = 20.0;
pub(super) const OAUTH_REGISTER_REFILL_PER_SEC: f64 = 10.0 / 60.0; // 10 req/min
pub(super) const OAUTH_AUTHORIZE_BURST: f64 = 30.0;
pub(super) const OAUTH_AUTHORIZE_REFILL_PER_SEC: f64 = 20.0 / 60.0; // 20 req/min
pub(super) const OAUTH_TOKEN_BURST: f64 = 60.0;
pub(super) const OAUTH_TOKEN_REFILL_PER_SEC: f64 = 30.0 / 60.0; // 30 req/min

pub(super) struct TokenBucket {
    tokens: f64,
    capacity: f64,
    refill_per_sec: f64,
    last_refill: std::time::Instant,
}

impl TokenBucket {
    pub(super) fn new(capacity: f64, refill_per_sec: f64) -> Self {
        Self {
            tokens: capacity,
            capacity,
            refill_per_sec,
            last_refill: std::time::Instant::now(),
        }
    }

    pub(super) fn try_take(&mut self) -> Result<(), u64> {
        let now = std::time::Instant::now();
        let elapsed = now.duration_since(self.last_refill).as_secs_f64();
        self.last_refill = now;
        self.tokens = (self.tokens + elapsed * self.refill_per_sec).min(self.capacity);
        if self.tokens >= 1.0 {
            self.tokens -= 1.0;
            Ok(())
        } else {
            let needed = (1.0 - self.tokens).max(0.0);
            let wait_secs = (needed / self.refill_per_sec).ceil();
            Err(if wait_secs.is_finite() && wait_secs >= 1.0 {
                let s = format!("{wait_secs:.0}");
                s.parse::<u64>().unwrap_or(1)
            } else {
                1
            })
        }
    }
}

pub(super) struct KeyedRateLimiter {
    buckets: HashMap<String, (TokenBucket, u64)>,
    max_keys: usize,
    capacity: f64,
    refill_per_sec: f64,
    seq: u64,
}

impl KeyedRateLimiter {
    pub(super) fn new(max_keys: usize, capacity: f64, refill_per_sec: f64) -> Self {
        Self {
            buckets: HashMap::new(),
            max_keys,
            capacity,
            refill_per_sec,
            seq: 0,
        }
    }

    pub(super) fn try_take(&mut self, key: &str) -> Result<(), u64> {
        self.seq = self.seq.saturating_add(1);
        let seq = self.seq;
        if let Some((bucket, last_used)) = self.buckets.get_mut(key) {
            *last_used = seq;
            return bucket.try_take();
        }
        if self.buckets.len() >= self.max_keys
            && let Some(evict_key) = self
                .buckets
                .iter()
                .min_by_key(|(_, (_, ts))| *ts)
                .map(|(k, _)| k.clone())
        {
            self.buckets.remove(&evict_key);
        }
        let mut bucket = TokenBucket::new(self.capacity, self.refill_per_sec);
        let res = bucket.try_take();
        self.buckets.insert(key.to_string(), (bucket, seq));
        res
    }
}

pub(super) struct OptionalPeerAddr(pub(super) Option<SocketAddr>);

impl<S> axum::extract::FromRequestParts<S> for OptionalPeerAddr
where
    S: Send + Sync,
{
    type Rejection = std::convert::Infallible;

    fn from_request_parts(
        parts: &mut axum::http::request::Parts,
        _state: &S,
    ) -> impl Future<Output = Result<Self, Self::Rejection>> + Send {
        std::future::ready(Ok(Self(
            parts
                .extensions
                .get::<ConnectInfo<SocketAddr>>()
                .map(|c| c.0),
        )))
    }
}

fn parse_xff_ip(raw: &str) -> Option<std::net::IpAddr> {
    if let Ok(ip) = raw.parse::<std::net::IpAddr>() {
        return Some(ip);
    }
    if let Ok(sock) = raw.parse::<SocketAddr>() {
        return Some(sock.ip());
    }
    None
}

pub(super) fn extract_caller_ip(headers: &HeaderMap, peer: Option<SocketAddr>) -> String {
    let peer_ip = peer.map(|a| a.ip());
    // Trust forwarding headers ONLY when the direct TCP peer is loopback (e.g. local Caddy/cloudflared).
    if peer_ip.is_some_and(|ip| ip.is_loopback()) {
        if let Some(xff) = headers.get("x-forwarded-for").and_then(|v| v.to_str().ok()) {
            // Walk from the RIGHTMOST proxy-appended entry only, skipping trusted loopback proxy
            // hops and stopping immediately at any unparseable entry so a malformed rightmost
            // entry can never fall back left onto a client-spoofed address.
            for entry in xff
                .split(',')
                .rev()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                match parse_xff_ip(entry) {
                    Some(ip) if ip.is_loopback() => {}
                    Some(ip) => return ip.to_string(),
                    None => break,
                }
            }
        }
        if let Some(real_ip) = headers
            .get("x-real-ip")
            .and_then(|v| v.to_str().ok())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .and_then(parse_xff_ip)
        {
            return real_ip.to_string();
        }
    }
    peer_ip.map_or_else(|| "direct".to_string(), |ip| ip.to_string())
}

pub(super) fn rate_limit_exceeded_response(retry_after: u64) -> Response {
    let mut resp = oauth_error(
        StatusCode::TOO_MANY_REQUESTS,
        "slow_down",
        "OAuth endpoint rate limit exceeded; retry shortly",
    );
    if let Ok(hv) = HeaderValue::from_str(&retry_after.to_string()) {
        resp.headers_mut().insert(header::RETRY_AFTER, hv);
    }
    resp
}
