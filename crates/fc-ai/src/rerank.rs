use fs_err::{self as fs, OpenOptions};
use std::collections::{BTreeMap, HashMap};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use candle_core::safetensors::MmapedSafetensors;
use candle_core::{DType, Device, Tensor};
use candle_transformers::models::xlm_roberta::Config as XLMRobertaConfig;
use fc_core::Entry;
use reqwest::Client;
use serde_json::Value;
use tokenizers::{
    PaddingDirection, PaddingParams, PaddingStrategy, Tokenizer, TruncationDirection,
    TruncationParams, TruncationStrategy,
};

use crate::decision::DecisionCallStats;
use crate::embed::ModelFiles;
use crate::http::{block_on_io, build_http_client};
use crate::{AiError, redact_url_secrets};

pub const BGE_RERANKER_BASE_MODEL_ID: &str = "BAAI/bge-reranker-base";
pub const BGE_RERANKER_BASE_HF_BASE_URL: &str =
    "https://huggingface.co/BAAI/bge-reranker-base/resolve/main";
pub const DEFAULT_RERANK_MAX_SEQ_LEN: usize = 96;
pub const DEFAULT_LOCAL_RERANK_TOP_K: usize = 5;
pub const DEFAULT_LOCAL_RERANK_MIN_PROB: f32 = 0.005;

const RERANK_BATCH_CHUNK_SIZE: usize = 16;
const FAST_UNIGRAM_SIDECAR_FILE: &str = ".fast_unigram_v1.safetensors";
const FAST_UNIGRAM_TENSOR_NAME: &str = "unigram_blob";
const FAST_UNIGRAM_MAGIC: &[u8; 16] = b"AS_UNIGRAM_V1\0\0\0";
const FAST_UNIGRAM_HEADER_BYTES: usize = 48;
const FAST_UNIGRAM_SLOT_BYTES: usize = 24;
const K_UNK_PENALTY: f64 = 10.0;

type RerankerCacheKey = (PathBuf, usize);
type RerankerCacheMap = BTreeMap<RerankerCacheKey, Arc<CandleCrossEncoderReranker>>;

static RERANK_TMP_COUNTER: AtomicU64 = AtomicU64::new(1);
static RERANKER_CACHE: OnceLock<Mutex<RerankerCacheMap>> = OnceLock::new();

#[cfg(target_os = "macos")]
unsafe extern "C" {
    fn cblas_sgemm(
        order: i32,
        transa: i32,
        transb: i32,
        m: i32,
        n: i32,
        k: i32,
        alpha: f32,
        a: *const f32,
        lda: i32,
        b: *const f32,
        ldb: i32,
        beta: f32,
        c: *mut f32,
        ldc: i32,
    );
    fn vvexpf(y: *mut f32, x: *const f32, n: *const i32);
}

pub trait CrossEncoderReranker: Send + Sync {
    fn model_id(&self) -> &str;
    fn score_pairs(&self, pairs: &[(&str, &str)]) -> Result<Vec<f32>, AiError>;
}

#[derive(Debug, Clone, PartialEq)]
pub struct ScoredCandidateId {
    pub id: String,
    pub logit: f32,
    pub prob: f32,
}

#[inline]
pub fn sigmoid_f32(logit: f32) -> f32 {
    if logit >= 0.0 {
        let z = (-logit).exp();
        1.0 / (1.0 + z)
    } else {
        let z = logit.exp();
        z / (1.0 + z)
    }
}

/// Branchless Abramowitz & Stegun 7.1.28 rational GELU (`0.5 * x * (1 + erf(x / sqrt(2)))`),
/// accurate to `<= 3.6e-7` across all `f32` inputs while enabling SIMD auto-vectorization.
#[inline]
fn gelu_erf_fast(x: f32) -> f32 {
    let z = (x.abs() * std::f32::consts::FRAC_1_SQRT_2).min(6.0);
    let p = 1.0
        + z * (0.070_523_08
            + z * (0.042_282_01
                + z * (0.009_270_527
                    + z * (0.000_152_014_3 + z * (0.000_276_567_2 + z * 0.000_043_063_8)))));
    let p2 = p * p;
    let p4 = p2 * p2;
    let p8 = p4 * p4;
    let p16 = p8 * p8;
    let abs_erf = 1.0 - p16.recip();
    0.5 * x * (1.0 + abs_erf.copysign(x))
}

#[inline]
fn apply_gelu_in_place(buf: &mut [f32]) {
    let (chunks, rem) = buf.as_chunks_mut::<8>();
    for chunk in chunks {
        for v in chunk {
            *v = gelu_erf_fast(*v);
        }
    }
    for v in rem {
        *v = gelu_erf_fast(*v);
    }
}

pub fn bge_reranker_base_model_files(cache_dir: &Path) -> ModelFiles {
    let dir = cache_dir.join("models").join("bge-reranker-base");
    ModelFiles {
        config_path: dir.join("config.json"),
        tokenizer_path: dir.join("tokenizer.json"),
        weights_path: dir.join("model.safetensors"),
    }
}

fn non_empty_file(path: &Path) -> bool {
    fs::metadata(path).is_ok_and(|m| m.is_file() && m.len() > 0)
}

pub fn is_bge_reranker_base_cached(cache_dir: &Path) -> bool {
    let files = bge_reranker_base_model_files(cache_dir);
    non_empty_file(&files.config_path)
        && non_empty_file(&files.tokenizer_path)
        && non_empty_file(&files.weights_path)
}

pub fn ensure_bge_reranker_base_cached(cache_dir: &Path) -> Result<ModelFiles, AiError> {
    ensure_bge_reranker_base_cached_with_base_url(cache_dir, BGE_RERANKER_BASE_HF_BASE_URL)
}

pub fn ensure_bge_reranker_base_cached_with_base_url(
    cache_dir: &Path,
    base_url: &str,
) -> Result<ModelFiles, AiError> {
    let files = bge_reranker_base_model_files(cache_dir);
    let model_dir = cache_dir.join("models").join("bge-reranker-base");
    fs::create_dir_all(&model_dir)?;

    let required = [
        ("config.json", &files.config_path),
        ("tokenizer.json", &files.tokenizer_path),
        ("model.safetensors", &files.weights_path),
    ];

    let missing: Vec<(&str, &PathBuf)> = required
        .into_iter()
        .filter(|(_, path)| !non_empty_file(path))
        .collect();

    if !missing.is_empty() {
        let client = build_http_client(Duration::from_secs(15), Duration::from_secs(600));

        let trimmed = base_url.trim_end_matches('/');
        for (file_name, dest_path) in missing {
            let url = format!("{trimmed}/{file_name}");
            download_file_atomic(&client, &url, &model_dir, file_name, dest_path)?;
        }
    }

    // Pre-build the zero-copy Unigram tokenizer sidecar if applicable so first CLI query is instant.
    let _ = ensure_fast_unigram_sidecar(&files.tokenizer_path);

    Ok(files)
}

fn download_file_atomic(
    client: &Client,
    url: &str,
    dir: &Path,
    file_name: &str,
    dest_path: &Path,
) -> Result<(), AiError> {
    let seq = RERANK_TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let tmp_name = format!(".{file_name}.tmp.{}.{seq}", std::process::id());
    let tmp_path = dir.join(tmp_name);

    let result = (|| -> Result<(), AiError> {
        const MAX_MODEL_DOWNLOAD_BYTES: usize = 512 * 1024 * 1024;
        let req = client.get(url);
        let bytes: Vec<u8> = block_on_io(async move {
            let resp = req
                .send()
                .await
                .and_then(reqwest::Response::error_for_status)
                .map_err(|e| redact_url_secrets(&e.to_string()))?;
            crate::http::read_response_bytes_limited(resp, MAX_MODEL_DOWNLOAD_BYTES)
                .await
                .map_err(|e| redact_url_secrets(&e))
        })
        .map_err(AiError::Http)?;

        if bytes.is_empty() {
            return Err(AiError::InvalidResponse(format!(
                "downloaded 0 bytes for {file_name}"
            )));
        }

        let mut tmp_file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp_path)?;

        tmp_file.write_all(&bytes)?;
        tmp_file.flush()?;
        tmp_file.sync_all()?;
        drop(tmp_file);

        fs::rename(&tmp_path, dest_path)?;
        Ok(())
    })();

    if result.is_err() {
        let _ = fs::remove_file(&tmp_path);
    }
    result
}

// ---------------------------------------------------------------------------
// Zero-copy mmap Unigram + Metaspace tokenizer (0.2ms load vs 235ms JSON load)
// ---------------------------------------------------------------------------

struct FastUnigramTokenizer {
    mmap: MmapedSafetensors,
    unk_id: u32,
    max_piece_bytes: usize,
    table_mask: usize,
    min_score: f64,
    arena_offset: usize,
    max_seq_len: usize,
}

