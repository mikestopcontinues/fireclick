use fs_err::{self as fs, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use candle_core::{Device, Tensor};
use candle_nn::VarBuilder;
use candle_transformers::models::bert::{BertModel, Config as BertConfig, DTYPE};
use reqwest::Client;
use serde::{Deserialize, Serialize};
use tokenizers::{
    PaddingDirection, PaddingParams, PaddingStrategy, Tokenizer, TruncationDirection,
    TruncationParams, TruncationStrategy,
};

use crate::http::{block_on_io, build_http_client, read_response_bytes_limited};
use crate::{AiError, redact_url_secrets};

pub const BGE_SMALL_MODEL_ID: &str = "BAAI/bge-small-en-v1.5";
pub const BGE_SMALL_HF_BASE_URL: &str =
    "https://huggingface.co/BAAI/bge-small-en-v1.5/resolve/main";
pub const DETERMINISTIC_MODEL_ID: &str = "deterministic-384";
pub const DEFAULT_EMBED_DIM: usize = 384;
const BGE_MAX_SEQ_LEN: usize = 512;
const BGE_BATCH_CHUNK_SIZE: usize = 64;

static TMP_COUNTER: AtomicU64 = AtomicU64::new(1);

pub trait Embedder: Send + Sync {
    fn model_id(&self) -> &str;
    fn dim(&self) -> usize;
    fn embed_batch(&self, texts: &[&str]) -> Result<Vec<Vec<f32>>, AiError>;

    fn embed_one(&self, text: &str) -> Result<Vec<f32>, AiError> {
        let mut out = self.embed_batch(&[text])?;
        out.pop()
            .ok_or_else(|| AiError::InvalidResponse("embed_batch returned empty output".into()))
    }
}

pub fn l2_normalize(v: &mut [f32]) {
    let norm_sq: f64 = v.iter().map(|&x| f64::from(x) * f64::from(x)).sum();
    let norm = norm_sq.sqrt();
    if norm > 1e-12 {
        let inv = (1.0 / norm) as f32;
        for x in v.iter_mut() {
            *x *= inv;
        }
    }
}

pub fn cosine_similarity(a: &[f32], b: &[f32]) -> f32 {
    if a.is_empty() || a.len() != b.len() {
        return 0.0;
    }
    let mut dot = 0.0_f64;
    let mut norm_a = 0.0_f64;
    let mut norm_b = 0.0_f64;
    for (&x, &y) in a.iter().zip(b.iter()) {
        let xf = f64::from(x);
        let yf = f64::from(y);
        dot += xf * yf;
        norm_a += xf * xf;
        norm_b += yf * yf;
    }
    let denom = norm_a.sqrt() * norm_b.sqrt();
    if denom <= 1e-12 {
        0.0
    } else {
        (dot / denom).clamp(-1.0, 1.0) as f32
    }
}

pub fn encode_f32_le(v: &[f32]) -> Vec<u8> {
    let mut out = Vec::with_capacity(v.len() * 4);
    for &x in v {
        out.extend_from_slice(&x.to_le_bytes());
    }
    out
}

pub fn decode_f32_le(bytes: &[u8]) -> Vec<f32> {
    let (chunks, _) = bytes.as_chunks::<4>();
    let mut out = Vec::with_capacity(chunks.len());
    for &chunk in chunks {
        out.push(f32::from_le_bytes(chunk));
    }
    out
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelFiles {
    pub config_path: PathBuf,
    pub tokenizer_path: PathBuf,
    pub weights_path: PathBuf,
}

pub fn bge_small_model_files(cache_dir: &Path) -> ModelFiles {
    let dir = cache_dir.join("models").join("bge-small-en-v1.5");
    ModelFiles {
        config_path: dir.join("config.json"),
        tokenizer_path: dir.join("tokenizer.json"),
        weights_path: dir.join("model.safetensors"),
    }
}

fn non_empty_file(path: &Path) -> bool {
    fs::metadata(path).is_ok_and(|m| m.is_file() && m.len() > 0)
}

pub fn is_bge_small_cached(cache_dir: &Path) -> bool {
    let files = bge_small_model_files(cache_dir);
    non_empty_file(&files.config_path)
        && non_empty_file(&files.tokenizer_path)
        && non_empty_file(&files.weights_path)
}

pub fn ensure_bge_small_cached(cache_dir: &Path) -> Result<ModelFiles, AiError> {
    ensure_bge_small_cached_with_base_url(cache_dir, BGE_SMALL_HF_BASE_URL)
}

pub fn ensure_bge_small_cached_with_base_url(
    cache_dir: &Path,
    base_url: &str,
) -> Result<ModelFiles, AiError> {
    let files = bge_small_model_files(cache_dir);
    let model_dir = cache_dir.join("models").join("bge-small-en-v1.5");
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

    if missing.is_empty() {
        return Ok(files);
    }

    let client = build_http_client(Duration::from_secs(15), Duration::from_secs(240));

    let trimmed = base_url.trim_end_matches('/');
    for (file_name, dest_path) in missing {
        let url = format!("{trimmed}/{file_name}");
        download_file_atomic(&client, &url, &model_dir, file_name, dest_path)?;
    }

    Ok(files)
}

fn download_file_atomic(
    client: &Client,
    url: &str,
    dir: &Path,
    file_name: &str,
    dest_path: &Path,
) -> Result<(), AiError> {
    let seq = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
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

pub struct CandleBertEmbedder {
    model: BertModel,
    tokenizer: Tokenizer,
    device: Device,
    dim: usize,
    model_id: String,
}

impl CandleBertEmbedder {
    pub fn from_cache(cache_dir: &Path) -> Result<Self, AiError> {
        let files = ensure_bge_small_cached(cache_dir)?;
        Self::from_files(&files)
    }

    pub fn from_cached_only(cache_dir: &Path) -> Result<Self, AiError> {
        if !is_bge_small_cached(cache_dir) {
            return Err(AiError::Config(format!(
                "{BGE_SMALL_MODEL_ID} weights are not cached under {}",
                cache_dir.display()
            )));
        }
        let files = bge_small_model_files(cache_dir);
        Self::from_files(&files)
    }

    pub fn from_files(files: &ModelFiles) -> Result<Self, AiError> {
        let config_bytes = fs::read(&files.config_path)?;
        let config: BertConfig = serde_json::from_slice(&config_bytes)?;

        let mut tokenizer = Tokenizer::from_file(&files.tokenizer_path)
            .map_err(|e| AiError::Tokenizer(e.to_string()))?;

        let max_len = config.max_position_embeddings.clamp(1, BGE_MAX_SEQ_LEN);
        tokenizer
            .with_truncation(Some(TruncationParams {
                max_length: max_len,
                strategy: TruncationStrategy::LongestFirst,
                stride: 0,
                direction: TruncationDirection::Right,
            }))
            .map_err(|e| AiError::Tokenizer(e.to_string()))?;

        let pad_id = u32::try_from(config.pad_token_id).unwrap_or(0);
        let pad_token = tokenizer
            .id_to_token(pad_id)
            .unwrap_or_else(|| "[PAD]".to_string());
        tokenizer.with_padding(Some(PaddingParams {
            strategy: PaddingStrategy::BatchLongest,
            direction: PaddingDirection::Right,
            pad_to_multiple_of: None,
            pad_id,
            pad_type_id: 0,
            pad_token,
        }));

        let device = Device::Cpu;
        // SAFETY: Model weights are written via atomic temp-file rename and remain immutable on disk.
        let vb = unsafe {
            VarBuilder::from_mmaped_safetensors(
                std::slice::from_ref(&files.weights_path),
                DTYPE,
                &device,
            )?
        };
        let model = BertModel::load(vb, &config)?;

        Ok(Self {
            model,
            tokenizer,
            device,
            dim: config.hidden_size,
            model_id: BGE_SMALL_MODEL_ID.to_string(),
        })
    }

    fn embed_chunk(&self, chunk: &[&str]) -> Result<Vec<Vec<f32>>, AiError> {
        if chunk.is_empty() {
            return Ok(Vec::new());
        }
        let encodings = self
            .tokenizer
            .encode_batch(chunk.to_vec(), true)
            .map_err(|e| AiError::Tokenizer(e.to_string()))?;

        let batch_size = encodings.len();
        let seq_len = encodings.first().map_or(0, |e| e.get_ids().len());
        if seq_len == 0 {
            return Err(AiError::Tokenizer(
                "tokenizer produced zero-length encoding".into(),
            ));
        }

        let total = batch_size * seq_len;
        let mut ids = Vec::with_capacity(total);
        let mut type_ids = Vec::with_capacity(total);
        let mut attention_mask = Vec::with_capacity(total);

        for enc in &encodings {
            ids.extend_from_slice(enc.get_ids());
            type_ids.extend_from_slice(enc.get_type_ids());
            attention_mask.extend_from_slice(enc.get_attention_mask());
        }

        let input_ids = Tensor::from_vec(ids, (batch_size, seq_len), &self.device)?;
        let token_type_ids = Tensor::from_vec(type_ids, (batch_size, seq_len), &self.device)?;
        let mask_tensor = Tensor::from_vec(attention_mask, (batch_size, seq_len), &self.device)?;

        let hidden = self
            .model
            .forward(&input_ids, &token_type_ids, Some(&mask_tensor))?;
        // Canonical pooling for BAAI/bge-small-en-v1.5 is CLS pooling (token index 0) + L2 norm.
        let cls = hidden.narrow(1, 0, 1)?.squeeze(1)?;
        let mut vectors = cls.to_vec2::<f32>()?;
        for vec in &mut vectors {
            l2_normalize(vec);
        }
        Ok(vectors)
    }
}

impl Embedder for CandleBertEmbedder {
    fn model_id(&self) -> &str {
        &self.model_id
    }

    fn dim(&self) -> usize {
        self.dim
    }

    fn embed_batch(&self, texts: &[&str]) -> Result<Vec<Vec<f32>>, AiError> {
        if texts.is_empty() {
            return Ok(Vec::new());
        }
        if texts.len() <= 2 {
            return self.embed_chunk(texts);
        }

        // Sort inputs by character length before micro-batching so `PaddingStrategy::BatchLongest`
        // never pads short/medium chunks up to a single 512-token outlier in the batch.
        let mut order: Vec<usize> = (0..texts.len()).collect();
        order.sort_by_key(|&idx| texts[idx].len());

        let mut out: Vec<Vec<f32>> = vec![Vec::new(); texts.len()];
        let micro_batch_size = 8usize.min(BGE_BATCH_CHUNK_SIZE);
        for idx_slice in order.chunks(micro_batch_size) {
            let chunk: Vec<&str> = idx_slice.iter().map(|&i| texts[i]).collect();
            let batch_vecs = self.embed_chunk(&chunk)?;
            for (&orig_idx, vec) in idx_slice.iter().zip(batch_vecs) {
                out[orig_idx] = vec;
            }
        }
        Ok(out)
    }
}

pub struct HttpEmbedder {
    base_url: String,
    api_key: Option<String>,
    model: String,
    dim: usize,
    client: Client,
}

#[derive(Serialize)]
struct EmbeddingsRequest<'a> {
    model: &'a str,
    input: &'a [&'a str],
}

#[derive(Deserialize)]
struct EmbeddingsResponse {
    data: Vec<EmbeddingItem>,
}

#[derive(Deserialize)]
struct EmbeddingItem {
    #[serde(default)]
    index: Option<usize>,
    embedding: Vec<f32>,
}

impl HttpEmbedder {
    pub fn new(
        base_url: impl Into<String>,
        api_key: Option<String>,
        model: impl Into<String>,
        dim: usize,
    ) -> Self {
        let client = build_http_client(Duration::from_secs(10), Duration::from_secs(30));
        Self {
            base_url: base_url.into().trim_end_matches('/').to_string(),
            api_key: api_key.filter(|k| !k.trim().is_empty()),
            model: model.into(),
            dim,
            client,
        }
    }

    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.client = build_http_client(Duration::from_secs(10).min(timeout), timeout);
        self
    }
}

