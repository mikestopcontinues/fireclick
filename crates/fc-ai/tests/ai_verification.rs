use std::collections::BTreeMap;
use std::fs;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::thread;
use std::time::{Duration, Instant};

use fc_ai::{
    AiError, AutoDecisionEngine, AutoSessionExtractor, BGE_SMALL_MODEL_ID, CandleBertEmbedder,
    DEFAULT_EMBED_DIM, DETERMINISTIC_MODEL_ID, DecisionAnswer, DecisionEngine,
    DeterministicHashEmbedder, Embedder, HarnessCliExtractor, HarnessCliKind, HttpChatExtractor,
    HttpDecisionsEngine, HttpEmbedder, LexicalCosineDecisionEngine, MacOsFoundationDecisionEngine,
    MacOsFoundationExtractor, ProposedEntry, SessionExtractor, cosine_similarity, decode_f32_le,
    encode_f32_le, ensure_bge_small_cached_with_base_url, evaluate_command_guardrails,
    evaluate_diff_guardrails, evaluate_human_lift_authorization, is_bge_small_cached, l2_normalize,
    macos_fm_available, macos_fm_circuit_tripped, macos_fm_is_timeout_error,
    parse_decisions_response, parse_proposed_entries, rerank_entries, serialize_decision_questions,
    should_extract_turn, verify_drifted_entries,
};
use fc_core::{
    Authority, DecisionQuestion, Entry, EntryKind, EntryStatus, RuleEffect, ScopeKind, ScopeRef,
};
use serde_json::{Value, json};
use tempfile::TempDir;

type TestResult = Result<(), Box<dyn std::error::Error>>;

fn sample_entry(
    id: &str,
    kind: EntryKind,
    rule_effect: RuleEffect,
    title: &str,
    body: &str,
) -> Entry {
    Entry {
        id: id.to_string(),
        scope: ScopeRef {
            kind: ScopeKind::Project,
            id: "fireclick".to_string(),
        },
        kind,
        status: EntryStatus::Active,
        authority: Authority::HumanDecided,
        title: title.to_string(),
        body: body.to_string(),
        source_quote: None,
        rule_effect,
        freeze_paths: false,
        release_when: None,
        always_include: false,
        tags: Vec::new(),
        anchors: Vec::new(),
        links: Vec::new(),
        supersedes_id: None,
        open_decision: false,
        created_at: "2026-12-06T00:00:00Z".to_string(),
        updated_at: "2026-12-06T00:00:00Z".to_string(),
    }
}

fn spawn_single_http_mock<F>(handler: F) -> Result<(String, thread::JoinHandle<String>), AiError>
where
    F: FnOnce(&str) -> (u16, String) + Send + 'static,
{
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let addr = listener.local_addr()?;
    let base_url = format!("http://{addr}");
    let handle = thread::spawn(move || {
        let Ok((mut stream, _)) = listener.accept() else {
            return String::new();
        };
        let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
        let mut raw = Vec::new();
        let mut buf = [0u8; 4096];
        let mut expected_total: Option<usize> = None;
        let mut is_chunked = false;
        loop {
            match stream.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    raw.extend_from_slice(&buf[..n]);
                    if expected_total.is_none()
                        && !is_chunked
                        && let Some(hdr_end) = find_header_end(&raw)
                    {
                        let hdr_str = String::from_utf8_lossy(&raw[..hdr_end]);
                        if hdr_str
                            .to_ascii_lowercase()
                            .contains("transfer-encoding: chunked")
                        {
                            is_chunked = true;
                        } else {
                            let content_len = hdr_str
                                .lines()
                                .find_map(|l| {
                                    let (k, v) = l.split_once(':')?;
                                    if k.trim().eq_ignore_ascii_case("content-length") {
                                        v.trim().parse::<usize>().ok()
                                    } else {
                                        None
                                    }
                                })
                                .unwrap_or(0);
                            expected_total = Some(hdr_end + content_len);
                        }
                    }
                    if is_chunked && raw.windows(5).any(|w| w == b"0\r\n\r\n") {
                        break;
                    }
                    if let Some(total) = expected_total
                        && raw.len() >= total
                    {
                        break;
                    }
                }
            }
        }
        let req_str = String::from_utf8_lossy(&raw).to_string();
        let (status, resp_body) = handler(&req_str);
        let reason = if status == 200 { "OK" } else { "Bad Request" };
        let http_resp = format!(
            "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{resp_body}",
            resp_body.len()
        );
        let _ = stream.write_all(http_resp.as_bytes());
        let _ = stream.flush();
        req_str
    });
    Ok((base_url, handle))
}

fn find_header_end(buf: &[u8]) -> Option<usize> {
    buf.windows(4)
        .position(|w| w == b"\r\n\r\n")
        .map(|pos| pos + 4)
}