#[inline]
fn hash_piece_bytes(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in bytes {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    h ^= h >> 30;
    h = h.wrapping_mul(0xbf58_476d_1ce4_e5b9);
    h ^= h >> 27;
    h = h.wrapping_mul(0x94d0_49bb_1331_11eb);
    let mixed = h ^ (h >> 31);
    if mixed == 0 { 1 } else { mixed }
}

fn fast_unigram_sidecar_path(tokenizer_path: &Path) -> PathBuf {
    tokenizer_path
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .join(FAST_UNIGRAM_SIDECAR_FILE)
}

fn ensure_fast_unigram_sidecar(tokenizer_path: &Path) -> Option<PathBuf> {
    let json_meta = fs::metadata(tokenizer_path).ok()?;
    let json_len = json_meta.len();
    let sidecar = fast_unigram_sidecar_path(tokenizer_path);

    if sidecar.is_file()
        && let Ok(existing) = load_fast_unigram_from_sidecar(&sidecar, json_len, 128)
    {
        drop(existing);
        return Some(sidecar);
    }

    let raw_bytes = fs::read(tokenizer_path).ok()?;
    let root: Value = serde_json::from_slice(&raw_bytes).ok()?;

    if root.get("model")?.get("type")?.as_str()? != "Unigram" {
        return None;
    }
    let pre = root.get("pre_tokenizer")?;
    if pre.get("type")?.as_str()? != "Metaspace" {
        return None;
    }
    if pre
        .get("replacement")
        .and_then(Value::as_str)
        .unwrap_or("▁")
        != "▁"
    {
        return None;
    }

    // Verify XLM-RoBERTa special token IDs (`<s>=0, <pad>=1, </s>=2`).
    let vocab_arr = root.get("model")?.get("vocab")?.as_array()?;
    if vocab_arr.len() < 4 {
        return None;
    }
    let s0 = vocab_arr.first()?.as_array()?.first()?.as_str()?;
    let s1 = vocab_arr.get(1)?.as_array()?.first()?.as_str()?;
    let s2 = vocab_arr.get(2)?.as_array()?.first()?.as_str()?;
    if s0 != "<s>" || s1 != "<pad>" || s2 != "</s>" {
        return None;
    }

    let unk_id = u32::try_from(
        root.get("model")?
            .get("unk_id")
            .and_then(Value::as_u64)
            .unwrap_or(3),
    )
    .ok()?;

    let vocab_len = vocab_arr.len();
    let table_cap = (vocab_len.saturating_mul(2)).next_power_of_two().max(64);
    let table_mask = table_cap - 1;

    let mut table_bytes = vec![0u8; table_cap * FAST_UNIGRAM_SLOT_BYTES];
    let mut arena = Vec::with_capacity(vocab_len * 8);
    let mut max_piece_bytes = 1usize;
    let mut min_score = f64::INFINITY;

    for (idx, item) in vocab_arr.iter().enumerate() {
        let pair = item.as_array()?;
        let piece = pair.first()?.as_str()?;
        let score = pair.get(1)?.as_f64()?;
        let tok_id = u32::try_from(idx).ok()?;

        let piece_bytes = piece.as_bytes();
        if piece_bytes.is_empty() || piece_bytes.len() > 255 {
            continue;
        }
        if score < min_score && idx > 3 && idx + 1 < vocab_len {
            min_score = score;
        }
        max_piece_bytes = max_piece_bytes.max(piece_bytes.len());

        let str_offset = arena.len();
        if str_offset > 0x00FF_FFFF {
            return None;
        }
        arena.extend_from_slice(piece_bytes);
        let packed_ref = (u32::try_from(piece_bytes.len()).ok()? << 24)
            | (u32::try_from(str_offset).ok()? & 0x00FF_FFFF);

        let h = hash_piece_bytes(piece_bytes);
        let mut slot = (h as usize) & table_mask;
        loop {
            let base = slot * FAST_UNIGRAM_SLOT_BYTES;
            let existing_h = u64::from_le_bytes([
                table_bytes[base + 8],
                table_bytes[base + 9],
                table_bytes[base + 10],
                table_bytes[base + 11],
                table_bytes[base + 12],
                table_bytes[base + 13],
                table_bytes[base + 14],
                table_bytes[base + 15],
            ]);
            if existing_h == 0 {
                table_bytes[base..base + 8].copy_from_slice(&score.to_le_bytes());
                table_bytes[base + 8..base + 16].copy_from_slice(&h.to_le_bytes());
                table_bytes[base + 16..base + 20].copy_from_slice(&tok_id.to_le_bytes());
                table_bytes[base + 20..base + 24].copy_from_slice(&packed_ref.to_le_bytes());
                break;
            }
            slot = (slot + 1) & table_mask;
        }
    }

    if !min_score.is_finite() {
        min_score = -20.0;
    }

    let mut blob = Vec::with_capacity(FAST_UNIGRAM_HEADER_BYTES + table_bytes.len() + arena.len());
    blob.extend_from_slice(FAST_UNIGRAM_MAGIC);
    blob.extend_from_slice(&json_len.to_le_bytes());
    blob.extend_from_slice(&unk_id.to_le_bytes());
    blob.extend_from_slice(&u32::try_from(max_piece_bytes).ok()?.to_le_bytes());
    blob.extend_from_slice(&u32::try_from(table_mask).ok()?.to_le_bytes());
    blob.extend_from_slice(&0u32.to_le_bytes());
    blob.extend_from_slice(&min_score.to_le_bytes());
    debug_assert_eq!(blob.len(), FAST_UNIGRAM_HEADER_BYTES);
    blob.extend_from_slice(&table_bytes);
    blob.extend_from_slice(&arena);

    let tensor = Tensor::from_vec(
        blob,
        (FAST_UNIGRAM_HEADER_BYTES + table_bytes.len() + arena.len(),),
        &Device::Cpu,
    )
    .ok()?;
    let mut map = HashMap::new();
    map.insert(FAST_UNIGRAM_TENSOR_NAME.to_string(), tensor);

    let seq = RERANK_TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let tmp_sidecar = tokenizer_path
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .join(format!(".fast_unigram.tmp.{}.{seq}", std::process::id()));
    if candle_core::safetensors::save(&map, &tmp_sidecar).is_ok() {
        if fs::rename(&tmp_sidecar, &sidecar).is_ok() {
            return Some(sidecar);
        }
        let _ = fs::remove_file(&tmp_sidecar);
    }
    None
}

fn load_fast_unigram_from_sidecar(
    sidecar_path: &Path,
    expected_json_len: u64,
    max_seq_len: usize,
) -> Result<FastUnigramTokenizer, AiError> {
    // SAFETY: Sidecar file is written via atomic temp-file rename and never mutated in place.
    let mmap = unsafe { MmapedSafetensors::new(sidecar_path)? };
    let view = mmap.get(FAST_UNIGRAM_TENSOR_NAME)?;
    let data = view.data();
    if data.len() < FAST_UNIGRAM_HEADER_BYTES || &data[..16] != FAST_UNIGRAM_MAGIC {
        return Err(AiError::Tokenizer("invalid fast unigram header".into()));
    }
    let stored_json_len = u64::from_le_bytes([
        data[16], data[17], data[18], data[19], data[20], data[21], data[22], data[23],
    ]);
    if stored_json_len != expected_json_len {
        return Err(AiError::Tokenizer("stale fast unigram sidecar".into()));
    }
    let unk_id = u32::from_le_bytes([data[24], data[25], data[26], data[27]]);
    let max_piece_bytes =
        usize::try_from(u32::from_le_bytes([data[28], data[29], data[30], data[31]])).unwrap_or(32);
    let table_mask =
        usize::try_from(u32::from_le_bytes([data[32], data[33], data[34], data[35]])).unwrap_or(0);
    let min_score = f64::from_le_bytes([
        data[40], data[41], data[42], data[43], data[44], data[45], data[46], data[47],
    ]);
    let table_cap = table_mask.saturating_add(1);
    let arena_offset = FAST_UNIGRAM_HEADER_BYTES + table_cap * FAST_UNIGRAM_SLOT_BYTES;
    if data.len() < arena_offset {
        return Err(AiError::Tokenizer("truncated fast unigram sidecar".into()));
    }

    Ok(FastUnigramTokenizer {
        mmap,
        unk_id,
        max_piece_bytes,
        table_mask,
        min_score,
        arena_offset,
        max_seq_len,
    })
}

impl FastUnigramTokenizer {
    #[inline]
    fn lookup_piece(&self, blob: &[u8], piece: &[u8]) -> Option<(u32, f64)> {
        let h = hash_piece_bytes(piece);
        let mut slot = (h as usize) & self.table_mask;
        let arena = &blob[self.arena_offset..];

        loop {
            let base = FAST_UNIGRAM_HEADER_BYTES + slot * FAST_UNIGRAM_SLOT_BYTES;
            let slot_h = u64::from_le_bytes([
                blob[base + 8],
                blob[base + 9],
                blob[base + 10],
                blob[base + 11],
                blob[base + 12],
                blob[base + 13],
                blob[base + 14],
                blob[base + 15],
            ]);
            if slot_h == 0 {
                return None;
            }
            if slot_h == h {
                let packed = u32::from_le_bytes([
                    blob[base + 20],
                    blob[base + 21],
                    blob[base + 22],
                    blob[base + 23],
                ]);
                let len = (packed >> 24) as usize;
                let off = (packed & 0x00FF_FFFF) as usize;
                if len == piece.len()
                    && let Some(stored) = arena.get(off..off + len)
                    && stored == piece
                {
                    let score = f64::from_le_bytes([
                        blob[base],
                        blob[base + 1],
                        blob[base + 2],
                        blob[base + 3],
                        blob[base + 4],
                        blob[base + 5],
                        blob[base + 6],
                        blob[base + 7],
                    ]);
                    let tok_id = u32::from_le_bytes([
                        blob[base + 16],
                        blob[base + 17],
                        blob[base + 18],
                        blob[base + 19],
                    ]);
                    return Some((tok_id, score));
                }
            }
            slot = (slot + 1) & self.table_mask;
        }
    }

    fn encode_text_ids(&self, blob: &[u8], text: &str, out: &mut Vec<u32>) {
        if text.is_empty() {
            return;
        }

        // Normalize whitespace runs into single spaces matching XLM-RoBERTa's Sequence normalizer.
        let mut normalized = String::with_capacity(text.len() + 4);
        let mut prev_space = false;
        for ch in text.chars() {
            let mapped = if matches!(ch, ' ' | '\t' | '\n' | '\r' | '\u{00A0}') {
                ' '
            } else {
                ch
            };
            if mapped == ' ' {
                if !prev_space {
                    normalized.push(' ');
                    prev_space = true;
                }
            } else {
                normalized.push(mapped);
                prev_space = false;
            }
        }
        if normalized.is_empty() {
            return;
        }

        // Metaspace (`replacement = '▁'`, `prepend_scheme = Always`, `split = true`).
        let mut word_buf = String::with_capacity(36);
        let mut rest = normalized.as_str();
        if let Some(stripped) = rest.strip_prefix(' ') {
            rest = stripped;
        }

        for (seg_idx, seg) in rest.split(' ').enumerate() {
            word_buf.clear();
            word_buf.push('▁');
            word_buf.push_str(seg);
            if seg_idx > 0 && seg.is_empty() {
                // Trailing space yielded empty final segment -> encode standalone "▁".
                self.encode_word_viterbi(blob, "▁", out);
            } else {
                self.encode_word_viterbi(blob, &word_buf, out);
            }
        }
    }

    fn encode_word_viterbi(&self, blob: &[u8], word: &str, out: &mut Vec<u32>) {
        #[derive(Clone, Copy)]
        struct Node {
            id: u32,
            score: f64,
            starts_at: usize,
            valid: bool,
        }

        let size = word.len();
        if size == 0 {
            return;
        }
        let unk_score = self.min_score - K_UNK_PENALTY;
        let mut dp = vec![
            Node {
                id: 0,
                score: 0.0,
                starts_at: 0,
                valid: false,
            };
            size + 1
        ];
        dp[0].valid = true;

        let bytes = word.as_bytes();
        let mut starts_at = 0usize;
        while starts_at < size {
            let base_score = dp[starts_at].score;
            let mut has_single_char = false;
            let mblen = word[starts_at..].chars().next().map_or(1, char::len_utf8);
            let max_end = size.min(starts_at + self.max_piece_bytes);

            for (rel, ch) in word[starts_at..max_end].char_indices() {
                let len = rel + ch.len_utf8();
                let key_pos = starts_at + len;
                if let Some((tok_id, piece_score)) =
                    self.lookup_piece(blob, &bytes[starts_at..key_pos])
                {
                    let cand = base_score + piece_score;
                    let target = &mut dp[key_pos];
                    if !target.valid || cand > target.score {
                        target.score = cand;
                        target.starts_at = starts_at;
                        target.id = tok_id;
                        target.valid = true;
                    }
                    if len == mblen {
                        has_single_char = true;
                    }
                }
            }

            if !has_single_char {
                let key_pos = starts_at + mblen;
                let cand = base_score + unk_score;
                let target = &mut dp[key_pos];
                if !target.valid || cand > target.score {
                    target.score = cand;
                    target.starts_at = starts_at;
                    target.id = self.unk_id;
                    target.valid = true;
                }
            }
            starts_at += mblen;
        }

        let mark = out.len();
        let mut ends_at = size;
        let mut prev_was_unk = false;
        while ends_at > 0 {
            let node = dp[ends_at];
            if node.id == self.unk_id {
                if !prev_was_unk {
                    out.push(self.unk_id);
                    prev_was_unk = true;
                }
            } else {
                out.push(node.id);
                prev_was_unk = false;
            }
            ends_at = node.starts_at;
        }
        out[mark..].reverse();
    }

    fn encode_pairs(&self, pairs: &[(&str, &str)]) -> Result<Vec<Vec<u32>>, AiError> {
        let view = self.mmap.get(FAST_UNIGRAM_TENSOR_NAME)?;
        let blob = view.data();
        let pair_budget = self.max_seq_len.saturating_sub(4);

        // Cache query tokenization across all candidate documents sharing the same query.
        let mut cached_q: Option<(&str, Vec<u32>)> = None;
        let mut d_ids = Vec::with_capacity(self.max_seq_len);
        let mut sequences = Vec::with_capacity(pairs.len());

        for &(q_str, d_str) in pairs {
            let base_q = match &cached_q {
                Some((prev_q, ids)) if *prev_q == q_str => ids.clone(),
                _ => {
                    let mut q_vec = Vec::with_capacity(32);
                    self.encode_text_ids(blob, q_str, &mut q_vec);
                    cached_q = Some((q_str, q_vec.clone()));
                    q_vec
                }
            };
            let mut q_ids = base_q;
            d_ids.clear();
            self.encode_text_ids(blob, d_str, &mut d_ids);

            while q_ids.len() + d_ids.len() > pair_budget {
                if q_ids.len() > d_ids.len() {
                    q_ids.pop();
                } else {
                    d_ids.pop();
                }
            }

            let mut seq = Vec::with_capacity(q_ids.len() + d_ids.len() + 4);
            seq.push(0); // <s>
            seq.extend_from_slice(&q_ids);
            seq.push(2); // </s>
            seq.push(2); // </s>
            seq.extend_from_slice(&d_ids);
            seq.push(2); // </s>
            sequences.push(seq);
        }

        Ok(sequences)
    }
}

enum RerankTokenizer {
    FastUnigram(FastUnigramTokenizer),
    HuggingFace {
        tokenizer: Box<Tokenizer>,
        pad_id: u32,
    },
}

impl RerankTokenizer {
    fn load(tokenizer_path: &Path, pad_id: u32, max_len: usize) -> Result<Self, AiError> {
        // Prefer zero-copy mmap Unigram sidecar whenever tokenizer.json is an XLM-RoBERTa Unigram model.
        if let Ok(meta) = fs::metadata(tokenizer_path) {
            let sidecar = fast_unigram_sidecar_path(tokenizer_path);
            if let Ok(fast) = load_fast_unigram_from_sidecar(&sidecar, meta.len(), max_len) {
                return Ok(Self::FastUnigram(fast));
            }
            if let Some(built) = ensure_fast_unigram_sidecar(tokenizer_path)
                && let Ok(fast) = load_fast_unigram_from_sidecar(&built, meta.len(), max_len)
            {
                return Ok(Self::FastUnigram(fast));
            }
        }

        let mut tokenizer =
            Tokenizer::from_file(tokenizer_path).map_err(|e| AiError::Tokenizer(e.to_string()))?;
        tokenizer
            .with_truncation(Some(TruncationParams {
                max_length: max_len,
                strategy: TruncationStrategy::LongestFirst,
                stride: 0,
                direction: TruncationDirection::Right,
            }))
            .map_err(|e| AiError::Tokenizer(e.to_string()))?;
        let pad_token = tokenizer
            .id_to_token(pad_id)
            .unwrap_or_else(|| "<pad>".to_string());
        tokenizer.with_padding(Some(PaddingParams {
            strategy: PaddingStrategy::BatchLongest,
            direction: PaddingDirection::Right,
            pad_to_multiple_of: None,
            pad_id,
            pad_type_id: 0,
            pad_token,
        }));
        Ok(Self::HuggingFace {
            tokenizer: Box::new(tokenizer),
            pad_id,
        })
    }

    fn encode_unpadded_batch(&self, pairs: &[(&str, &str)]) -> Result<Vec<Vec<u32>>, AiError> {
        match self {
            Self::FastUnigram(fast) => fast.encode_pairs(pairs),
            Self::HuggingFace { tokenizer, pad_id } => {
                let encodings = tokenizer
                    .encode_batch(pairs.to_vec(), true)
                    .map_err(|e| AiError::Tokenizer(e.to_string()))?;
                let mut out = Vec::with_capacity(encodings.len());
                for enc in &encodings {
                    let seq: Vec<u32> = enc
                        .get_ids()
                        .iter()
                        .copied()
                        .zip(enc.get_attention_mask().iter().copied())
                        .filter_map(|(id, mask)| (mask != 0 && id != *pad_id).then_some(id))
                        .collect();
                    if seq.is_empty() {
                        return Err(AiError::Tokenizer(
                            "tokenizer produced zero-length pair encoding".into(),
                        ));
                    }
                    out.push(seq);
                }
                Ok(out)
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Zero-copy mmap XLM-RoBERTa Sequence Classifier (packed non-pad + CLS-only final layer)
// ---------------------------------------------------------------------------

enum F32View<'a> {
    Borrowed(&'a [f32]),
    Owned(Vec<f32>),
}

impl F32View<'_> {
    #[inline]
    fn as_slice(&self) -> &[f32] {
        match self {
            Self::Borrowed(s) => s,
            Self::Owned(v) => v.as_slice(),
        }
    }
}

fn view_f32_tensor<'a>(
    mmap: &'a MmapedSafetensors,
    name: &str,
    expected_elems: usize,
) -> Result<F32View<'a>, AiError> {
    let tv = mmap.get(name)?;
    let dtype = DType::try_from(tv.dtype())?;
    if dtype != DType::F32 {
        return Err(AiError::InvalidResponse(format!(
            "expected F32 dtype for tensor {name}, got {dtype:?}"
        )));
    }
    let bytes = tv.data();
    if bytes.len() != expected_elems * 4 {
        return Err(AiError::InvalidResponse(format!(
            "tensor {name} byte length {} != expected {}",
            bytes.len(),
            expected_elems * 4
        )));
    }

    #[cfg(target_endian = "little")]
    if (bytes.as_ptr() as usize).is_multiple_of(std::mem::align_of::<f32>()) {
        // SAFETY: `bytes` is verified little-endian F32, 4-byte aligned, and tied to lifetime `'a` of `MmapedSafetensors`.
        #[allow(clippy::cast_ptr_alignment)]
        let slice =
            unsafe { std::slice::from_raw_parts(bytes.as_ptr().cast::<f32>(), expected_elems) };
        return Ok(F32View::Borrowed(slice));
    }

    let (chunks, _) = bytes.as_chunks::<4>();
    let owned: Vec<f32> = chunks.iter().map(|&c| f32::from_le_bytes(c)).collect();
    Ok(F32View::Owned(owned))
}

#[inline]
fn read_embedding_row_le(
    raw_bytes: &[u8],
    row_idx: usize,
    hidden: usize,
    dst: &mut [f32],
) -> Result<(), AiError> {
    let row_bytes = hidden * 4;
    let start = row_idx.saturating_mul(row_bytes);
    let slice = raw_bytes.get(start..start + row_bytes).ok_or_else(|| {
        AiError::InvalidResponse(format!("embedding index {row_idx} out of bounds"))
    })?;
    let (chunks, _) = slice.as_chunks::<4>();
    for (d, &chunk) in dst.iter_mut().zip(chunks.iter()) {
        *d += f32::from_le_bytes(chunk);
    }
    Ok(())
}

#[inline]
fn layer_norm_in_place(rows: &mut [f32], hidden: usize, weight: &[f32], bias: &[f32], eps: f64) {
    let inv_h = 1.0 / (hidden as f32);
    let eps_f32 = eps as f32;
    for row in rows.chunks_exact_mut(hidden) {
        let (c4, r4) = row.as_chunks::<4>();
        let mut s0 = 0.0_f32;
        let mut s1 = 0.0_f32;
        let mut s2 = 0.0_f32;
        let mut s3 = 0.0_f32;
        for &[a, b, c, d] in c4 {
            s0 += a;
            s1 += b;
            s2 += c;
            s3 += d;
        }
        let mut tail = 0.0_f32;
        for &x in r4 {
            tail += x;
        }
        let mean = ((s0 + s1) + (s2 + s3) + tail) * inv_h;

        let mut v0 = 0.0_f32;
        let mut v1 = 0.0_f32;
        let mut v2 = 0.0_f32;
        let mut v3 = 0.0_f32;
        for &[a, b, c, d] in c4 {
            let da = a - mean;
            let db = b - mean;
            let dc = c - mean;
            let dd = d - mean;
            v0 += da * da;
            v1 += db * db;
            v2 += dc * dc;
            v3 += dd * dd;
        }
        let mut v_tail = 0.0_f32;
        for &x in r4 {
            let dx = x - mean;
            v_tail += dx * dx;
        }
        let var = ((v0 + v1) + (v2 + v3) + v_tail) * inv_h;
        let inv_std = 1.0 / (var + eps_f32).sqrt();

        for ((x, &w), &b) in row.iter_mut().zip(weight.iter()).zip(bias.iter()) {
            *x = (*x - mean) * inv_std * w + b;
        }
    }
}

#[derive(Clone, Copy)]
struct AttentionDims {
    h: usize,
    num_heads: usize,
    head_dim: usize,
    scale: f32,
}

#[allow(clippy::unnecessary_wraps)]
fn self_attention_multihead(
    offsets: &[usize],
    dims: AttentionDims,
    q_buf: &[f32],
    k_buf: &[f32],
    v_buf: &[f32],
    ctx_buf: &mut [f32],
    scores_scratch: &mut Vec<f32>,
) -> Result<(), AiError> {
    let AttentionDims {
        h,
        num_heads,
        head_dim,
        scale,
    } = dims;
    let batch_size = offsets.len().saturating_sub(1);

    #[cfg(target_os = "macos")]
    {
        let h_i32 = i32::try_from(h).map_err(|_| AiError::InvalidResponse("h overflow".into()))?;
        let hd_i32 =
            i32::try_from(head_dim).map_err(|_| AiError::InvalidResponse("hd overflow".into()))?;
        for b in 0..batch_size {
            let s_start = offsets[b];
            let seq_len = offsets[b + 1] - s_start;
            if seq_len == 0 {
                continue;
            }
            let sl_i32 = i32::try_from(seq_len)
                .map_err(|_| AiError::InvalidResponse("seq_len overflow".into()))?;
            let mat_len = seq_len * seq_len;
            if scores_scratch.len() < mat_len {
                scores_scratch.resize(mat_len, 0.0);
            }
            let scores = &mut scores_scratch[..mat_len];

            for head in 0..num_heads {
                let base_idx = s_start * h + head * head_dim;
                // SAFETY: `q_buf`, `k_buf`, `v_buf`, and `ctx_buf` each hold `total_tokens * h` floats,
                // and `s_start + seq_len <= total_tokens`, `head * head_dim + head_dim <= h`.
                unsafe {
                    cblas_sgemm(
                        101,
                        111,
                        112,
                        sl_i32,
                        sl_i32,
                        hd_i32,
                        scale,
                        q_buf.as_ptr().add(base_idx),
                        h_i32,
                        k_buf.as_ptr().add(base_idx),
                        h_i32,
                        0.0,
                        scores.as_mut_ptr(),
                        sl_i32,
                    );
                }

                for row in scores.chunks_exact_mut(seq_len) {
                    let max_s = row.iter().copied().fold(f32::NEG_INFINITY, f32::max);
                    for s in row.iter_mut() {
                        *s -= max_s;
                    }
                    // SAFETY: `row` is a valid contiguous buffer of `sl_i32` (`seq_len`) `f32` values;
                    // Accelerate `vvexpf` supports in-place (`y == x`) vectorized exponentiation.
                    unsafe {
                        vvexpf(row.as_mut_ptr(), row.as_ptr(), std::ptr::from_ref(&sl_i32));
                    }
                    let sum_exp: f32 = row.iter().sum();
                    if sum_exp <= 0.0 || !sum_exp.is_finite() {
                        return Err(AiError::InvalidResponse(
                            "non-finite or non-positive softmax denominator".into(),
                        ));
                    }
                    let inv_sum = 1.0 / sum_exp;
                    for s in row.iter_mut() {
                        *s *= inv_sum;
                    }
                }

                // SAFETY: `scores` is `seq_len * seq_len`, `v_buf` and `ctx_buf` have stride `h >= head_dim`.
                unsafe {
                    cblas_sgemm(
                        101,
                        111,
                        111,
                        sl_i32,
                        hd_i32,
                        sl_i32,
                        1.0,
                        scores.as_ptr(),
                        sl_i32,
                        v_buf.as_ptr().add(base_idx),
                        h_i32,
                        0.0,
                        ctx_buf.as_mut_ptr().add(base_idx),
                        h_i32,
                    );
                }
            }
        }
        Ok(())
    }

    #[cfg(not(target_os = "macos"))]
    {
        ctx_buf.fill(0.0);
        for b in 0..batch_size {
            let s_start = offsets[b];
            let seq_len = offsets[b + 1] - s_start;
            scores_scratch.resize(seq_len, 0.0);

            for head in 0..num_heads {
                let hd_off = head * head_dim;
                for qi in 0..seq_len {
                    let q_slice =
                        &q_buf[(s_start + qi) * h + hd_off..(s_start + qi) * h + hd_off + head_dim];
                    let mut max_s = f32::NEG_INFINITY;
                    for kj in 0..seq_len {
                        let k_slice = &k_buf
                            [(s_start + kj) * h + hd_off..(s_start + kj) * h + hd_off + head_dim];
                        let mut dot = 0.0_f32;
                        for d in 0..head_dim {
                            dot += q_slice[d] * k_slice[d];
                        }
                        let s = dot * scale;
                        scores_scratch[kj] = s;
                        if s > max_s {
                            max_s = s;
                        }
                    }
                    let mut sum_exp = 0.0_f32;
                    for s in scores_scratch.iter_mut() {
                        *s = (*s - max_s).exp();
                        sum_exp += *s;
                    }
                    if sum_exp <= 0.0 || !sum_exp.is_finite() {
                        return Err(AiError::InvalidResponse(
                            "non-finite or non-positive softmax denominator".into(),
                        ));
                    }
                    let inv_sum = 1.0 / sum_exp;
                    let out_slice = &mut ctx_buf
                        [(s_start + qi) * h + hd_off..(s_start + qi) * h + hd_off + head_dim];
                    for (kj, &prob) in scores_scratch.iter().enumerate() {
                        let weight = prob * inv_sum;
                        let v_slice = &v_buf
                            [(s_start + kj) * h + hd_off..(s_start + kj) * h + hd_off + head_dim];
                        for d in 0..head_dim {
                            out_slice[d] += weight * v_slice[d];
                        }
                    }
                }
            }
        }
        Ok(())
    }
}

/// Computes `out = x * w^T + bias` for row-major `x: (m, k)`, `w: (n, k)`, `bias: (n,)`, `out: (m, n)`.
#[allow(clippy::many_single_char_names)]
fn linear_nt(
    m: usize,
    n: usize,
    k: usize,
    x: &[f32],
    w: &[f32],
    bias: &[f32],
    out: &mut [f32],
) -> Result<(), AiError> {
    if m == 0 {
        return Ok(());
    }
    if x.len() != m * k {
        return Err(AiError::InvalidResponse(format!(
            "linear_nt x length mismatch: got {}, expected {}",
            x.len(),
            m * k
        )));
    }
    if w.len() != n * k {
        return Err(AiError::InvalidResponse(format!(
            "linear_nt w length mismatch: got {}, expected {}",
            w.len(),
            n * k
        )));
    }
    if bias.len() != n {
        return Err(AiError::InvalidResponse(format!(
            "linear_nt bias length mismatch: got {}, expected {n}",
            bias.len()
        )));
    }
    if out.len() != m * n {
        return Err(AiError::InvalidResponse(format!(
            "linear_nt out length mismatch: got {}, expected {}",
            out.len(),
            m * n
        )));
    }

    #[cfg(target_os = "macos")]
    {
        for row in out.chunks_exact_mut(n) {
            row.copy_from_slice(bias);
        }
        let m_i32 = i32::try_from(m).map_err(|_| AiError::InvalidResponse("m overflow".into()))?;
        let n_i32 = i32::try_from(n).map_err(|_| AiError::InvalidResponse("n overflow".into()))?;
        let k_i32 = i32::try_from(k).map_err(|_| AiError::InvalidResponse("k overflow".into()))?;
        // SAFETY: Slice lengths `m*k`, `n*k`, and `m*n` are asserted above; Accelerate `cblas_sgemm`
        // reads `x` and `w` and accumulates into `out` in CblasRowMajor (101) layout.
        unsafe {
            cblas_sgemm(
                101,
                111,
                112,
                m_i32,
                n_i32,
                k_i32,
                1.0,
                x.as_ptr(),
                k_i32,
                w.as_ptr(),
                k_i32,
                1.0,
                out.as_mut_ptr(),
                n_i32,
            );
        }
        Ok(())
    }

    #[cfg(not(target_os = "macos"))]
    {
        let dev = Device::Cpu;
        let xt = Tensor::from_slice(x, (m, k), &dev)?;
        let wt = Tensor::from_slice(w, (n, k), &dev)?.t()?;
        let bt = Tensor::from_slice(bias, (1, n), &dev)?;
        let yt = xt.matmul(&wt)?.broadcast_add(&bt)?;
        let flat = yt.flatten_all()?.to_vec1::<f32>()?;
        out.copy_from_slice(&flat);
        Ok(())
    }
}

struct LayerWeights<'a> {
    q_w: F32View<'a>,
    q_b: F32View<'a>,
    k_w: F32View<'a>,
    k_b: F32View<'a>,
    v_w: F32View<'a>,
    v_b: F32View<'a>,
    attn_out_w: F32View<'a>,
    attn_out_b: F32View<'a>,
    attn_ln_w: F32View<'a>,
    attn_ln_b: F32View<'a>,
    inter_w: F32View<'a>,
    inter_b: F32View<'a>,
    out_w: F32View<'a>,
    out_b: F32View<'a>,
    out_ln_w: F32View<'a>,
    out_ln_b: F32View<'a>,
}

pub struct CandleCrossEncoderReranker {
    weights_mmap: MmapedSafetensors,
    config: XLMRobertaConfig,
    tokenizer: RerankTokenizer,
    max_seq_len: usize,
    model_id: String,
}

impl CandleCrossEncoderReranker {
    pub fn from_cache(cache_dir: &Path) -> Result<Self, AiError> {
        Self::from_cache_with_max_seq_len(cache_dir, DEFAULT_RERANK_MAX_SEQ_LEN)
    }

    pub fn from_cache_with_max_seq_len(
        cache_dir: &Path,
        max_seq_len: usize,
    ) -> Result<Self, AiError> {
        let files = ensure_bge_reranker_base_cached(cache_dir)?;
        Self::from_files_with_max_seq_len(&files, max_seq_len)
    }

    pub fn from_cached_only(cache_dir: &Path) -> Result<Self, AiError> {
        Self::from_cached_only_with_max_seq_len(cache_dir, DEFAULT_RERANK_MAX_SEQ_LEN)
    }

    pub fn from_cached_only_with_max_seq_len(
        cache_dir: &Path,
        max_seq_len: usize,
    ) -> Result<Self, AiError> {
        if !is_bge_reranker_base_cached(cache_dir) {
            return Err(AiError::Config(format!(
                "{BGE_RERANKER_BASE_MODEL_ID} weights are not cached under {}",
                cache_dir.display()
            )));
        }
        let files = bge_reranker_base_model_files(cache_dir);
        Self::from_files_with_max_seq_len(&files, max_seq_len)
    }

    pub fn from_files(files: &ModelFiles) -> Result<Self, AiError> {
        Self::from_files_with_max_seq_len(files, DEFAULT_RERANK_MAX_SEQ_LEN)
    }

    pub fn from_files_with_max_seq_len(
        files: &ModelFiles,
        requested_max_seq_len: usize,
    ) -> Result<Self, AiError> {
        let config_bytes = fs::read(&files.config_path)?;
        let config: XLMRobertaConfig = serde_json::from_slice(&config_bytes)?;
        if config.hidden_size == 0
            || config.num_attention_heads == 0
            || !config
                .hidden_size
                .is_multiple_of(config.num_attention_heads)
        {
            return Err(AiError::Config(
                "invalid hidden_size / num_attention_heads in XLM-RoBERTa config".into(),
            ));
        }

        // XLM-RoBERTa shifts non-pad position IDs by `pad_token_id + 1`.
        let pos_offset = usize::try_from(config.pad_token_id).unwrap_or(1) + 1;
        let model_max_len = config
            .max_position_embeddings
            .saturating_sub(pos_offset)
            .max(1);
        let max_len = requested_max_seq_len.max(1).min(model_max_len);

        let tokenizer = RerankTokenizer::load(&files.tokenizer_path, config.pad_token_id, max_len)?;

        // SAFETY: Model weights are written via atomic temp-file rename and remain immutable on disk.
        let weights_mmap = unsafe { MmapedSafetensors::new(&files.weights_path)? };
        // Validate top-level tensor presence upfront so malformed safetensors fail on load.
        let _ = weights_mmap.get("roberta.embeddings.word_embeddings.weight")?;
        let _ = weights_mmap.get("classifier.out_proj.weight")?;

        Ok(Self {
            weights_mmap,
            config,
            tokenizer,
            max_seq_len: max_len,
            model_id: BGE_RERANKER_BASE_MODEL_ID.to_string(),
        })
    }

    pub const fn max_seq_len(&self) -> usize {
        self.max_seq_len
    }

    /// Pre-faults mmap pages for all encoder and classifier weights into process page tables,
    /// allowing cold CLI invocations to overlap VM PTE setup with query embedding computation.
    pub fn warm_pages(&self) {
        if let Ok(layers) = self.bind_layers() {
            let mut acc = 0.0_f32;
            for lw in &layers {
                for slice in [
                    lw.q_w.as_slice(),
                    lw.k_w.as_slice(),
                    lw.v_w.as_slice(),
                    lw.attn_out_w.as_slice(),
                    lw.inter_w.as_slice(),
                    lw.out_w.as_slice(),
                ] {
                    for idx in (0..slice.len()).step_by(4096) {
                        acc += slice[idx];
                    }
                }
            }
            std::hint::black_box(acc);
        }
    }

    pub fn logits_for_pairs(&self, pairs: &[(&str, &str)]) -> Result<Vec<f32>, AiError> {
        if pairs.is_empty() {
            return Ok(Vec::new());
        }
        let layers = self.bind_layers()?;
        let mut out = Vec::with_capacity(pairs.len());
        for chunk in pairs.chunks(RERANK_BATCH_CHUNK_SIZE) {
            let mut chunk_logits = self.logits_chunk(chunk, &layers)?;
            out.append(&mut chunk_logits);
        }
        Ok(out)
    }

    fn bind_layers(&self) -> Result<Vec<LayerWeights<'_>>, AiError> {
        let h = self.config.hidden_size;
        let inter = self.config.intermediate_size;
        let mut layers = Vec::with_capacity(self.config.num_hidden_layers);
        for i in 0..self.config.num_hidden_layers {
            let pfx = format!("roberta.encoder.layer.{i}");
            layers.push(LayerWeights {
                q_w: view_f32_tensor(
                    &self.weights_mmap,
                    &format!("{pfx}.attention.self.query.weight"),
                    h * h,
                )?,
                q_b: view_f32_tensor(
                    &self.weights_mmap,
                    &format!("{pfx}.attention.self.query.bias"),
                    h,
                )?,
                k_w: view_f32_tensor(
                    &self.weights_mmap,
                    &format!("{pfx}.attention.self.key.weight"),
                    h * h,
                )?,
                k_b: view_f32_tensor(
                    &self.weights_mmap,
                    &format!("{pfx}.attention.self.key.bias"),
                    h,
                )?,
                v_w: view_f32_tensor(
                    &self.weights_mmap,
                    &format!("{pfx}.attention.self.value.weight"),
                    h * h,
                )?,
                v_b: view_f32_tensor(
                    &self.weights_mmap,
                    &format!("{pfx}.attention.self.value.bias"),
                    h,
                )?,
                attn_out_w: view_f32_tensor(
                    &self.weights_mmap,
                    &format!("{pfx}.attention.output.dense.weight"),
                    h * h,
                )?,
                attn_out_b: view_f32_tensor(
                    &self.weights_mmap,
                    &format!("{pfx}.attention.output.dense.bias"),
                    h,
                )?,
                attn_ln_w: view_f32_tensor(
                    &self.weights_mmap,
                    &format!("{pfx}.attention.output.LayerNorm.weight"),
                    h,
                )?,
                attn_ln_b: view_f32_tensor(
                    &self.weights_mmap,
                    &format!("{pfx}.attention.output.LayerNorm.bias"),
                    h,
                )?,
                inter_w: view_f32_tensor(
                    &self.weights_mmap,
                    &format!("{pfx}.intermediate.dense.weight"),
                    inter * h,
                )?,
                inter_b: view_f32_tensor(
                    &self.weights_mmap,
                    &format!("{pfx}.intermediate.dense.bias"),
                    inter,
                )?,
                out_w: view_f32_tensor(
                    &self.weights_mmap,
                    &format!("{pfx}.output.dense.weight"),
                    h * inter,
                )?,
                out_b: view_f32_tensor(&self.weights_mmap, &format!("{pfx}.output.dense.bias"), h)?,
                out_ln_w: view_f32_tensor(
                    &self.weights_mmap,
                    &format!("{pfx}.output.LayerNorm.weight"),
                    h,
                )?,
                out_ln_b: view_f32_tensor(
                    &self.weights_mmap,
                    &format!("{pfx}.output.LayerNorm.bias"),
                    h,
                )?,
            });
        }
        Ok(layers)
    }

    fn logits_chunk(
        &self,
        chunk: &[(&str, &str)],
        layers: &[LayerWeights<'_>],
    ) -> Result<Vec<f32>, AiError> {
        if chunk.is_empty() {
            return Ok(Vec::new());
        }
        let sequences = self.tokenizer.encode_unpadded_batch(chunk)?;
        let batch_size = sequences.len();
        let h = self.config.hidden_size;
        let inter = self.config.intermediate_size;
        let num_heads = self.config.num_attention_heads;
        let head_dim = h / num_heads;
        let scale = 1.0 / (head_dim as f32).sqrt();
        let eps = self.config.layer_norm_eps;
        let pad_idx = usize::try_from(self.config.pad_token_id).unwrap_or(1);

        // Pack only non-pad tokens across the batch so zero FLOPs are spent on padding positions.
        let mut offsets = Vec::with_capacity(batch_size + 1);
        offsets.push(0usize);
        for seq in &sequences {
            offsets.push(offsets.last().copied().unwrap_or(0) + seq.len());
        }
        let total_tokens = offsets.last().copied().unwrap_or(0);
        if total_tokens == 0 {
            return Err(AiError::Tokenizer("empty packed token batch".into()));
        }

        // Gather word + position + token_type(0) embeddings directly from mmap without touching the 768MB table!
        let word_emb_view = self
            .weights_mmap
            .get("roberta.embeddings.word_embeddings.weight")?;
        if word_emb_view.dtype() != candle_core::DType::F32.into() {
            return Err(AiError::InvalidResponse(format!(
                "expected F32 dtype for word_embeddings, got {:?}",
                word_emb_view.dtype()
            )));
        }
        let word_emb_bytes = word_emb_view.data();

        let pos_emb_view = self
            .weights_mmap
            .get("roberta.embeddings.position_embeddings.weight")?;
        if pos_emb_view.dtype() != candle_core::DType::F32.into() {
            return Err(AiError::InvalidResponse(format!(
                "expected F32 dtype for position_embeddings, got {:?}",
                pos_emb_view.dtype()
            )));
        }
        let pos_emb_bytes = pos_emb_view.data();

        let type_emb_view = self
            .weights_mmap
            .get("roberta.embeddings.token_type_embeddings.weight")?;
        if type_emb_view.dtype() != candle_core::DType::F32.into() {
            return Err(AiError::InvalidResponse(format!(
                "expected F32 dtype for token_type_embeddings, got {:?}",
                type_emb_view.dtype()
            )));
        }
        let type_emb_bytes = type_emb_view.data();
        let emb_ln_w =
            view_f32_tensor(&self.weights_mmap, "roberta.embeddings.LayerNorm.weight", h)?;
        let emb_ln_b = view_f32_tensor(&self.weights_mmap, "roberta.embeddings.LayerNorm.bias", h)?;

        let mut type0_row = vec![0.0_f32; h];
        read_embedding_row_le(type_emb_bytes, 0, h, &mut type0_row)?;

        let mut hidden = vec![0.0_f32; total_tokens * h];
        let mut cursor = 0usize;
        for seq in &sequences {
            for (pos_idx, &tok_id) in seq.iter().enumerate() {
                let row = &mut hidden[cursor * h..(cursor + 1) * h];
                row.copy_from_slice(&type0_row);
                read_embedding_row_le(word_emb_bytes, tok_id as usize, h, row)?;
                let xlm_pos = pad_idx + 1 + pos_idx;
                read_embedding_row_le(pos_emb_bytes, xlm_pos, h, row)?;
                cursor += 1;
            }
        }
        layer_norm_in_place(
            &mut hidden,
            h,
            emb_ln_w.as_slice(),
            emb_ln_b.as_slice(),
            eps,
        );

        if layers.is_empty() {
            // Degenerate 0-layer case: classify directly from CLS embeddings.
            let mut cls_only = vec![0.0_f32; batch_size * h];
            for b in 0..batch_size {
                let start_tok = offsets[b];
                cls_only[b * h..(b + 1) * h]
                    .copy_from_slice(&hidden[start_tok * h..(start_tok + 1) * h]);
            }
            return self.classify_cls_states(&cls_only, batch_size);
        }

        let mut q_buf = vec![0.0_f32; total_tokens * h];
        let mut k_buf = vec![0.0_f32; total_tokens * h];
        let mut v_buf = vec![0.0_f32; total_tokens * h];
        let mut ctx_buf = vec![0.0_f32; total_tokens * h];
        let mut proj_buf = vec![0.0_f32; total_tokens * h];
        let mut inter_buf = vec![0.0_f32; total_tokens * inter];
        let mut scores_scratch = Vec::with_capacity(self.max_seq_len);

        let last_layer_idx = layers.len() - 1;
        for (layer_idx, lw) in layers.iter().enumerate() {
            let is_last = layer_idx == last_layer_idx;

            #[allow(clippy::if_not_else)]
            if !is_last {
                linear_nt(
                    total_tokens,
                    h,
                    h,
                    &hidden,
                    lw.q_w.as_slice(),
                    lw.q_b.as_slice(),
                    &mut q_buf,
                )?;
                linear_nt(
                    total_tokens,
                    h,
                    h,
                    &hidden,
                    lw.k_w.as_slice(),
                    lw.k_b.as_slice(),
                    &mut k_buf,
                )?;
                linear_nt(
                    total_tokens,
                    h,
                    h,
                    &hidden,
                    lw.v_w.as_slice(),
                    lw.v_b.as_slice(),
                    &mut v_buf,
                )?;

                self_attention_multihead(
                    &offsets,
                    AttentionDims {
                        h,
                        num_heads,
                        head_dim,
                        scale,
                    },
                    &q_buf,
                    &k_buf,
                    &v_buf,
                    &mut ctx_buf,
                    &mut scores_scratch,
                )?;

                linear_nt(
                    total_tokens,
                    h,
                    h,
                    &ctx_buf,
                    lw.attn_out_w.as_slice(),
                    lw.attn_out_b.as_slice(),
                    &mut proj_buf,
                )?;
                for (dst, &res) in proj_buf.iter_mut().zip(hidden.iter()) {
                    *dst += res;
                }
                layer_norm_in_place(
                    &mut proj_buf,
                    h,
                    lw.attn_ln_w.as_slice(),
                    lw.attn_ln_b.as_slice(),
                    eps,
                );

                linear_nt(
                    total_tokens,
                    inter,
                    h,
                    &proj_buf,
                    lw.inter_w.as_slice(),
                    lw.inter_b.as_slice(),
                    &mut inter_buf,
                )?;
                apply_gelu_in_place(&mut inter_buf);

                linear_nt(
                    total_tokens,
                    h,
                    inter,
                    &inter_buf,
                    lw.out_w.as_slice(),
                    lw.out_b.as_slice(),
                    &mut hidden,
                )?;
                for (dst, &res) in hidden.iter_mut().zip(proj_buf.iter()) {
                    *dst += res;
                }
                layer_norm_in_place(
                    &mut hidden,
                    h,
                    lw.out_ln_w.as_slice(),
                    lw.out_ln_b.as_slice(),
                    eps,
                );
            } else {
                // Final layer: classifier head only reads token 0 (CLS) of each sequence!
                let mut cls_in = vec![0.0_f32; batch_size * h];
                for b in 0..batch_size {
                    let s_start = offsets[b];
                    cls_in[b * h..(b + 1) * h]
                        .copy_from_slice(&hidden[s_start * h..(s_start + 1) * h]);
                }

                let mut cls_q = vec![0.0_f32; batch_size * h];
                linear_nt(
                    batch_size,
                    h,
                    h,
                    &cls_in,
                    lw.q_w.as_slice(),
                    lw.q_b.as_slice(),
                    &mut cls_q,
                )?;
                linear_nt(
                    total_tokens,
                    h,
                    h,
                    &hidden,
                    lw.k_w.as_slice(),
                    lw.k_b.as_slice(),
                    &mut k_buf,
                )?;
                linear_nt(
                    total_tokens,
                    h,
                    h,
                    &hidden,
                    lw.v_w.as_slice(),
                    lw.v_b.as_slice(),
                    &mut v_buf,
                )?;

                let mut cls_ctx = vec![0.0_f32; batch_size * h];
                for b in 0..batch_size {
                    let s_start = offsets[b];
                    let seq_len = offsets[b + 1] - s_start;
                    scores_scratch.resize(seq_len, 0.0);

                    for head in 0..num_heads {
                        let hd_off = head * head_dim;
                        let q_slice = &cls_q[b * h + hd_off..b * h + hd_off + head_dim];
                        let mut max_s = f32::NEG_INFINITY;
                        for kj in 0..seq_len {
                            let k_slice = &k_buf[(s_start + kj) * h + hd_off
                                ..(s_start + kj) * h + hd_off + head_dim];
                            let mut dot = 0.0_f32;
                            for d in 0..head_dim {
                                dot += q_slice[d] * k_slice[d];
                            }
                            let s = dot * scale;
                            scores_scratch[kj] = s;
                            if s > max_s {
                                max_s = s;
                            }
                        }
                        let mut sum_exp = 0.0_f32;
                        for s in &mut scores_scratch {
                            *s = (*s - max_s).exp();
                            sum_exp += *s;
                        }
                        if sum_exp <= 0.0 || !sum_exp.is_finite() {
                            return Err(AiError::InvalidResponse(
                                "non-finite or non-positive CLS softmax denominator".into(),
                            ));
                        }
                        let inv_sum = 1.0 / sum_exp;
                        let out_slice = &mut cls_ctx[b * h + hd_off..b * h + hd_off + head_dim];
                        for (kj, &prob) in scores_scratch.iter().enumerate() {
                            let weight = prob * inv_sum;
                            let v_slice = &v_buf[(s_start + kj) * h + hd_off
                                ..(s_start + kj) * h + hd_off + head_dim];
                            for d in 0..head_dim {
                                out_slice[d] += weight * v_slice[d];
                            }
                        }
                    }
                }

                let mut cls_attn = vec![0.0_f32; batch_size * h];
                linear_nt(
                    batch_size,
                    h,
                    h,
                    &cls_ctx,
                    lw.attn_out_w.as_slice(),
                    lw.attn_out_b.as_slice(),
                    &mut cls_attn,
                )?;
                for (dst, &res) in cls_attn.iter_mut().zip(cls_in.iter()) {
                    *dst += res;
                }
                layer_norm_in_place(
                    &mut cls_attn,
                    h,
                    lw.attn_ln_w.as_slice(),
                    lw.attn_ln_b.as_slice(),
                    eps,
                );

                let mut cls_inter = vec![0.0_f32; batch_size * inter];
                linear_nt(
                    batch_size,
                    inter,
                    h,
                    &cls_attn,
                    lw.inter_w.as_slice(),
                    lw.inter_b.as_slice(),
                    &mut cls_inter,
                )?;
                apply_gelu_in_place(&mut cls_inter);

                let mut cls_out = vec![0.0_f32; batch_size * h];
                linear_nt(
                    batch_size,
                    h,
                    inter,
                    &cls_inter,
                    lw.out_w.as_slice(),
                    lw.out_b.as_slice(),
                    &mut cls_out,
                )?;
                for (dst, &res) in cls_out.iter_mut().zip(cls_attn.iter()) {
                    *dst += res;
                }
                layer_norm_in_place(
                    &mut cls_out,
                    h,
                    lw.out_ln_w.as_slice(),
                    lw.out_ln_b.as_slice(),
                    eps,
                );

                return self.classify_cls_states(&cls_out, batch_size);
            }
        }

        unreachable!("non-empty layers returns from final-layer branch")
    }

    fn classify_cls_states(
        &self,
        cls_states: &[f32],
        batch_size: usize,
    ) -> Result<Vec<f32>, AiError> {
        let h = self.config.hidden_size;
        let dense_w = view_f32_tensor(&self.weights_mmap, "classifier.dense.weight", h * h)?;
        let dense_b = view_f32_tensor(&self.weights_mmap, "classifier.dense.bias", h)?;
        let out_w = view_f32_tensor(&self.weights_mmap, "classifier.out_proj.weight", h)?;
        let out_b = view_f32_tensor(&self.weights_mmap, "classifier.out_proj.bias", 1)?;

        let mut pooled = vec![0.0_f32; batch_size * h];
        linear_nt(
            batch_size,
            h,
            h,
            cls_states,
            dense_w.as_slice(),
            dense_b.as_slice(),
            &mut pooled,
        )?;
        for x in &mut pooled {
            *x = x.tanh();
        }

        let mut logits = vec![0.0_f32; batch_size];
        linear_nt(
            batch_size,
            1,
            h,
            &pooled,
            out_w.as_slice(),
            out_b.as_slice(),
            &mut logits,
        )?;
        Ok(logits)
    }
}

impl CrossEncoderReranker for CandleCrossEncoderReranker {
    fn model_id(&self) -> &str {
        &self.model_id
    }

    fn score_pairs(&self, pairs: &[(&str, &str)]) -> Result<Vec<f32>, AiError> {
        let logits = self.logits_for_pairs(pairs)?;
        Ok(logits.into_iter().map(sigmoid_f32).collect())
    }
}

pub fn cached_local_reranker(
    cache_dir: &Path,
    allow_download: bool,
) -> Result<Arc<CandleCrossEncoderReranker>, AiError> {
    cached_local_reranker_with_max_seq_len(cache_dir, allow_download, DEFAULT_RERANK_MAX_SEQ_LEN)
}

pub fn cached_local_reranker_with_max_seq_len(
    cache_dir: &Path,
    allow_download: bool,
    max_seq_len: usize,
) -> Result<Arc<CandleCrossEncoderReranker>, AiError> {
    let map_mutex = RERANKER_CACHE.get_or_init(|| Mutex::new(BTreeMap::new()));
    let key = (cache_dir.to_path_buf(), max_seq_len);

    {
        let guard = map_mutex
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(existing) = guard.get(&key) {
            return Ok(Arc::clone(existing));
        }
    }

    let loaded = if allow_download {
        CandleCrossEncoderReranker::from_cache_with_max_seq_len(cache_dir, max_seq_len)?
    } else {
        CandleCrossEncoderReranker::from_cached_only_with_max_seq_len(cache_dir, max_seq_len)?
    };
    let arc = Arc::new(loaded);

    let mut guard = map_mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let entry = guard.entry(key).or_insert_with(|| Arc::clone(&arc));
    Ok(Arc::clone(entry))
}

pub fn format_entry_for_reranker(entry: &Entry) -> String {
    format!("{}: {}", entry.title, entry.body)
}

pub fn rerank_entries_with_cross_encoder(
    reranker: &dyn CrossEncoderReranker,
    query: &str,
    candidates: &[Entry],
    max_results: usize,
    candidate_window: usize,
    min_prob: f32,
) -> Result<(Vec<ScoredCandidateId>, DecisionCallStats), AiError> {
    if candidates.is_empty() || max_results == 0 || query.trim().is_empty() {
        return Ok((Vec::new(), DecisionCallStats::default()));
    }

    let started = Instant::now();
    let window = candidate_window.max(1);
    let capped: Vec<&Entry> = candidates.iter().take(window).collect();
    let formatted_docs: Vec<String> = capped
        .iter()
        .map(|entry| format_entry_for_reranker(entry))
        .collect();
    let pairs: Vec<(&str, &str)> = formatted_docs
        .iter()
        .map(|doc| (query, doc.as_str()))
        .collect();

    let probs = reranker.score_pairs(&pairs)?;
    let latency_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);

    let mut ranked: Vec<(usize, ScoredCandidateId)> = capped
        .iter()
        .enumerate()
        .zip(probs)
        .map(|((idx, entry), prob)| {
            let clamped = prob.clamp(1e-7, 1.0 - 1e-7);
            let approx_logit = (clamped / (1.0 - clamped)).ln();
            (
                idx,
                ScoredCandidateId {
                    id: entry.id.clone(),
                    logit: approx_logit,
                    prob,
                },
            )
        })
        .collect();

    ranked.sort_by(|a, b| b.1.prob.total_cmp(&a.1.prob).then_with(|| a.0.cmp(&b.0)));

    let passing: Vec<ScoredCandidateId> = ranked
        .iter()
        .filter(|(_, item)| item.prob >= min_prob)
        .take(max_results)
        .map(|(_, item)| item.clone())
        .collect();

    let selected = if passing.is_empty() {
        // Keep at least the single highest-scoring candidate rather than padding irrelevant distractors.
        ranked.into_iter().take(1).map(|(_, item)| item).collect()
    } else {
        passing
    };

    let stats = DecisionCallStats {
        provider: "candle-local".to_string(),
        model: reranker.model_id().to_string(),
        latency_ms,
        input_tokens: 0,
        cost_usd: 0.0,
    };

    Ok((selected, stats))
}

