#![cfg_attr(not(test), deny(clippy::expect_used, clippy::panic))]

pub mod decision;
pub mod embed;
pub mod extract;
pub mod http;
pub mod rerank;

pub use decision::*;
pub use embed::*;
pub use extract::*;
pub use fc_core::{DecisionAnswer, DecisionQuestion};
pub use http::{
    block_on_io, build_http_client, ensure_rustls_pq_provider, read_response_bytes_limited,
    read_response_text_limited, try_build_http_client,
};
pub use rerank::*;

#[derive(Debug, thiserror::Error)]
pub enum AiError {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("HTTP error: {0}")]
    Http(String),
    #[error("Candle error: {0}")]
    Candle(#[from] candle_core::Error),
    #[error("Tokenizer error: {0}")]
    Tokenizer(String),
    #[error("FoundationModels error: {0}")]
    FoundationModels(String),
    #[error("Subprocess error: {0}")]
    Subprocess(String),
    #[error("Invalid response: {0}")]
    InvalidResponse(String),
    #[error("Configuration error: {0}")]
    Config(String),
}

pub(crate) fn redact_url_secrets(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(pos) = rest.find("key=") {
        out.push_str(&rest[..pos + 4]);
        out.push_str("[REDACTED]");
        let after = &rest[pos + 4..];
        let end = after
            .find(['&', ' ', '"', '\'', '\n', '\r', ')'])
            .unwrap_or(after.len());
        rest = &after[end..];
    }
    out.push_str(rest);
    out
}

pub(crate) fn truncate_utf8(s: &str, max_bytes: usize) -> String {
    if s.len() <= max_bytes {
        return s.to_string();
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    s[..end].to_string()
}

pub const DEFAULT_FM_TIMEOUT_MS: u32 = 8_000;
const MIN_FM_TIMEOUT_MS: u32 = 250;
const MAX_FM_TIMEOUT_MS: u32 = 120_000;

static FM_CIRCUIT_TRIPPED: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

pub fn macos_fm_timeout_ms() -> u32 {
    std::env::var("FIRECLICK_FM_TIMEOUT_MS")
        .ok()
        .and_then(|raw| raw.trim().parse::<u32>().ok())
        .map_or(DEFAULT_FM_TIMEOUT_MS, |ms| {
            ms.clamp(MIN_FM_TIMEOUT_MS, MAX_FM_TIMEOUT_MS)
        })
}

pub fn macos_fm_circuit_tripped() -> bool {
    FM_CIRCUIT_TRIPPED.load(std::sync::atomic::Ordering::Acquire)
}

pub fn macos_fm_is_timeout_error(err: &str) -> bool {
    let lower = err.to_ascii_lowercase();
    lower.contains("timed out")
        || lower.contains("circuit breaker tripped")
        || lower.contains("error code -5")
}

#[cfg(has_macos_fm)]
unsafe extern "C" {
    fn fc_fm_is_available() -> i32;
    fn fc_fm_respond(
        instructions: *const std::ffi::c_char,
        prompt: *const std::ffi::c_char,
        out_buf: *mut std::ffi::c_char,
        out_cap: usize,
        timeout_ms: i32,
    ) -> i32;
}

pub fn macos_fm_available() -> bool {
    #[cfg(has_macos_fm)]
    {
        if macos_fm_circuit_tripped() {
            return false;
        }
        // SAFETY: C-ABI query takes no pointers and has no preconditions.
        unsafe { fc_fm_is_available() == 1 }
    }
    #[cfg(not(has_macos_fm))]
    {
        false
    }
}

#[cfg(has_macos_fm)]
static FM_CALL_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

pub fn macos_fm_complete_with_timeout(
    instructions: &str,
    prompt: &str,
    timeout_ms: u32,
) -> Result<String, String> {
    if macos_fm_circuit_tripped() {
        return Err("FoundationModels circuit breaker tripped after prior timeout".to_string());
    }
    #[cfg(has_macos_fm)]
    {
        let _guard = FM_CALL_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if macos_fm_circuit_tripped() {
            return Err("FoundationModels circuit breaker tripped after prior timeout".to_string());
        }
        let clamped_ms = timeout_ms.clamp(MIN_FM_TIMEOUT_MS, MAX_FM_TIMEOUT_MS);
        let c_timeout = i32::try_from(clamped_ms).unwrap_or(8_000);
        let c_inst = std::ffi::CString::new(instructions).map_err(|e| e.to_string())?;
        let c_prompt = std::ffi::CString::new(prompt).map_err(|e| e.to_string())?;
        let mut buf = vec![0u8; 65_536];
        // SAFETY: Valid NUL-terminated CStrings and a writable 64 KiB output buffer are passed.
        let n = unsafe {
            fc_fm_respond(
                c_inst.as_ptr(),
                c_prompt.as_ptr(),
                buf.as_mut_ptr().cast::<std::ffi::c_char>(),
                buf.len(),
                c_timeout,
            )
        };
        if n == -5 {
            FM_CIRCUIT_TRIPPED.store(true, std::sync::atomic::Ordering::Release);
            return Err(format!(
                "FoundationModels timed out after {clamped_ms}ms (error code -5)"
            ));
        }
        if n < 0 {
            return Err(format!("FoundationModels error code {n}"));
        }
        let len = usize::try_from(n).unwrap_or(0);
        String::from_utf8(buf[..len].to_vec()).map_err(|e| e.to_string())
    }
    #[cfg(not(has_macos_fm))]
    {
        let _ = (instructions, prompt, timeout_ms);
        Err("macOS FoundationModels not compiled on this target".to_string())
    }
}

pub fn macos_fm_complete(instructions: &str, prompt: &str) -> Result<String, String> {
    macos_fm_complete_with_timeout(instructions, prompt, macos_fm_timeout_ms())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fm_timeout_error_classification_matches_timeout_and_breaker_messages() {
        assert!(macos_fm_is_timeout_error(
            "FoundationModels timed out after 8000ms (error code -5)"
        ));
        assert!(macos_fm_is_timeout_error(
            "FoundationModels circuit breaker tripped after prior timeout"
        ));
        assert!(!macos_fm_is_timeout_error("FoundationModels error code -3"));
    }

    #[test]
    fn probes_macos_foundation_models() {
        if macos_fm_available() {
            match macos_fm_complete(
                "Reply with only the requested token.",
                "Output the exact word PONG.",
            ) {
                Ok(text) => {
                    assert!(text.to_uppercase().contains("PONG"), "got: {text}");
                }
                Err(err) if macos_fm_is_timeout_error(&err) => {
                    eprintln!(
                        "[WARN] macOS FoundationModels host daemon timed out ({err}); circuit breaker tripped={}",
                        macos_fm_circuit_tripped()
                    );
                    assert!(macos_fm_circuit_tripped());
                }
                Err(err) => panic!("unexpected FoundationModels failure: {err}"),
            }
        }
    }
}