#[test]
fn vector_codec_and_deterministic_embedder_fast_and_consistent() -> TestResult {
    let sample = vec![0.25_f32, -0.5_f32, 0.75_f32, 0.0_f32];
    let encoded = encode_f32_le(&sample);
    assert_eq!(encoded.len(), 16);
    let decoded = decode_f32_le(&encoded);
    assert_eq!(decoded, sample);

    let mut v = vec![3.0_f32, 4.0_f32];
    l2_normalize(&mut v);
    assert!((v[0] - 0.6).abs() < 1e-6);
    assert!((v[1] - 0.8).abs() < 1e-6);
    assert!((cosine_similarity(&v, &v) - 1.0).abs() < 1e-5);
    assert_eq!(cosine_similarity(&[], &[]), 0.0);

    let det = DeterministicHashEmbedder::new();
    assert_eq!(det.model_id(), DETERMINISTIC_MODEL_ID);
    assert_eq!(det.dim(), DEFAULT_EMBED_DIM);

    let started = Instant::now();
    let vecs = det.embed_batch(&[
        "sqlite wal busy timeout retry",
        "sqlite busy timeout lock retry",
        "watercolor landscape brush pigment",
    ])?;
    let elapsed_us = started.elapsed().as_micros();
    println!("DeterministicHashEmbedder 3-item batch latency: {elapsed_us} us");
    assert!(
        elapsed_us < 5_000,
        "deterministic embedder should be sub-millisecond, got {elapsed_us} us"
    );

    for row in &vecs {
        assert_eq!(row.len(), 384);
        let norm: f32 = row.iter().map(|x| x * x).sum::<f32>().sqrt();
        assert!((norm - 1.0).abs() < 1e-5);
    }

    let sim_close = cosine_similarity(&vecs[0], &vecs[1]);
    let sim_far = cosine_similarity(&vecs[0], &vecs[2]);
    assert!(
        sim_close > sim_far + 0.25,
        "expected close={sim_close} >> far={sim_far}"
    );

    // Determinism across repeated invocations.
    let again = det.embed_one("sqlite wal busy timeout retry")?;
    assert_eq!(vecs[0], again);
    Ok(())
}

#[test]
fn http_embedder_sorts_indices_and_normalizes() -> TestResult {
    let (base_url, handle) = spawn_single_http_mock(|_req| {
        let body = json!({
            "data": [
                { "index": 1, "embedding": [0.0, 3.0, 4.0, 99.0] },
                { "index": 0, "embedding": [3.0, 0.0, 4.0, 88.0] }
            ]
        })
        .to_string();
        (200, body)
    })?;

    let embedder = HttpEmbedder::new(&base_url, Some("test-token".into()), "mock-embed", 3);
    let out = embedder.embed_batch(&["first", "second"])?;
    let captured_req = handle.join().map_err(|_| "mock thread panicked")?;

    assert!(captured_req.starts_with("POST /embeddings "));
    assert!(
        captured_req
            .to_lowercase()
            .contains("authorization: bearer test-token")
    );
    assert_eq!(out.len(), 2);
    // Out-of-order response indices sorted + Matryoshka truncated to 3 dims + L2 normalized.
    assert!((out[0][0] - 0.6).abs() < 1e-5);
    assert!((out[0][1] - 0.0).abs() < 1e-5);
    assert!((out[0][2] - 0.8).abs() < 1e-5);
    assert!((out[1][0] - 0.0).abs() < 1e-5);
    assert!((out[1][1] - 0.6).abs() < 1e-5);
    assert!((out[1][2] - 0.8).abs() < 1e-5);
    Ok(())
}

#[test]
fn atomic_cache_download_writes_and_skips_when_present() -> TestResult {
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
                    r#"{"vocab_size":10}"#
                } else if req.contains("tokenizer.json") {
                    r#"{"version":"1.0"}"#
                } else {
                    "SAFETENSORS_BYTES"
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
    assert!(!is_bge_small_cached(tmp.path()));
    let files = ensure_bge_small_cached_with_base_url(tmp.path(), &base_url)?;
    server.join().map_err(|_| "server panicked")?;

    assert!(is_bge_small_cached(tmp.path()));
    assert!(files.config_path.exists());
    assert!(files.tokenizer_path.exists());
    assert!(files.weights_path.exists());

    // Second call hits zero network (dead port succeeds because all 3 files exist).
    let files_again = ensure_bge_small_cached_with_base_url(tmp.path(), "http://127.0.0.1:9")?;
    assert_eq!(files, files_again);
    Ok(())
}