#[cfg(test)]
mod tests {
    use std::io::Read;
    use std::net::TcpListener;
    use std::thread;

    use candle_nn::VarBuilder;
    use candle_transformers::models::xlm_roberta::XLMRobertaForSequenceClassification;
    use fc_core::{Authority, EntryKind, EntryStatus, RuleEffect, ScopeKind, ScopeRef};
    use serde_json::json;
    use tempfile::TempDir;

    use super::*;

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    fn sample_entry(id: &str, title: &str, body: &str, tags: &[&str]) -> Entry {
        Entry {
            id: id.to_string(),
            scope: ScopeRef {
                kind: ScopeKind::Project,
                id: "test-proj".to_string(),
            },
            kind: EntryKind::Fact,
            status: EntryStatus::Active,
            authority: Authority::AgentObserved,
            title: title.to_string(),
            body: body.to_string(),
            source_quote: None,
            rule_effect: RuleEffect::Guide,
            freeze_paths: false,
            release_when: None,
            always_include: false,
            tags: tags.iter().map(|s| (*s).to_string()).collect(),
            anchors: Vec::new(),
            links: Vec::new(),
            supersedes_id: None,
            open_decision: false,
            created_at: "2026-12-06T00:00:00Z".to_string(),
            updated_at: "2026-12-06T00:00:00Z".to_string(),
        }
    }

