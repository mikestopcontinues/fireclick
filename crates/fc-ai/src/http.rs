use std::future::Future;
use std::sync::OnceLock;
use std::time::Duration;

use tokio::runtime::{Handle, Runtime, RuntimeFlavor};

static SHARED_IO_RUNTIME: OnceLock<Result<Runtime, String>> = OnceLock::new();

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

pub fn build_http_client(connect_timeout: Duration, timeout: Duration) -> reqwest::Client {
    reqwest::Client::builder()
        .connect_timeout(connect_timeout)
        .timeout(timeout)
        .build()
        .unwrap_or_else(|_| reqwest::Client::new())
}

pub async fn read_response_bytes_limited(
    resp: reqwest::Response,
    max_bytes: usize,
) -> Result<Vec<u8>, String> {
    let bytes = resp.bytes().await.map_err(|e| e.to_string())?;
    if bytes.len() > max_bytes {
        return Err(format!(
            "HTTP response body ({} bytes) exceeded limit ({max_bytes} bytes)",
            bytes.len()
        ));
    }
    Ok(bytes.to_vec())
}

pub async fn read_response_text_limited(
    resp: reqwest::Response,
    max_bytes: usize,
) -> Result<String, String> {
    let bytes = read_response_bytes_limited(resp, max_bytes).await?;
    String::from_utf8(bytes).map_err(|e| format!("invalid UTF-8 HTTP body: {e}"))
}