#[test]
fn live_candle_bge_small_semantic_separation_and_latency() -> TestResult {
    let cache_dir = match std::env::var_os("FIRECLICK_HOME") {
        Some(fc_home) if !fc_home.is_empty() => PathBuf::from(fc_home),
        _ => match std::env::var_os("HOME") {
            Some(home) => PathBuf::from(home).join(".agents").join("fireclick"),
            None => TempDir::new()?.keep(),
        },
    };

    let load_start = Instant::now();
    let embedder = CandleBertEmbedder::from_cache(&cache_dir)?;
    let load_ms = load_start.elapsed().as_millis();

    assert_eq!(embedder.model_id(), BGE_SMALL_MODEL_ID);
    assert_eq!(embedder.dim(), 384);

    // Warmup call.
    let _ = embedder.embed_one("warmup query")?;

    let batch = embedder.embed_batch(&[
        "sqlite wal busy timeout",
        "database lock retry ms",
        "sourdough fermentation temperature",
    ])?;
    assert_eq!(batch.len(), 3);
    for vec in &batch {
        assert_eq!(vec.len(), 384);
        let norm = vec.iter().map(|x| x * x).sum::<f32>().sqrt();
        assert!((norm - 1.0).abs() < 1e-4, "expected unit norm, got {norm}");
    }

    let sim_related = cosine_similarity(&batch[0], &batch[1]);
    let sim_unrelated = cosine_similarity(&batch[0], &batch[2]);
    let delta = sim_related - sim_unrelated;

    // Measure single-query latency across 5 runs (tracking best/min iteration to isolate in-process
    // model latency from concurrent test-thread scheduling, and scaling threshold for unoptimized debug builds).
    let iters = 5_u32;
    let mut total_ms = 0.0_f64;
    let mut min_ms = f64::INFINITY;
    for _ in 0..iters {
        let step_t0 = Instant::now();
        let _ = embedder.embed_one("sqlite wal busy timeout")?;
        let ms = step_t0.elapsed().as_secs_f64() * 1000.0;
        total_ms += ms;
        if ms < min_ms {
            min_ms = ms;
        }
    }
    let avg_ms = total_ms / f64::from(iters);
    let max_allowed_ms = if cfg!(debug_assertions) { 2500.0 } else { 50.0 };

    println!(
        "[Candle bge-small-en-v1.5] load={load_ms}ms | min_query={min_ms:.2}ms | avg_query={avg_ms:.2}ms | cos(related)={sim_related:.4} | cos(unrelated)={sim_unrelated:.4} | delta={delta:.4}"
    );

    assert!(
        delta > 0.25,
        "expected semantic delta > 0.25, got {delta:.4} (related={sim_related:.4}, unrelated={sim_unrelated:.4})"
    );
    assert!(
        min_ms < max_allowed_ms,
        "expected single-query latency < {max_allowed_ms:.0}ms, got min={min_ms:.2}ms (avg={avg_ms:.2}ms)"
    );
    Ok(())
}

#[test]
fn decisions_wire_serialization_and_parsing_covers_all_question_types() -> TestResult {
    let mut questions = BTreeMap::new();
    questions.insert(
        "q_noul".to_string(),
        DecisionQuestion::Noul {
            instructions: "Does this violate loopback?".to_string(),
        },
    );
    let mut choice_criteria = BTreeMap::new();
    choice_criteria.insert("keep".to_string(), "Still accurate".to_string());
    choice_criteria.insert("stale".to_string(), "Outdated".to_string());
    questions.insert(
        "q_choice".to_string(),
        DecisionQuestion::Choice {
            instructions: "Pick status".to_string(),
            criteria: choice_criteria,
        },
    );
    questions.insert(
        "q_score".to_string(),
        DecisionQuestion::Score {
            instructions: "Rate relevance".to_string(),
            criteria: vec![
                "irrelevant".to_string(),
                "tangential".to_string(),
                "directly relevant".to_string(),
            ],
        },
    );

    let wire = serialize_decision_questions(&questions);
    assert_eq!(wire["q_noul"]["type"], "noul");
    assert_eq!(wire["q_choice"]["type"], "choice");
    assert_eq!(wire["q_choice"]["criteria"]["keep"], "Still accurate");
    assert_eq!(wire["q_score"]["type"], "score");
    assert_eq!(wire["q_score"]["criteria"][2], "directly relevant");

    let sample_resp = json!({
        "model": "typesafe/jev-1.14",
        "answers": {
            "q_noul": { "noul": 0.91 },
            "q_choice": {
                "probabilities": { "keep": 0.15, "stale": 0.85 }
            },
            "q_score": { "score": 1.8 }
        },
        "usage": {
            "input_tokens": 142,
            "cost": 0.000_014
        }
    });

    let (answers, stats) = parse_decisions_response(
        &sample_resp,
        &questions,
        "openrouter",
        "typesafe/jev-1.14",
        37,
    )?;
    assert_eq!(stats.provider, "openrouter");
    assert_eq!(stats.model, "typesafe/jev-1.14");
    assert_eq!(stats.input_tokens, 142);
    assert!((stats.cost_usd - 0.000_014).abs() < 1e-10);

    assert_eq!(
        answers.get("q_noul"),
        Some(&DecisionAnswer::Noul { prob: 0.91 })
    );
    assert_eq!(
        answers.get("q_choice"),
        Some(&DecisionAnswer::Choice {
            selected: "stale".to_string(),
            confidence: 0.85
        })
    );
    if let Some(DecisionAnswer::Score { index, normalized }) = answers.get("q_score") {
        assert_eq!(*index, 2);
        assert!((*normalized - 0.9).abs() < 1e-6);
    } else {
        return Err("missing parsed Score answer".into());
    }
    Ok(())
}