    fn write_synthetic_xlm_roberta_fixture(cache_dir: &Path) -> TestResult {
        let files = bge_reranker_base_model_files(cache_dir);
        if let Some(parent) = files.config_path.parent() {
            fs::create_dir_all(parent)?;
        }

        let vocab_size = 16usize;
        let hidden = 8usize;
        let intermediate = 16usize;
        let max_pos = 64usize;
        let layers = 2usize;

        let cfg = json!({
            "attention_probs_dropout_prob": 0.0,
            "bos_token_id": 0,
            "eos_token_id": 2,
            "hidden_act": "gelu",
            "hidden_dropout_prob": 0.0,
            "hidden_size": hidden,
            "intermediate_size": intermediate,
            "layer_norm_eps": 1e-5,
            "max_position_embeddings": max_pos,
            "model_type": "xlm-roberta",
            "num_attention_heads": 2,
            "num_hidden_layers": layers,
            "pad_token_id": 1,
            "position_embedding_type": "absolute",
            "type_vocab_size": 1,
            "vocab_size": vocab_size
        });
        fs::write(&files.config_path, serde_json::to_vec_pretty(&cfg)?)?;

        let tok_json = json!({
            "version": "1.0",
            "truncation": null,
            "padding": null,
            "added_tokens": [
                { "id": 0, "content": "<s>", "single_word": false, "lstrip": false, "rstrip": false, "normalized": false, "special": true },
                { "id": 1, "content": "<pad>", "single_word": false, "lstrip": false, "rstrip": false, "normalized": false, "special": true },
                { "id": 2, "content": "</s>", "single_word": false, "lstrip": false, "rstrip": false, "normalized": false, "special": true },
                { "id": 3, "content": "<unk>", "single_word": false, "lstrip": false, "rstrip": false, "normalized": false, "special": true }
            ],
            "normalizer": {
                "type": "Sequence",
                "normalizers": [
                    { "type": "Replace", "pattern": { "Regex": " {2,}" }, "content": " " }
                ]
            },
            "pre_tokenizer": {
                "type": "Metaspace",
                "replacement": "▁",
                "add_prefix_space": true
            },
            "post_processor": {
                "type": "TemplateProcessing",
                "single": [
                    { "SpecialToken": { "id": "<s>", "type_id": 0 } },
                    { "Sequence": { "id": "A", "type_id": 0 } },
                    { "SpecialToken": { "id": "</s>", "type_id": 0 } }
                ],
                "pair": [
                    { "SpecialToken": { "id": "<s>", "type_id": 0 } },
                    { "Sequence": { "id": "A", "type_id": 0 } },
                    { "SpecialToken": { "id": "</s>", "type_id": 0 } },
                    { "SpecialToken": { "id": "</s>", "type_id": 0 } },
                    { "Sequence": { "id": "B", "type_id": 0 } },
                    { "SpecialToken": { "id": "</s>", "type_id": 0 } }
                ],
                "special_tokens": {
                    "<s>": { "id": "<s>", "ids": [0], "tokens": ["<s>"] },
                    "</s>": { "id": "</s>", "ids": [2], "tokens": ["</s>"] }
                }
            },
            "decoder": null,
            "model": {
                "type": "Unigram",
                "unk_id": 3,
                "vocab": [
                    ["<s>", 0.0],
                    ["<pad>", 0.0],
                    ["</s>", 0.0],
                    ["<unk>", 0.0],
                    ["▁", -2.0],
                    ["▁sqlite", -1.1],
                    ["▁wal", -1.2],
                    ["▁lock", -1.3],
                    ["▁busy", -1.4],
                    ["▁timeout", -1.5],
                    ["▁sourdough", -1.6],
                    ["▁bread", -1.7],
                    ["▁linen", -1.8],
                    ["▁shirt", -1.9],
                    [":", -2.5],
                    ["<mask>", 0.0]
                ],
                "byte_fallback": false
            }
        });
        fs::write(&files.tokenizer_path, serde_json::to_vec_pretty(&tok_json)?)?;

        let dev = Device::Cpu;
        let mut tensors: HashMap<String, Tensor> = HashMap::new();

        let mut word_emb = vec![0.0_f32; vocab_size * hidden];
        word_emb[0] = 0.1;
        word_emb[1] = -0.1;
        for tok_id in 5..=9 {
            word_emb[tok_id * hidden] = 3.0;
            word_emb[tok_id * hidden + 1] = -3.0;
            word_emb[tok_id * hidden + 2] = 0.35 * (tok_id as f32);
        }
        for tok_id in 10..=13 {
            word_emb[tok_id * hidden] = -3.0;
            word_emb[tok_id * hidden + 1] = 3.0;
            word_emb[tok_id * hidden + 3] = -0.25 * (tok_id as f32);
        }
        tensors.insert(
            "roberta.embeddings.word_embeddings.weight".into(),
            Tensor::from_vec(word_emb, (vocab_size, hidden), &dev)?,
        );
        let pos_emb: Vec<f32> = (0..max_pos * hidden)
            .map(|i| ((i % 11) as f32 - 5.0) * 0.01)
            .collect();
        tensors.insert(
            "roberta.embeddings.position_embeddings.weight".into(),
            Tensor::from_vec(pos_emb, (max_pos, hidden), &dev)?,
        );
        tensors.insert(
            "roberta.embeddings.token_type_embeddings.weight".into(),
            Tensor::zeros((1, hidden), DType::F32, &dev)?,
        );
        tensors.insert(
            "roberta.embeddings.LayerNorm.weight".into(),
            Tensor::ones((hidden,), DType::F32, &dev)?,
        );
        tensors.insert(
            "roberta.embeddings.LayerNorm.bias".into(),
            Tensor::zeros((hidden,), DType::F32, &dev)?,
        );

        let mut eye = vec![0.0_f32; hidden * hidden];
        for d in 0..hidden {
            eye[d * hidden + d] = 1.0;
        }
        for layer_idx in 0..layers {
            let pfx = format!("roberta.encoder.layer.{layer_idx}");
            let qk_vals: Vec<f32> = (0..hidden * hidden)
                .map(|i| ((i + layer_idx) % 7) as f32 * 0.02 - 0.06)
                .collect();
            for sub in ["query", "key"] {
                tensors.insert(
                    format!("{pfx}.attention.self.{sub}.weight"),
                    Tensor::from_vec(qk_vals.clone(), (hidden, hidden), &dev)?,
                );
                tensors.insert(
                    format!("{pfx}.attention.self.{sub}.bias"),
                    Tensor::zeros((hidden,), DType::F32, &dev)?,
                );
            }
            tensors.insert(
                format!("{pfx}.attention.self.value.weight"),
                Tensor::from_vec(eye.clone(), (hidden, hidden), &dev)?,
            );
            tensors.insert(
                format!("{pfx}.attention.self.value.bias"),
                Tensor::zeros((hidden,), DType::F32, &dev)?,
            );
            tensors.insert(
                format!("{pfx}.attention.output.dense.weight"),
                Tensor::from_vec(eye.clone(), (hidden, hidden), &dev)?,
            );
            tensors.insert(
                format!("{pfx}.attention.output.dense.bias"),
                Tensor::zeros((hidden,), DType::F32, &dev)?,
            );
            tensors.insert(
                format!("{pfx}.attention.output.LayerNorm.weight"),
                Tensor::ones((hidden,), DType::F32, &dev)?,
            );
            tensors.insert(
                format!("{pfx}.attention.output.LayerNorm.bias"),
                Tensor::zeros((hidden,), DType::F32, &dev)?,
            );
            let inter_w: Vec<f32> = (0..intermediate * hidden)
                .map(|i| ((i % 5) as f32 - 2.0) * 0.05)
                .collect();
            let out_w: Vec<f32> = (0..hidden * intermediate)
                .map(|i| ((i % 5) as f32 - 2.0) * 0.04)
                .collect();
            tensors.insert(
                format!("{pfx}.intermediate.dense.weight"),
                Tensor::from_vec(inter_w, (intermediate, hidden), &dev)?,
            );
            tensors.insert(
                format!("{pfx}.intermediate.dense.bias"),
                Tensor::zeros((intermediate,), DType::F32, &dev)?,
            );
            tensors.insert(
                format!("{pfx}.output.dense.weight"),
                Tensor::from_vec(out_w, (hidden, intermediate), &dev)?,
            );
            tensors.insert(
                format!("{pfx}.output.dense.bias"),
                Tensor::zeros((hidden,), DType::F32, &dev)?,
            );
            tensors.insert(
                format!("{pfx}.output.LayerNorm.weight"),
                Tensor::ones((hidden,), DType::F32, &dev)?,
            );
            tensors.insert(
                format!("{pfx}.output.LayerNorm.bias"),
                Tensor::zeros((hidden,), DType::F32, &dev)?,
            );
        }

        tensors.insert(
            "classifier.dense.weight".into(),
            Tensor::from_vec(eye, (hidden, hidden), &dev)?,
        );
        tensors.insert(
            "classifier.dense.bias".into(),
            Tensor::zeros((hidden,), DType::F32, &dev)?,
        );
        let mut cls_out_w = vec![0.0_f32; hidden];
        cls_out_w[0] = 12.0;
        cls_out_w[1] = -12.0;
        tensors.insert(
            "classifier.out_proj.weight".into(),
            Tensor::from_vec(cls_out_w, (1, hidden), &dev)?,
        );
        tensors.insert(
            "classifier.out_proj.bias".into(),
            Tensor::from_vec(vec![-21.3_f32], (1,), &dev)?,
        );

        candle_core::safetensors::save(&tensors, &files.weights_path)?;
        Ok(())
    }