impl Embedder for HttpEmbedder {
    fn model_id(&self) -> &str {
        &self.model
    }

    fn dim(&self) -> usize {
        self.dim
    }

    fn embed_batch(&self, texts: &[&str]) -> Result<Vec<Vec<f32>>, AiError> {
        if texts.is_empty() {
            return Ok(Vec::new());
        }
        let url = format!("{}/embeddings", self.base_url);
        let req_body = EmbeddingsRequest {
            model: &self.model,
            input: texts,
        };

        let mut req = self.client.post(&url);
        if let Some(key) = &self.api_key {
            req = req.header("Authorization", format!("Bearer {}", key.trim()));
        }
        req = req.json(&req_body);

        let raw_bytes: Vec<u8> = block_on_io(async move {
            let resp = req
                .send()
                .await
                .and_then(reqwest::Response::error_for_status)
                .map_err(|e| redact_url_secrets(&e.to_string()))?;
            read_response_bytes_limited(resp, 64 * 1024 * 1024)
                .await
                .map_err(|e| redact_url_secrets(&e))
        })
        .map_err(AiError::Http)?;

        let parsed: EmbeddingsResponse = serde_json::from_slice(&raw_bytes)
            .map_err(|e| AiError::Http(redact_url_secrets(&e.to_string())))?;

        if parsed.data.len() != texts.len() {
            return Err(AiError::InvalidResponse(format!(
                "expected {} embeddings, got {}",
                texts.len(),
                parsed.data.len()
            )));
        }

        let mut indexed: Vec<(usize, Vec<f32>)> = parsed
            .data
            .into_iter()
            .enumerate()
            .map(|(pos, item)| (item.index.unwrap_or(pos), item.embedding))
            .collect();
        indexed.sort_by_key(|(idx, _)| *idx);

        let mut out = Vec::with_capacity(indexed.len());
        for (_, mut vec) in indexed {
            if self.dim > 0 && vec.len() != self.dim {
                if vec.len() > self.dim {
                    // Support Matryoshka dimension truncation when an API returns wider embeddings.
                    vec.truncate(self.dim);
                } else {
                    return Err(AiError::InvalidResponse(format!(
                        "expected embedding dim {}, got {}",
                        self.dim,
                        vec.len()
                    )));
                }
            }
            l2_normalize(&mut vec);
            out.push(vec);
        }
        Ok(out)
    }
}