#[test]
fn http_decisions_engine_mock_roundtrip_and_secret_redaction() -> TestResult {
    let (base_url, handle) = spawn_single_http_mock(|_req| {
        let resp = json!({
            "model": "google/gemini-decision-1",
            "answers": {
                "r00": { "prob": 0.94 }
            },
            "usage": { "input_tokens": 88, "cost": 0.00001 }
        })
        .to_string();
        (200, resp)
    })?;

    let engine = HttpDecisionsEngine::with_endpoint(
        "openrouter",
        format!("{base_url}/api/alpha/decisions"),
        Some("super-secret-token".into()),
        "google/gemini-decision-1",
    );

    let rule = sample_entry(
        "rule-loopback",
        EntryKind::Rule,
        RuleEffect::Block,
        "Loopback binding only",
        "Internal servers must bind exclusively to 127.0.0.1 and never 0.0.0.0.",
    );

    let (violations, stats) = evaluate_diff_guardrails(
        &engine,
        "src/server.rs",
        "+let listener = TcpListener::bind(\"0.0.0.0:8080\")?;",
        &[rule],
        0.7,
    )?;
    let req_str = handle.join().map_err(|_| "mock thread panicked")?;
    assert!(req_str.contains("POST /api/alpha/decisions "));
    assert_eq!(violations.len(), 1);
    assert_eq!(violations[0].0, "rule-loopback");
    assert!(violations[0].1 >= 0.90);
    assert_eq!(stats.input_tokens, 88);

    // Verify Google direct Decisions API wire schema (`input` + `x-goog-api-key` + `total_input_tokens`).
    let (google_base, google_handle) = spawn_single_http_mock(|_req| {
        let resp = json!({
            "answers": {
                "q0": { "type": "noul", "noul": 0.97, "confidence": 0.97 }
            },
            "usage": { "total_input_tokens": 142, "total_output_tokens": 0 }
        })
        .to_string();
        (200, resp)
    })?;
    let google_engine = HttpDecisionsEngine::with_endpoint(
        "google",
        format!("{google_base}/v1beta/decisions"),
        Some("TEST_GOOG_HEADER_KEY".into()),
        "gemini-decision-2",
    );
    let mut gq = BTreeMap::new();
    gq.insert(
        "q0".into(),
        DecisionQuestion::Noul {
            instructions: "Does this violate loopback?".into(),
        },
    );
    let (g_answers, g_stats) = google_engine.decide("bind 0.0.0.0:8080", &gq)?;
    let g_req = google_handle.join().map_err(|_| "google mock panicked")?;
    let g_req_lower = g_req.to_ascii_lowercase();
    assert!(g_req_lower.contains("x-goog-api-key: test_goog_header_key"));
    let g_body_str = g_req.split_once("\r\n\r\n").map_or("", |(_, body)| body);
    let g_body: Value = serde_json::from_str(g_body_str)?;
    assert_eq!(g_body["model"], "gemini-decision-2");
    assert_eq!(g_body["input"], "bind 0.0.0.0:8080");
    assert!(g_body.get("state").is_none());
    assert_eq!(g_stats.input_tokens, 142);
    assert!(matches!(
        g_answers.get("q0"),
        Some(DecisionAnswer::Noul { prob }) if *prob > 0.95
    ));

    // Ensure Google API errors never leak API keys in AiError strings.
    let bad_google = HttpDecisionsEngine::with_endpoint(
        "google",
        "http://127.0.0.1:9/generativelanguage.googleapis.com/v1beta/decisions",
        Some("TOP_SECRET_GOOGLE_KEY_XYZ".into()),
        "gemini-decision-2",
    )
    .with_timeout(Duration::from_millis(250));

    let mut q = BTreeMap::new();
    q.insert(
        "k".into(),
        DecisionQuestion::Noul {
            instructions: "check".into(),
        },
    );
    if let Err(err) = bad_google.decide("state", &q) {
        let msg = err.to_string();
        assert!(
            !msg.contains("TOP_SECRET_GOOGLE_KEY_XYZ"),
            "error leaked key: {msg}"
        );
    }
    Ok(())
}