    #[test]
    fn fast_packed_xlm_roberta_matches_candle_reference_and_filters_distractors() -> TestResult {
        let tmp = TempDir::new()?;
        assert!(!is_bge_reranker_base_cached(tmp.path()));
        assert!(CandleCrossEncoderReranker::from_cached_only(tmp.path()).is_err());

        write_synthetic_xlm_roberta_fixture(tmp.path())?;
        assert!(is_bge_reranker_base_cached(tmp.path()));

        let started = Instant::now();
        let reranker = cached_local_reranker(tmp.path(), false)?;
        let reranker_again = cached_local_reranker(tmp.path(), false)?;
        assert!(Arc::ptr_eq(&reranker, &reranker_again));
        assert_eq!(reranker.model_id(), BGE_RERANKER_BASE_MODEL_ID);
        assert!(
            fast_unigram_sidecar_path(&bge_reranker_base_model_files(tmp.path()).tokenizer_path)
                .is_file()
        );

        // Verify numerical equivalence (<1e-4 logit error) against candle-transformers reference model!
        let files = bge_reranker_base_model_files(tmp.path());
        let cfg: XLMRobertaConfig = serde_json::from_slice(&fs::read(&files.config_path)?)?;
        let mut hf_tok = Tokenizer::from_file(&files.tokenizer_path).map_err(|e| e.to_string())?;
        hf_tok.with_padding(Some(PaddingParams {
            strategy: PaddingStrategy::BatchLongest,
            direction: PaddingDirection::Right,
            pad_to_multiple_of: None,
            pad_id: cfg.pad_token_id,
            pad_type_id: 0,
            pad_token: "<pad>".into(),
        }));
        let pairs = [
            ("sqlite lock busy", "sqlite wal lock busy timeout"),
            ("sqlite lock busy", "sourdough bread"),
            ("sqlite lock busy", "linen shirt"),
        ];
        let encs = hf_tok
            .encode_batch(pairs.to_vec(), true)
            .map_err(|e| e.to_string())?;
        let bsz = encs.len();
        let slen = encs[0].get_ids().len();
        let mut ids = Vec::new();
        let mut mask = Vec::new();
        let mut tids = Vec::new();
        for e in &encs {
            ids.extend_from_slice(e.get_ids());
            mask.extend_from_slice(e.get_attention_mask());
            tids.extend_from_slice(e.get_type_ids());
        }
        let dev = Device::Cpu;
        // SAFETY: Test safetensors fixture is immutable in `TempDir`.
        let vb = unsafe {
            VarBuilder::from_mmaped_safetensors(
                std::slice::from_ref(&files.weights_path),
                DType::F32,
                &dev,
            )?
        };
        let ref_model = XLMRobertaForSequenceClassification::new(1, &cfg, vb)?;
        let ref_logits = ref_model
            .forward(
                &Tensor::from_vec(ids, (bsz, slen), &dev)?,
                &Tensor::from_vec(mask, (bsz, slen), &dev)?,
                &Tensor::from_vec(tids, (bsz, slen), &dev)?,
            )?
            .squeeze(1)?
            .to_vec1::<f32>()?;

        let fast_logits = reranker.logits_for_pairs(&pairs)?;
        for (idx, (&got, &expected)) in fast_logits.iter().zip(ref_logits.iter()).enumerate() {
            let err = (got - expected).abs();
            assert!(
                err < 1e-4,
                "pair {idx} logit mismatch: fast={got} vs candle_ref={expected} (err={err})"
            );
        }

        let candidates = vec![
            sample_entry("dist-bread", "sourdough", "sourdough bread", &[]),
            sample_entry(
                "target-sqlite",
                "sqlite",
                "sqlite wal lock busy timeout",
                &[],
            ),
            sample_entry("dist-linen", "linen", "linen shirt", &[]),
        ];

        let (selected, stats) = rerank_entries_with_cross_encoder(
            reranker.as_ref(),
            "sqlite lock busy",
            &candidates,
            5,
            6,
            0.50,
        )?;
        let elapsed_ms = started.elapsed().as_millis();
        assert!(
            elapsed_ms < 250,
            "synthetic cross-encoder test should run in <250ms, took {elapsed_ms}ms"
        );
        assert_eq!(stats.provider, "candle-local");
        assert_eq!(
            selected.len(),
            1,
            "distractors below min_prob must be dropped: {selected:?}"
        );
        assert_eq!(selected[0].id, "target-sqlite");
        assert!(selected[0].prob > 0.80);

        let (fallback_one, _) = rerank_entries_with_cross_encoder(
            reranker.as_ref(),
            "sqlite lock busy",
            &candidates,
            5,
            6,
            0.999_999,
        )?;
        assert_eq!(fallback_one.len(), 1);
        assert_eq!(fallback_one[0].id, "target-sqlite");

        Ok(())
    }