#[derive(Debug, Clone)]
pub struct DeterministicHashEmbedder {
    dim: usize,
    model_id: String,
}

impl Default for DeterministicHashEmbedder {
    fn default() -> Self {
        Self::new()
    }
}

impl DeterministicHashEmbedder {
    pub fn new() -> Self {
        Self {
            dim: DEFAULT_EMBED_DIM,
            model_id: DETERMINISTIC_MODEL_ID.to_string(),
        }
    }

    pub fn with_dim(dim: usize) -> Self {
        let actual = dim.max(1);
        Self {
            dim: actual,
            model_id: format!("deterministic-{actual}"),
        }
    }

    pub fn embed_str(&self, text: &str) -> Vec<f32> {
        let mut vec = vec![0.0_f32; self.dim];
        let lower = text.to_lowercase();
        let words = tokenize_words(&lower);

        if words.is_empty() && lower.trim().is_empty() {
            accumulate_feature(&mut vec, b"empty:", b"<blank>", 1.0);
            l2_normalize(&mut vec);
            return vec;
        }

        for word in &words {
            accumulate_feature(&mut vec, b"u:", word.as_bytes(), 1.0);
            let stem = simple_stem(word);
            if stem != word.as_str() && stem.len() >= 3 {
                accumulate_feature(&mut vec, b"s:", stem.as_bytes(), 0.7);
            }
        }

        for pair in words.windows(2) {
            let h = hash_bigram_64(pair[0].as_bytes(), pair[1].as_bytes());
            apply_hash(&mut vec, h, 0.85);
        }

        let mut ring = ['\0'; 4];
        let mut ring_len = 0usize;
        let mut prev_space = true;
        let mut utf8_buf = [0u8; 16];

        for ch in lower.chars() {
            let norm_ch = if ch.is_alphanumeric() { ch } else { ' ' };
            if norm_ch == ' ' {
                if prev_space {
                    continue;
                }
                prev_space = true;
            } else {
                prev_space = false;
            }

            if ring_len < 4 {
                ring[ring_len] = norm_ch;
                ring_len += 1;
            } else {
                ring[0] = ring[1];
                ring[1] = ring[2];
                ring[2] = ring[3];
                ring[3] = norm_ch;
            }

            if ring_len == 4 {
                let mut pos = 0usize;
                for &c in &ring {
                    pos += c.encode_utf8(&mut utf8_buf[pos..]).len();
                }
                accumulate_feature(&mut vec, b"c4:", &utf8_buf[..pos], 0.35);
            }
        }

        if ring_len > 0 && ring_len < 4 {
            let mut pos = 0usize;
            for &c in &ring[..ring_len] {
                pos += c.encode_utf8(&mut utf8_buf[pos..]).len();
            }
            accumulate_feature(&mut vec, b"cshort:", &utf8_buf[..pos], 0.5);
        }

        l2_normalize(&mut vec);
        vec
    }
}