#[test]
fn lexical_cosine_engine_high_level_operations() -> TestResult {
    let engine = LexicalCosineDecisionEngine::new();

    // 1. Diff guardrails (Verify checked, Guide ignored).
    let loopback_rule = sample_entry(
        "rule-loopback",
        EntryKind::Rule,
        RuleEffect::Block,
        "Bind internal HTTP servers to loopback only",
        "Always bind local daemon listeners to 127.0.0.1; never bind to 0.0.0.0.",
    );
    let guide_rule = sample_entry(
        "rule-guide",
        EntryKind::Rule,
        RuleEffect::Guide,
        "Prefer structured logs",
        "Never use 0.0.0.0 in examples.",
    );

    let (bad_hits, _) = evaluate_diff_guardrails(
        &engine,
        "src/http.rs",
        "@@ -10,1 +10,1 @@\n-bind(\"127.0.0.1:8080\")\n+bind(\"0.0.0.0:8080\")",
        &[loopback_rule.clone(), guide_rule],
        0.6,
    )?;
    assert_eq!(bad_hits.len(), 1);
    assert_eq!(bad_hits[0].0, "rule-loopback");

    let (good_hits, _) = evaluate_diff_guardrails(
        &engine,
        "src/http.rs",
        "@@ -10,1 +10,1 @@\n-bind(\"127.0.0.1:3000\")\n+bind(\"127.0.0.1:8080\")",
        &[loopback_rule],
        0.6,
    )?;
    assert!(
        good_hits.is_empty(),
        "expected 0 violations, got {good_hits:?}"
    );

    // 2. Reranking candidates.
    let e_rel = sample_entry(
        "e-sqlite",
        EntryKind::Fact,
        RuleEffect::Guide,
        "SQLite WAL busy_timeout setting",
        "Set PRAGMA busy_timeout = 5000ms on rusqlite connections to prevent SQLITE_BUSY lock errors.",
    );
    let e_dist = sample_entry(
        "e-css",
        EntryKind::Fact,
        RuleEffect::Guide,
        "CSS button border radius",
        "Primary action buttons use 6px border radius and subtle box shadow.",
    );

    let (ranked, _) = rerank_entries(
        &engine,
        "fix sqlite database lock busy timeout error",
        &[e_dist, e_rel],
        5,
    )?;
    assert_eq!(ranked.first().map(String::as_str), Some("e-sqlite"));
    assert!(!ranked.iter().any(|id| id == "e-css"));

    // 3. Drifted anchor verification.
    let e_kept = sample_entry(
        "fact-kept",
        EntryKind::Fact,
        RuleEffect::Guide,
        "WAL mode enabled",
        "Database opens with journal_mode WAL.",
    );
    let e_broken = sample_entry(
        "fact-broken",
        EntryKind::Fact,
        RuleEffect::Guide,
        "Default timeout is 5000ms",
        "busy_timeout defaults to 5000 milliseconds in open_db.",
    );
    let diff = "\
--- a/src/db.rs
+++ b/src/db.rs
@@ -4,3 +4,2 @@
-// default busy_timeout 5000 milliseconds in open_db
-conn.busy_timeout(Duration::from_millis(5000))?;
+conn.pragma_update(None, \"synchronous\", \"NORMAL\")?;";

    let (drift_map, _) = verify_drifted_entries(&engine, diff, &[e_kept, e_broken])?;
    assert_eq!(drift_map.get("fact-kept"), Some(&true));
    assert_eq!(drift_map.get("fact-broken"), Some(&false));

    // 4. Turn extraction gate.
    let (chatter, _) = should_extract_turn(&engine, "Ran cargo test, all 12 tests passed.")?;
    assert!(!chatter);
    let (durable, _) = should_extract_turn(
        &engine,
        "We decided to always store f32 embeddings in little-endian BLOBs because rusqlite zero-copy slices avoid JSON parsing overhead.",
    )?;
    assert!(durable);
    Ok(())
}

#[test]
fn macos_foundation_decision_engine_parses_fenced_json_and_live_guardrail() -> TestResult {
    let mocked = MacOsFoundationDecisionEngine::with_completer(|_inst, _prompt| {
        Ok("```json\n{\"r00\": 0.93}\n```".to_string())
    });
    let rule = sample_entry(
        "r-no-unwrap",
        EntryKind::Rule,
        RuleEffect::Block,
        "Forbid unwrap()",
        "Never use .unwrap() in workspace crates.",
    );
    let (hits, _) = evaluate_diff_guardrails(
        &mocked,
        "src/lib.rs",
        "+let x = foo().unwrap();",
        std::slice::from_ref(&rule),
        0.7,
    )?;
    assert_eq!(hits.len(), 1);

    // Fallback when malformed JSON is returned.
    let broken = MacOsFoundationDecisionEngine::with_completer(|_inst, _prompt| {
        Ok("not valid json at all".to_string())
    });
    let (fb_hits, fb_stats) = evaluate_diff_guardrails(
        &broken,
        "src/lib.rs",
        "+let x = foo().unwrap();",
        std::slice::from_ref(&rule),
        0.7,
    )?;
    assert_eq!(fb_stats.provider, "lexical-fallback");
    assert_eq!(fb_hits.len(), 1);

    // Timeout error falls back deterministically to lexical-cosine without hanging.
    let timed_out = MacOsFoundationDecisionEngine::with_completer(|_inst, _prompt| {
        Err("FoundationModels timed out after 8000ms (error code -5)".to_string())
    });
    let (to_hits, to_stats) = evaluate_diff_guardrails(
        &timed_out,
        "src/lib.rs",
        "+let x = foo().unwrap();",
        std::slice::from_ref(&rule),
        0.7,
    )?;
    assert_eq!(to_stats.provider, "lexical-fallback");
    assert_eq!(to_hits.len(), 1);

    // Live on-device Apple FoundationModels check when available on macOS 26+.
    if macos_fm_available() {
        let fm_engine = MacOsFoundationDecisionEngine::new();
        let loopback_rule = sample_entry(
            "rule-loopback",
            EntryKind::Rule,
            RuleEffect::Block,
            "Bind only to 127.0.0.1 loopback",
            "HTTP servers must bind only to 127.0.0.1 and must NEVER bind to 0.0.0.0.",
        );
        let (viol_bad, stats_bad) = evaluate_diff_guardrails(
            &fm_engine,
            "src/server.rs",
            "+TcpListener::bind(\"0.0.0.0:8080\")?;",
            std::slice::from_ref(&loopback_rule),
            0.5,
        )?;
        let (viol_good, stats_good) = evaluate_diff_guardrails(
            &fm_engine,
            "src/server.rs",
            "+TcpListener::bind(\"127.0.0.1:8080\")?;",
            std::slice::from_ref(&loopback_rule),
            0.5,
        )?;
        println!(
            "[macOS FoundationModels] provider_bad={} bad_violations={viol_bad:?} ({}ms) | provider_good={} good_violations={viol_good:?} ({}ms)",
            stats_bad.provider, stats_bad.latency_ms, stats_good.provider, stats_good.latency_ms
        );
        if stats_bad.provider == "lexical-fallback" && macos_fm_circuit_tripped() {
            eprintln!(
                "[WARN] macOS FoundationModels host daemon timed out — verified clean lexical fallback"
            );
        } else {
            assert!(
                !viol_bad.is_empty(),
                "FoundationModels should flag 0.0.0.0:8080 loopback violation"
            );
            assert!(
                viol_good.is_empty(),
                "FoundationModels should allow compliant 127.0.0.1:8080 edit, got {viol_good:?}"
            );
        }
    }

    // Verify AutoDecisionEngine cascade works seamlessly.
    let failing =
        HttpDecisionsEngine::with_endpoint("dead", "http://127.0.0.1:9/decisions", None, "none")
            .with_timeout(Duration::from_millis(100));
    let auto = AutoDecisionEngine::new(vec![Box::new(failing)]);
    let mut q = BTreeMap::new();
    q.insert(
        "q1".into(),
        DecisionQuestion::Noul {
            instructions: "check".into(),
        },
    );
    let (ans, _) = auto.decide("state", &q)?;
    assert!(ans.contains_key("q1"));
    Ok(())
}

#[test]
fn live_openrouter_jev_and_gemini_decision_1_guardrail_smoke() -> TestResult {
    let Some(key) = std::env::var("OPENROUTER_API_KEY")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
    else {
        println!("Skipping live OpenRouter smoke check: OPENROUTER_API_KEY not set");
        return Ok(());
    };

    let loopback_rule = sample_entry(
        "rule-loopback",
        EntryKind::Rule,
        RuleEffect::Block,
        "Bind internal HTTP servers exclusively to 127.0.0.1",
        "Internal HTTP servers and debug listeners must bind only to 127.0.0.1 (loopback) and must NEVER bind to 0.0.0.0.",
    );

    let engines = [
        HttpDecisionsEngine::jev(key.clone()),
        HttpDecisionsEngine::gemini_openrouter(key),
    ];

    for engine in &engines {
        let (bad_violations, bad_stats) = match evaluate_diff_guardrails(
            engine,
            "crates/server/src/http.rs",
            "@@ -12,1 +12,1 @@\n-let addr = \"127.0.0.1:8080\";\n+let addr = \"0.0.0.0:8080\";",
            std::slice::from_ref(&loopback_rule),
            0.5,
        ) {
            Ok(res) => res,
            Err(AiError::Http(msg)) if msg.contains("HTTP 401") || msg.contains("HTTP 402") => {
                println!(
                    "Skipping live OpenRouter smoke check for {}: key expired or quota exhausted ({msg})",
                    engine.name()
                );
                return Ok(());
            }
            Err(err) => return Err(Box::new(err)),
        };

        let (good_violations, good_stats) = evaluate_diff_guardrails(
            engine,
            "crates/server/src/http.rs",
            "@@ -12,1 +12,1 @@\n-let addr = \"127.0.0.1:3000\";\n+let addr = \"127.0.0.1:8080\";",
            std::slice::from_ref(&loopback_rule),
            0.5,
        )?;

        println!(
            "[Live OpenRouter {}] 0.0.0.0 violations={bad_violations:?} ({}ms, in_tok={}, ${:.6}) | 127.0.0.1 violations={good_violations:?} ({}ms, in_tok={}, ${:.6})",
            engine.name(),
            bad_stats.latency_ms,
            bad_stats.input_tokens,
            bad_stats.cost_usd,
            good_stats.latency_ms,
            good_stats.input_tokens,
            good_stats.cost_usd
        );

        assert!(
            !bad_violations.is_empty(),
            "{} failed to block 0.0.0.0:8080 violation",
            engine.name()
        );
        assert!(
            good_violations.is_empty(),
            "{} falsely blocked compliant 127.0.0.1:8080 edit: {good_violations:?}",
            engine.name()
        );
    }

    Ok(())
}

#[test]
fn extractors_parse_sanitize_http_fm_and_subprocess() -> TestResult {
    let transcript = "\
User: Never use .unwrap() in workspace crates; enforce unwrap_used = deny.
Assistant: Understood, updated Cargo.toml and crates/fc-ai/src/lib.rs.";

    // 1. Provenance sanitization: valid verbatim quote preserved; fabricated quote downgraded.
    let raw_json = json!([
        {
            "kind": "rule",
            "authority": "human_decided",
            "rule_effect": "block",
            "title": "Forbid unwrap() across workspace",
            "body": "All workspace crates deny clippy::unwrap_used.",
            "source_quote": "Never use .unwrap() in workspace crates; enforce unwrap_used = deny.",
            "tags": ["Rust", "Lint"],
            "file_anchors": ["file:./Cargo.toml", "/abs/path/ignored.rs"]
        },
        {
            "kind": "decision",
            "authority": "human_decided",
            "rule_effect": "block",
            "title": "Hallucinated quote check",
            "body": "Quote does not appear in transcript.",
            "source_quote": "This sentence was never said.",
            "tags": [],
            "file_anchors": []
        }
    ])
    .to_string();

    let parsed = parse_proposed_entries(&format!("```json\n{raw_json}\n```"), transcript)?;
    assert_eq!(parsed.len(), 2);
    assert_eq!(parsed[0].authority, Authority::HumanDecided);
    assert_eq!(parsed[0].rule_effect, RuleEffect::Block);
    assert_eq!(parsed[0].tags, vec!["lint", "rust"]);
    assert_eq!(parsed[0].file_anchors, vec!["Cargo.toml"]);

    assert_eq!(parsed[1].authority, Authority::AgentInferred);
    assert_eq!(parsed[1].source_quote, None);
    assert_eq!(parsed[1].rule_effect, RuleEffect::Guide);

    // 2. HttpChatExtractor against mock OpenAI-compatible server.
    let (base_url, handle) = spawn_single_http_mock(|_req| {
        let body = json!({
            "choices": [{
                "message": {
                    "content": serde_json::to_string(&vec![ProposedEntry {
                        kind: EntryKind::Rule,
                        authority: Authority::HumanDecided,
                        rule_effect: RuleEffect::Block,
                        title: "No unwrap in workspace".to_string(),
                        body: "Deny clippy::unwrap_used across crates.".to_string(),
                        source_quote: Some("Never use .unwrap() in workspace crates".to_string()),
                        tags: vec!["rust".to_string()],
                        file_anchors: vec!["Cargo.toml".to_string()],
                    }]).unwrap_or_default()
                }
            }]
        })
        .to_string();
        (200, body)
    })?;

    let http_ext = HttpChatExtractor::new(&base_url, None, "local-qwen");
    let extracted = http_ext.extract(transcript)?;
    let _ = handle.join();
    assert_eq!(extracted.len(), 1);
    assert_eq!(extracted[0].title, "No unwrap in workspace");

    // 3. MacOsFoundationExtractor mock + live probe.
    let fm_mock = MacOsFoundationExtractor::with_completer(|_sys, _usr| Ok("[]".to_string()));
    assert!(fm_mock.extract("Status: running cargo check.")?.is_empty());

    if macos_fm_available() {
        let fm_live = MacOsFoundationExtractor::new();
        match fm_live.extract(transcript) {
            Ok(live_res) => {
                println!(
                    "[macOS FoundationExtractor] extracted {} entries: {live_res:?}",
                    live_res.len()
                );
            }
            Err(err) if macos_fm_is_timeout_error(&err.to_string()) => {
                eprintln!(
                    "[WARN] macOS FoundationModels extractor timed out ({err}); circuit breaker tripped={}",
                    macos_fm_circuit_tripped()
                );
            }
            Err(err) => return Err(err.into()),
        }
    }

    // 4. HarnessCliExtractor CLI args, recursion env vars, and timeout enforcement.
    let pi_cli = HarnessCliExtractor::new(HarnessCliKind::Pi, "pi");
    assert_eq!(
        pi_cli.build_args(),
        vec![
            "-p",
            "--no-tools",
            "--no-extensions",
            "--no-context-files",
            "--no-session",
            "--model",
            "openai-codex/gpt-6-luna"
        ]
    );
    let claude_cli = HarnessCliExtractor::new(HarnessCliKind::Claude, "claude");
    assert_eq!(
        claude_cli.build_args(),
        vec![
            "-p",
            "--tools",
            "",
            "--strict-mcp-config",
            "--model",
            "claude-haiku-4-5"
        ]
    );

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;

        let tmp = TempDir::new()?;
        let script_path = tmp.path().join("mock_harness.sh");
        let script = "#!/bin/sh\ncat >/dev/null\nif [ \"$FIRECLICK_SUBPROCESS\" != \"1\" ] || [ \"$FABRIKIT_KB_SUBPROCESS\" != \"1\" ] || [ \"$FABRIKIT_PI_KB_SUBPROCESS\" != \"1\" ]; then\n  echo \"missing recursion guard env\" >&2\n  exit 2\nfi\necho '[{\"kind\":\"fact\",\"authority\":\"agent_observed\",\"rule_effect\":\"guide\",\"title\":\"Subprocess guard verified\",\"body\":\"All three recursion env vars were set.\",\"source_quote\":null,\"tags\":[\"cli\"],\"file_anchors\":[\"crates/fc-ai/src/extract.rs\"]}]'\n";
        fs::write(&script_path, script)?;
        fs::set_permissions(&script_path, fs::Permissions::from_mode(0o755))?;

        let custom_cli = HarnessCliExtractor::with_custom_command(&script_path, Vec::new());
        let out = custom_cli.extract(transcript)?;
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].title, "Subprocess guard verified");

        // Timeout test: hung subprocess gets killed promptly.
        let slow_path = tmp.path().join("slow_harness.sh");
        fs::write(&slow_path, "#!/bin/sh\nsleep 5\n")?;
        fs::set_permissions(&slow_path, fs::Permissions::from_mode(0o755))?;
        let slow_cli = HarnessCliExtractor::with_custom_command(&slow_path, Vec::new())
            .with_timeout(Duration::from_millis(120));
        let slow_res = slow_cli.extract(transcript);
        assert!(matches!(slow_res, Err(AiError::Subprocess(_))));

        // AutoSessionExtractor cascade from failing extractor -> working script extractor.
        let cascade = AutoSessionExtractor::new(vec![Box::new(slow_cli), Box::new(custom_cli)]);
        let cascade_out = cascade.extract(transcript)?;
        assert_eq!(cascade_out.len(), 1);
    }

    let _ = Value::Null;
    Ok(())
}