    #[test]
    fn atomic_reranker_cache_download_writes_and_reuses_offline() -> TestResult {
        let listener = TcpListener::bind("127.0.0.1:0")?;
        let addr = listener.local_addr()?;
        let base_url = format!("http://{addr}");

        let server = thread::spawn(move || {
            for _ in 0..3 {
                if let Ok((mut stream, _)) = listener.accept() {
                    let mut buf = [0u8; 1024];
                    let n = stream.read(&mut buf).unwrap_or(0);
                    let req = String::from_utf8_lossy(&buf[..n]);
                    let payload = if req.contains("config.json") {
                        r#"{"vocab_size":32}"#
                    } else if req.contains("tokenizer.json") {
                        r#"{"version":"1.0"}"#
                    } else {
                        "SAFETENSORS_STUB"
                    };
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{payload}",
                        payload.len()
                    );
                    let _ = stream.write_all(resp.as_bytes());
                }
            }
        });

        let tmp = TempDir::new()?;
        assert!(!is_bge_reranker_base_cached(tmp.path()));
        let files = ensure_bge_reranker_base_cached_with_base_url(tmp.path(), &base_url)?;
        server.join().map_err(|_| "mock server panicked")?;

        assert!(is_bge_reranker_base_cached(tmp.path()));
        assert!(files.config_path.is_file());
        assert!(files.tokenizer_path.is_file());
        assert!(files.weights_path.is_file());

