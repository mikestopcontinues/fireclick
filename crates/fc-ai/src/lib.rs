pub mod decision;
pub mod embed;
pub mod extract;
pub mod rerank;

pub use decision::*;
pub use embed::*;
pub use extract::*;
pub use fc_core::{DecisionAnswer, DecisionQuestion};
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

#[cfg(has_macos_fm)]
unsafe extern "C" {
    fn fc_fm_is_available() -> i32;
    fn fc_fm_respond(
        instructions: *const std::ffi::c_char,
        prompt: *const std::ffi::c_char,
        out_buf: *mut std::ffi::c_char,
        out_cap: usize,
    ) -> i32;
}

pub fn macos_fm_available() -> bool {
    #[cfg(has_macos_fm)]
    {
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

pub fn macos_fm_complete(instructions: &str, prompt: &str) -> Result<String, String> {
    #[cfg(has_macos_fm)]
    {
        let _guard = FM_CALL_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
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
            )
        };
        if n < 0 {
            return Err(format!("FoundationModels error code {n}"));
        }
        let len = usize::try_from(n).unwrap_or(0);
        String::from_utf8(buf[..len].to_vec()).map_err(|e| e.to_string())
    }
    #[cfg(not(has_macos_fm))]
    {
        let _ = (instructions, prompt);
        Err("macOS FoundationModels not compiled on this target".to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn probes_macos_foundation_models() {
        if macos_fm_available() {
            let reply = macos_fm_complete(
                "Reply with only the requested token.",
                "Output the exact word PONG.",
            );
            assert!(reply.is_ok());
            if let Ok(text) = reply {
                assert!(text.to_uppercase().contains("PONG"), "got: {text}");
            }
        }
    }
}