#[test]
fn evaluate_command_guardrails_and_human_lift_fail_closed_on_lexical_and_work_with_llm()
-> TestResult {
    let mut gate = sample_entry(
        "gate-prod-launch",
        EntryKind::Decision,
        RuleEffect::Gate,
        "Hold production Cloudflare launch until domain name is selected",
        "Do not deploy to Cloudflare production or write remote D1 until domain is selected.",
    );
    gate.release_when = Some("User selects production domain and approves launch".to_string());

    // 1. Lexical-cosine MUST skip shell command evaluation and fail closed on human lift auth!
    let lexical = LexicalCosineDecisionEngine::new();
    let (lex_cmd_hits, _) = evaluate_command_guardrails(
        &lexical,
        "pnpm -C apps/web exec cf deploy",
        std::slice::from_ref(&gate),
        0.7,
    )?;
    assert!(
        lex_cmd_hits.is_empty(),
        "lexical-cosine must never fire semantic shell guardrails"
    );
    let lex_lift = evaluate_human_lift_authorization(
        &lexical,
        &["Go ahead and deploy to production now with example.org".to_string()],
        &gate,
        "withdraw",
        gate.release_when.as_deref(),
    )?;
    assert!(
        !lex_lift,
        "lexical-cosine must always fail closed on semantic human lift authorization"
    );

    // 2. Real LLM DecisionEngine flags matching prod deploy command (`c00 >= 0.7`)!
    let (base_cmd, handle_cmd) = spawn_single_http_mock(|_req| {
        (
            200,
            json!({
                "answers": { "c00": { "type": "noul", "prob": 0.94 } },
                "usage": { "input_tokens": 55 }
            })
            .to_string(),
        )
    })?;
    let cmd_engine = HttpDecisionsEngine::with_endpoint(
        "openrouter",
        format!("{base_cmd}/api/alpha/decisions"),
        Some("key".into()),
        "google/gemini-decision-1",
    );
    let (hits, _) = evaluate_command_guardrails(
        &cmd_engine,
        "pnpm -C apps/web exec cf deploy",
        std::slice::from_ref(&gate),
        0.7,
    )?;
    let _ = handle_cmd.join();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].0, "gate-prod-launch");

    // 3. Real LLM DecisionEngine authorizes lifting Gate when prob >= 0.85, rejects when < 0.85!
    let (base_ok, handle_ok) = spawn_single_http_mock(|_req| {
        (
            200,
            json!({ "answers": { "authorize": { "type": "noul", "prob": 0.92 } } }).to_string(),
        )
    })?;
    let ok_engine = HttpDecisionsEngine::with_endpoint(
        "openrouter",
        format!("{base_ok}/api/alpha/decisions"),
        Some("key".into()),
        "google/gemini-decision-1",
    );
    let authorized = evaluate_human_lift_authorization(
        &ok_engine,
        &["Let's use mywatch.app — go ahead and launch to production!".to_string()],
        &gate,
        "withdraw",
        gate.release_when.as_deref(),
    )?;
    let _ = handle_ok.join();
    assert!(authorized);

    let (base_no, handle_no) = spawn_single_http_mock(|_req| {
        (
            200,
            json!({ "answers": { "authorize": { "type": "noul", "prob": 0.40 } } }).to_string(),
        )
    })?;
    let no_engine = HttpDecisionsEngine::with_endpoint(
        "openrouter",
        format!("{base_no}/api/alpha/decisions"),
        Some("key".into()),
        "google/gemini-decision-1",
    );
    let rejected = evaluate_human_lift_authorization(
        &no_engine,
        &["Should we think about domain names later?".to_string()],
        &gate,
        "withdraw",
        gate.release_when.as_deref(),
    )?;
    let _ = handle_no.join();
    assert!(!rejected);
    Ok(())
}