        let cached =
            ensure_bge_reranker_base_cached_with_base_url(tmp.path(), "http://127.0.0.1:9")?;
        assert_eq!(files, cached);
        Ok(())
    }

    #[test]
    fn live_bge_reranker_latency_breakdown_when_cached() -> TestResult {
        let Some(home) = std::env::var_os("HOME") else {
            return Ok(());
        };
        let cache_dir = PathBuf::from(home).join(".agents").join("fireclick");
        if !is_bge_reranker_base_cached(&cache_dir) {
            return Ok(());
        }
        let t_load0 = Instant::now();
        let reranker = CandleCrossEncoderReranker::from_cached_only(&cache_dir)?;
        let load_ms = t_load0.elapsed().as_secs_f64() * 1000.0;

        let pairs = [
            (
                "avoid database locked errors when multiple hook processes write concurrently",
                "SQLite concurrency pragmas: WAL mode + 5000ms busy_timeout: Open every rusqlite connection with PRAGMA journal_mode = WAL, PRAGMA synchronous = NORMAL, and busy_timeout(5000ms) so parallel hook processes never fail with SQLITE_BUSY.",
            ),
            (
                "avoid database locked errors when multiple hook processes write concurrently",
                "Backend connection pool sizing note #1: Read-only worker threads share bounded channel queues of depth 32 during batch indexing.",
            ),
            (
                "avoid database locked errors when multiple hook processes write concurrently",
                "Preheat Dutch oven dry for 35 minutes at 245C before sourdough load: Thermal mass equilibrium requires a full 35-minute preheat; score and load with two ice cubes for oven spring.",
            ),
            (
                "avoid database locked errors when multiple hook processes write concurrently",
                "Health-check auto-heal uses exponential backoff capped at 300s: Restart probes wait min(300, 5 * 2^attempt) seconds with 20% full jitter to avoid restart storms during upstream outages.",
            ),
            (
                "avoid database locked errors when multiple hook processes write concurrently",
                "Incubate L. reuteri dairy batches at 37C for 36h with potato starch or inulin: Hold water bath steady at 37C (99F) for 36 hours; exceeding 43C destroys live colony counts and causes whey separation.",
            ),
        ];

        // Compare FastUnigramTokenizer IDs against HuggingFace Tokenizer::from_file!
        let files = bge_reranker_base_model_files(&cache_dir);
        let hf_tok = Tokenizer::from_file(&files.tokenizer_path).map_err(|e| e.to_string())?;
        let hf_enc0 = hf_tok.encode(pairs[0], true).map_err(|e| e.to_string())?;
        let fast_seqs = reranker.tokenizer.encode_unpadded_batch(&pairs[..1])?;
        println!(
            "HF ids ({}): {:?}\nFast ids ({}): {:?}",
            hf_enc0.get_ids().len(),
            hf_enc0.get_ids(),
            fast_seqs[0].len(),
            fast_seqs[0]
        );

        let t1 = Instant::now();
        let logits1 = reranker.logits_for_pairs(&pairs)?;
        let cold_fwd_ms = t1.elapsed().as_secs_f64() * 1000.0;

        let t2 = Instant::now();
        let logits2 = reranker.logits_for_pairs(&pairs)?;
        let warm_fwd_ms = t2.elapsed().as_secs_f64() * 1000.0;

        let probs1: Vec<f32> = logits1.iter().copied().map(sigmoid_f32).collect();
        println!(
            "[live bge-reranker-base] load={load_ms:.2}ms cold_fwd={cold_fwd_ms:.2}ms warm_fwd={warm_fwd_ms:.2}ms\nlogits={logits1:?}\nprobs={probs1:?}"
        );
        assert_eq!(hf_enc0.get_ids(), fast_seqs[0].as_slice());
        assert_eq!(logits1, logits2);
        assert!(
            logits1[0] > logits1[1] + 4.0,
            "expected strong margin, got {logits1:?}"
        );
        assert!(probs1[0] > DEFAULT_LOCAL_RERANK_MIN_PROB);
        assert!(probs1[2] < DEFAULT_LOCAL_RERANK_MIN_PROB);
        Ok(())
    }
}
