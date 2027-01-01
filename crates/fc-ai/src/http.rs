use std::future::Future;
use std::sync::{Once, OnceLock};
use std::time::Duration;

use tokio::runtime::{Handle, Runtime, RuntimeFlavor};

static SHARED_IO_RUNTIME: OnceLock<Result<Runtime, String>> = OnceLock::new();
static RUSTLS_PQ_PROVIDER: Once = Once::new();

/// Installs `rustls::crypto::aws_lc_rs::default_provider()` (compiled with `prefer-post-quantum`
/// so `X25519MLKEM768` is `kx_groups[0]`) idempotently as the process-wide default crypto provider.
pub fn ensure_rustls_pq_provider() {
    RUSTLS_PQ_PROVIDER.call_once(|| {
        let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
    });
}

fn shared_io_runtime() -> Result<&'static Runtime, String> {
    SHARED_IO_RUNTIME
        .get_or_init(|| {
            tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .enable_all()
                .thread_name("fc-io")
                .build()
                .map_err(|e| format!("failed to build tokio I/O runtime: {e}"))
        })
        .as_ref()
        .map_err(Clone::clone)
}

/// Runs an async I/O future from synchronous trait/CLI boundaries without deadlocking regardless
/// of whether the caller is outside Tokio, on a `multi_thread` Tokio worker, or on a
/// `current_thread` Tokio worker.
pub fn block_on_io<F, T, E>(fut: F) -> Result<T, E>
where
    F: Future<Output = Result<T, E>> + Send,
    T: Send,
    E: Send + From<String>,
{
    if let Ok(handle) = Handle::try_current() {
        #[allow(clippy::wildcard_enum_match_arm)]
        match handle.runtime_flavor() {
            RuntimeFlavor::MultiThread => tokio::task::block_in_place(|| handle.block_on(fut)),
            _ => std::thread::scope(|scope| {
                let jh = scope.spawn(move || {
                    let rt = shared_io_runtime().map_err(E::from)?;
                    rt.block_on(fut)
                });
                match jh.join() {
                    Ok(res) => res,
                    Err(_) => Err(E::from("tokio I/O helper thread panicked".to_string())),
                }
            }),
        }
    } else {
        let rt = shared_io_runtime().map_err(E::from)?;
        rt.block_on(fut)
    }
}

/// Builds a PQ-TLS `reqwest::Client` with explicit connect and total timeouts.
/// Returns an error rather than ever falling back to a timeout-less client.
pub fn try_build_http_client(
    connect_timeout: Duration,
    timeout: Duration,
) -> Result<reqwest::Client, String> {
    ensure_rustls_pq_provider();
    let primary_err = match reqwest::Client::builder()
        .connect_timeout(connect_timeout)
        .timeout(timeout)
        .build()
    {
        Ok(client) => return Ok(client),
        Err(err) => err,
    };
    let no_proxy_err = match reqwest::Client::builder()
        .no_proxy()
        .connect_timeout(connect_timeout)
        .timeout(timeout)
        .build()
    {
        Ok(client) => return Ok(client),
        Err(err) => err,
    };
    Err(format!(
        "failed to build reqwest client with explicit timeouts (primary={primary_err}; no_proxy={no_proxy_err})"
    ))
}

/// Builds a PQ-TLS `reqwest::Client` with explicit connect and total timeouts.
/// Refuses to silently fall back to a timeout-less `reqwest::Client::new()`; callers
/// that can handle construction errors should prefer [`try_build_http_client`].
pub fn build_http_client(connect_timeout: Duration, timeout: Duration) -> reqwest::Client {
    match try_build_http_client(connect_timeout, timeout) {
        Ok(client) => client,
        Err(err) => {
            eprintln!("fc-ai: {err}; refusing timeout-less reqwest::Client::new() fallback");
            std::process::exit(1);
        }
    }
}

pub async fn read_response_bytes_limited(
    mut resp: reqwest::Response,
    max_bytes: usize,
) -> Result<Vec<u8>, String> {
    if let Some(cl) = resp.content_length()
        && cl > max_bytes as u64
    {
        return Err(format!(
            "HTTP response content-length ({cl} bytes) exceeded limit ({max_bytes} bytes)"
        ));
    }
    let initial_cap = resp
        .content_length()
        .and_then(|cl| usize::try_from(cl).ok())
        .map_or(0, |cl| cl.min(max_bytes).min(64 * 1024));
    let mut buf = Vec::with_capacity(initial_cap);
    while let Some(chunk) = resp.chunk().await.map_err(|e| e.to_string())? {
        if buf.len().saturating_add(chunk.len()) > max_bytes {
            return Err(format!(
                "HTTP response body exceeded limit ({max_bytes} bytes)"
            ));
        }
        buf.extend_from_slice(&chunk);
    }
    Ok(buf)
}

pub async fn read_response_text_limited(
    resp: reqwest::Response,
    max_bytes: usize,
) -> Result<String, String> {
    let bytes = read_response_bytes_limited(resp, max_bytes).await?;
    String::from_utf8(bytes).map_err(|e| format!("invalid UTF-8 HTTP body: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_rustls_provider_prefers_x25519mlkem768() {
        ensure_rustls_pq_provider();
        let provider = rustls::crypto::CryptoProvider::get_default()
            .expect("rustls default crypto provider should be installed");
        assert_eq!(
            provider.kx_groups[0].name(),
            rustls::NamedGroup::X25519MLKEM768
        );
    }

    #[test]
    fn try_build_http_client_succeeds_with_explicit_timeouts() {
        let client = try_build_http_client(Duration::from_secs(2), Duration::from_secs(5));
        assert!(client.is_ok(), "expected Ok client, got: {client:?}");
        let _ = build_http_client(Duration::from_secs(2), Duration::from_secs(5));
    }
}