impl Embedder for DeterministicHashEmbedder {
    fn model_id(&self) -> &str {
        &self.model_id
    }

    fn dim(&self) -> usize {
        self.dim
    }

    fn embed_batch(&self, texts: &[&str]) -> Result<Vec<Vec<f32>>, AiError> {
        Ok(texts.iter().map(|t| self.embed_str(t)).collect())
    }
}

fn apply_hash(vec: &mut [f32], h: u64, weight: f32) {
    if vec.is_empty() {
        return;
    }
    let idx = (h as usize) % vec.len();
    let sign = if (h >> 63) == 0 { 1.0_f32 } else { -1.0_f32 };
    vec[idx] += sign * weight;
}

fn accumulate_feature(vec: &mut [f32], prefix: &[u8], payload: &[u8], weight: f32) {
    apply_hash(vec, hash_feature_64(prefix, payload), weight);
}

fn hash_bigram_64(a: &[u8], b: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for &byte in b"b:"
        .iter()
        .chain(a.iter())
        .chain(std::iter::once(&b'_'))
        .chain(b.iter())
    {
        h ^= u64::from(byte);
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    finalize_mix64(h)
}

fn hash_feature_64(prefix: &[u8], payload: &[u8]) -> u64 {
    // FNV-1a followed by SplitMix64 finalizer for uniform index & sign bits across platforms.
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in prefix.iter().chain(payload.iter()) {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    finalize_mix64(h)
}

fn finalize_mix64(mut h: u64) -> u64 {
    h ^= h >> 30;
    h = h.wrapping_mul(0xbf58_476d_1ce4_e5b9);
    h ^= h >> 27;
    h = h.wrapping_mul(0x94d0_49bb_1331_11eb);
    h ^ (h >> 31)
}

pub(crate) fn tokenize_words(lower: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    for ch in lower.chars() {
        if ch.is_alphanumeric() || ch == '_' {
            if ch == '_' {
                if !cur.is_empty() {
                    out.push(std::mem::take(&mut cur));
                }
            } else {
                cur.push(ch);
            }
        } else if !cur.is_empty() {
            out.push(std::mem::take(&mut cur));
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

pub(crate) fn simple_stem(word: &str) -> &str {
    for suffix in [
        "ation", "ition", "ments", "ment", "ings", "ing", "edly", "ies", "ied", "ers", "ed", "es",
        "ly", "s",
    ] {
        if word.len() > suffix.len() + 2
            && let Some(stem) = word.strip_suffix(suffix)
        {
            return stem;
        }
    }
    word
}

pub fn deterministic_ai_enabled() -> bool {
    std::env::var("FIRECLICK_DETERMINISTIC_AI")
        .is_ok_and(|v| matches!(v.trim(), "1" | "true" | "TRUE" | "yes"))
}

pub fn resolve_local_embedder(cache_dir: &Path, allow_download: bool) -> Box<dyn Embedder> {
    if deterministic_ai_enabled() {
        return Box::new(DeterministicHashEmbedder::new());
    }
    let attempt = if allow_download {
        CandleBertEmbedder::from_cache(cache_dir)
    } else {
        CandleBertEmbedder::from_cached_only(cache_dir)
    };
    match attempt {
        Ok(embedder) => Box::new(embedder),
        Err(_) => Box::new(DeterministicHashEmbedder::new()),
    }
}
