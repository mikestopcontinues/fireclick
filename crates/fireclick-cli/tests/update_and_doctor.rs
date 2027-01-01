use std::collections::HashMap;
use std::fs;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::thread;
use std::time::{Duration, Instant};

use fireclick_cli::update::{
    HarnessKind, HarnessStatus, HostPaths, PLUGINS_ARCHIVE_ASSET, UpdateOptions,
    inspect_host_health, inspect_mcp_processes_for_host, platform_binary_asset,
    render_update_human, run_update,
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

fn sha256_hex(bytes: &[u8]) -> String {
    let mut h = Sha256::new();
    h.update(bytes);
    format!("{:x}", h.finalize())
}

fn write_executable_script(path: &Path, body: &str) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).expect("mkdir parent");
    }
    fs::write(path, body).expect("write script");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).expect("chmod");
    }
}

fn build_test_tar_gz(stage_dir: &Path, archive_path: &Path, entries: &[&str]) -> Vec<u8> {
    let status = Command::new("tar")
        .arg("-C")
        .arg(stage_dir)
        .arg("-czf")
        .arg(archive_path)
        .args(entries)
        .status()
        .expect("tar create");
    assert!(status.success(), "tar create failed");
    fs::read(archive_path).expect("read archive")
}

fn seed_plugin_tree(root: &Path, version: &str) {
    fs::create_dir_all(root.join(".claude-plugin")).expect("mkdir");
    fs::create_dir_all(root.join(".agents/plugins")).expect("mkdir");
    fs::create_dir_all(root.join("plugins/antigravity")).expect("mkdir");
    fs::create_dir_all(root.join("plugins/claude-code/.claude-plugin")).expect("mkdir");
    fs::create_dir_all(root.join("plugins/codex/.codex-plugin")).expect("mkdir");
    fs::create_dir_all(root.join("plugins/grok/.grok-plugin")).expect("mkdir");
    fs::create_dir_all(root.join("plugins/pi")).expect("mkdir");
    fs::create_dir_all(root.join("plugins/pi-roam")).expect("mkdir");

    fs::write(
        root.join(".claude-plugin/marketplace.json"),
        r#"{"name":"fireclick-plugins"}"#,
    )
    .expect("write");
    fs::write(
        root.join(".agents/plugins/marketplace.json"),
        r#"{"name":"fireclick-plugins"}"#,
    )
    .expect("write");
    fs::write(
        root.join("plugins/antigravity/plugin.json"),
        json!({"name": "fireclick", "version": version}).to_string(),
    )
    .expect("write");
    fs::write(
        root.join("plugins/claude-code/.claude-plugin/plugin.json"),
        json!({"name": "fireclick", "version": version}).to_string(),
    )
    .expect("write");
    fs::write(
        root.join("plugins/codex/.codex-plugin/plugin.json"),
        json!({"name": "fireclick", "version": version}).to_string(),
    )
    .expect("write");
    fs::write(
        root.join("plugins/grok/.grok-plugin/plugin.json"),
        json!({"name": "fireclick", "version": version}).to_string(),
    )
    .expect("write");
    fs::write(
        root.join("plugins/pi/package.json"),
        json!({"name": "fireclick-pi", "version": version}).to_string(),
    )
    .expect("write");
    fs::write(
        root.join("plugins/pi/index.ts"),
        "export default () => {};\n",
    )
    .expect("write");
    fs::write(
        root.join("plugins/pi/model-keys.ts"),
        "export const MODEL_KEYS_OK = true;\n",
    )
    .expect("write");
    fs::write(
        root.join("plugins/pi-roam/package.json"),
        json!({"name": "fireclick-pi-roam", "version": version}).to_string(),
    )
    .expect("write");
    fs::write(
        root.join("plugins/pi-roam/plugin.json"),
        json!({"name": "fireclick.harness", "version": version}).to_string(),
    )
    .expect("write");
    for rel in ["plugin.ts", "core.ts", "model-keys.ts", "worker.ts"] {
        fs::write(
            root.join("plugins/pi-roam").join(rel),
            "export const ROAM_FILE_OK = true;\n",
        )
        .expect("write");
    }
}

struct MockHttpServer {
    addr: String,
    stop: Arc<AtomicBool>,
    handle: Option<thread::JoinHandle<()>>,
}

impl MockHttpServer {
    fn start(routes: HashMap<String, (u16, Vec<u8>)>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind 127.0.0.1:0");
        listener.set_nonblocking(true).expect("nonblocking");
        let addr = format!("http://{}", listener.local_addr().expect("local_addr"));
        let stop = Arc::new(AtomicBool::new(false));
        let stop_bg = Arc::clone(&stop);

        let handle = thread::spawn(move || {
            while !stop_bg.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        let _ = stream.set_nonblocking(false);
                        let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                        let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));
                        let mut req_buf = Vec::with_capacity(1024);
                        let mut chunk = [0_u8; 1024];
                        loop {
                            match stream.read(&mut chunk) {
                                Ok(0) => break,
                                Ok(n) => {
                                    req_buf.extend_from_slice(&chunk[..n]);
                                    if req_buf.windows(4).any(|w| w == b"\r\n\r\n")
                                        || req_buf.len() >= 16_384
                                    {
                                        break;
                                    }
                                }
                                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                                Err(_) => break,
                            }
                        }
                        if !req_buf.is_empty() {
                            let req_str = String::from_utf8_lossy(&req_buf);
                            let path = req_str
                                .lines()
                                .next()
                                .and_then(|l| l.split_whitespace().nth(1))
                                .unwrap_or("/");
                            let (status, body) = routes
                                .get(path)
                                .cloned()
                                .unwrap_or_else(|| (404, b"not found".to_vec()));
                            let reason = if status == 200 { "OK" } else { "Not Found" };
                            let header = format!(
                                "HTTP/1.1 {status} {reason}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                                body.len()
                            );
                            let _ = stream.write_all(header.as_bytes());
                            let _ = stream.write_all(&body);
                            let _ = stream.flush();
                            let _ = stream.shutdown(std::net::Shutdown::Write);
                        }
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(10));
                    }
                    Err(_) => break,
                }
            }
        });

        Self {
            addr,
            stop,
            handle: Some(handle),
        }
    }
}

impl Drop for MockHttpServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

#[test]
fn inspect_host_health_flags_stale_codex_broken_antigravity_and_missing_pi() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = tmp.path().join("home");
    let fc_home = home.join(".agents/fireclick");
    let bin_dir = fc_home.join("bin");
    fs::create_dir_all(&bin_dir).expect("mkdir");

    // Fake installed fireclick binary reporting 0.6.0.
    write_executable_script(
        &bin_dir.join("fireclick"),
        "#!/bin/sh\necho '{\"name\":\"fireclick\",\"version\":\"0.6.0\"}'\n",
    );

    // 1. Antigravity: broken symlink.
    fs::create_dir_all(home.join(".gemini/config/plugins")).expect("mkdir");
    #[cfg(unix)]
    std::os::unix::fs::symlink(
        tmp.path().join("does-not-exist"),
        home.join(".gemini/config/plugins/fireclick"),
    )
    .expect("symlink");

    // 2. Claude Code: up-to-date 0.6.0.
    let claude_install = home.join(".claude/plugins/cache/fireclick-plugins/fireclick/0.6.0");
    fs::create_dir_all(claude_install.join(".claude-plugin")).expect("mkdir");
    fs::write(
        home.join(".claude/plugins/installed_plugins.json"),
        json!({
            "plugins": {
                "fireclick@fireclick-plugins": [{
                    "version": "0.6.0",
                    "installPath": claude_install
                }]
            }
        })
        .to_string(),
    )
    .expect("write");

    // 3. Codex: stale 0.4.3 cached.
    let codex_cache = home.join(".codex/plugins/cache/fireclick-plugins/fireclick/0.4.3");
    fs::create_dir_all(codex_cache.join(".codex-plugin")).expect("mkdir");
    fs::write(
        codex_cache.join(".codex-plugin/plugin.json"),
        r#"{"name":"fireclick","version":"0.4.3"}"#,
    )
    .expect("write");
    fs::write(
        home.join(".codex/config.toml"),
        "[plugins.\"fireclick@fireclick-plugins\"]\nenabled = true\n",
    )
    .expect("write");

    // 4. Grok: not detected at all.
    // 5. Pi: detected via ~/.pi dir, but fireclick missing from settings.json.
    fs::create_dir_all(home.join(".pi/agent")).expect("mkdir");
    fs::write(home.join(".pi/agent/settings.json"), r#"{"packages":[]}"#).expect("write");

    let paths = HostPaths {
        home_dir: home,
        fireclick_home: fc_home,
        path_env: "/usr/bin:/bin".to_string(),
    };
    let health = inspect_host_health(&paths, "0.6.0", false, None);
    assert!(!health.all_ok);
    assert_eq!(health.installed_binary_version.as_deref(), Some("0.6.0"));

    let by_kind = |k: HarnessKind| {
        health
            .harnesses
            .iter()
            .find(|h| h.harness == k)
            .expect("harness present")
    };
    assert_eq!(
        by_kind(HarnessKind::Antigravity).status,
        HarnessStatus::BrokenSymlink
    );
    assert_eq!(by_kind(HarnessKind::Claude).status, HarnessStatus::Ok);
    assert_eq!(by_kind(HarnessKind::Codex).status, HarnessStatus::Stale);
    assert_eq!(
        by_kind(HarnessKind::Codex).installed_version.as_deref(),
        Some("0.4.3")
    );
    assert_eq!(
        by_kind(HarnessKind::Grok).status,
        HarnessStatus::NotInstalled
    );
    assert_eq!(by_kind(HarnessKind::Pi).status, HarnessStatus::Missing);
}

#[test]
fn update_downloads_verifies_sha256_stages_plugins_reconciles_harnesses_and_rejects_tampering() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = tmp.path().join("home");
    let fc_home = home.join(".agents/fireclick");
    let fake_bin_dir = tmp.path().join("fake-path");
    fs::create_dir_all(home.join(".gemini/config/plugins")).expect("mkdir");
    fs::create_dir_all(home.join(".pi/agent")).expect("mkdir");
    fs::write(
        home.join(".pi/agent/settings.json"),
        r#"{"packages":["npm:example"]}"#,
    )
    .expect("write");
    fs::create_dir_all(&fake_bin_dir).expect("mkdir");

    // Stage fake v0.9.0 binary + plugins archives for mock release server.
    let dist_stage = tmp.path().join("dist-stage");
    let bin_stage = dist_stage.join("bin-pkg");
    let plugins_stage = dist_stage.join("plugins-pkg");
    fs::create_dir_all(&bin_stage).expect("mkdir");
    write_executable_script(
        &bin_stage.join("fireclick"),
        "#!/bin/sh\necho '{\"name\":\"fireclick\",\"version\":\"0.9.0\"}'\n",
    );
    seed_plugin_tree(&plugins_stage, "0.9.0");

    let bin_asset = platform_binary_asset().expect("supported platform");
    let bin_tar = build_test_tar_gz(&bin_stage, &dist_stage.join(bin_asset), &["fireclick"]);
    let bin_sha = format!("{}  {bin_asset}\n", sha256_hex(&bin_tar));
    let plugins_tar = build_test_tar_gz(
        &plugins_stage,
        &dist_stage.join(PLUGINS_ARCHIVE_ASSET),
        &[".claude-plugin", ".agents", "plugins"],
    );
    let plugins_sha = format!("{}  {PLUGINS_ARCHIVE_ASSET}\n", sha256_hex(&plugins_tar));

    let mut routes: HashMap<String, (u16, Vec<u8>)> = HashMap::new();
    routes.insert(
        "/api/latest".to_string(),
        (200, br#"{"tag_name":"v0.9.0"}"#.to_vec()),
    );
    routes.insert(format!("/ok/{bin_asset}"), (200, bin_tar.clone()));
    routes.insert(
        format!("/ok/{bin_asset}.sha256"),
        (200, bin_sha.into_bytes()),
    );
    routes.insert(
        format!("/ok/{PLUGINS_ARCHIVE_ASSET}"),
        (200, plugins_tar.clone()),
    );
    routes.insert(
        format!("/ok/{PLUGINS_ARCHIVE_ASSET}.sha256"),
        (200, plugins_sha.into_bytes()),
    );
    routes.insert(format!("/tampered/{bin_asset}"), (200, bin_tar));
    routes.insert(
        format!("/tampered/{bin_asset}.sha256"),
        (
            200,
            format!("{}  {bin_asset}\n", "0".repeat(64)).into_bytes(),
        ),
    );

    let server = MockHttpServer::start(routes);
    let paths = HostPaths {
        home_dir: home.clone(),
        fireclick_home: fc_home.clone(),
        path_env: format!("{}:/usr/bin:/bin", fake_bin_dir.display()),
    };

    // 1. Negative control: tampered SHA-256 MUST fail and install nothing.
    let tampered_err = run_update(
        &paths,
        &UpdateOptions {
            api_url: Some(format!("{}/api/latest", server.addr)),
            release_base_url: Some(format!("{}/tampered", server.addr)),
            ..UpdateOptions::default()
        },
    );
    assert!(tampered_err.is_err(), "tampered archive must be rejected");
    assert!(!fc_home.join("bin/fireclick").exists());

    // 2. Check-only mode reports update_available without modifying disk.
    let check_rep = run_update(
        &paths,
        &UpdateOptions {
            check_only: true,
            api_url: Some(format!("{}/api/latest", server.addr)),
            release_base_url: Some(format!("{}/ok", server.addr)),
            ..UpdateOptions::default()
        },
    )
    .expect("check_only");
    assert!(!check_rep.health.all_ok);
    assert_eq!(check_rep.target_version, "0.9.0");
    assert!(!fc_home.join("bin/fireclick").exists());

    // 3. Full update downloads, verifies, stages, and reconciles Antigravity + Pi.
    let rep = run_update(
        &paths,
        &UpdateOptions {
            api_url: Some(format!("{}/api/latest", server.addr)),
            release_base_url: Some(format!("{}/ok", server.addr)),
            ..UpdateOptions::default()
        },
    )
    .expect("update ok");
    assert!(rep.binary_updated);
    assert!(rep.plugins_updated);
    assert!(rep.health.all_ok, "expected all_ok, got: {:?}", rep.health);
    assert_eq!(
        rep.health.installed_binary_version.as_deref(),
        Some("0.9.0")
    );
    assert_eq!(rep.health.staged_plugins_version.as_deref(), Some("0.9.0"));

    // Verify Pi settings preserved existing package and appended staged fireclick plugin.
    let pi_settings: Value = serde_json::from_str(
        &fs::read_to_string(home.join(".pi/agent/settings.json")).expect("read pi settings"),
    )
    .expect("parse pi settings");
    let pkgs = pi_settings["packages"].as_array().expect("packages array");
    assert_eq!(pkgs.len(), 2);
    assert_eq!(pkgs[0].as_str(), Some("npm:example"));
    assert_eq!(
        pkgs[1].as_str(),
        Some(
            PathBuf::from(&fc_home)
                .join("plugins/plugins/pi")
                .to_string_lossy()
                .as_ref()
        )
    );

    // 4. Re-running `fireclick update` is an idempotent no-op.
    let noop_rep = run_update(
        &paths,
        &UpdateOptions {
            api_url: Some(format!("{}/api/latest", server.addr)),
            release_base_url: Some(format!("{}/ok", server.addr)),
            ..UpdateOptions::default()
        },
    )
    .expect("noop update");
    assert!(!noop_rep.binary_updated);
    assert!(!noop_rep.plugins_updated);
    assert!(noop_rep.health.all_ok);
}

#[test]
fn update_from_repo_installs_offline_and_targets_specific_harness() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let repo = tmp.path().join("repo");
    seed_plugin_tree(&repo, "0.7.1");
    fs::write(
        repo.join("Cargo.toml"),
        "[workspace.package]\nversion = \"0.7.1\"\n",
    )
    .expect("write Cargo.toml");
    write_executable_script(
        &repo.join("target/release/fireclick"),
        "#!/bin/sh\necho '{\"name\":\"fireclick\",\"version\":\"0.7.1\"}'\n",
    );

    let home = tmp.path().join("home");
    let fc_home = home.join(".agents/fireclick");
    fs::create_dir_all(home.join(".gemini/config/plugins")).expect("mkdir");
    fs::create_dir_all(home.join(".pi/agent")).expect("mkdir");
    fs::write(home.join(".pi/agent/settings.json"), r#"{"packages":[]}"#).expect("write");

    let paths = HostPaths {
        home_dir: home.clone(),
        fireclick_home: fc_home.clone(),
        path_env: "/usr/bin:/bin".to_string(),
    };

    // Seed an executable launcher script inside repo plugins to prove permissions survive staging.
    write_executable_script(
        &repo.join("plugins/antigravity/scripts/fireclick.sh"),
        "#!/bin/sh\necho ok\n",
    );

    // Update only Antigravity from local repo: must stage atomically into fc_home/plugins
    // and wire the live symlink to fc_home/plugins (never directly to the mutable repo checkout).
    let rep = run_update(
        &paths,
        &UpdateOptions {
            harnesses: vec![HarnessKind::Antigravity],
            from_repo: Some(repo.clone()),
            ..UpdateOptions::default()
        },
    )
    .expect("from_repo update");

    assert!(rep.binary_updated);
    assert!(rep.plugins_updated);
    assert_eq!(rep.health.staged_plugins_version.as_deref(), Some("0.7.1"));
    assert!(
        fc_home
            .join("plugins/.claude-plugin/marketplace.json")
            .is_file()
    );
    assert!(
        fc_home
            .join("plugins/.agents/plugins/marketplace.json")
            .is_file()
    );
    let staged_launcher = fc_home.join("plugins/plugins/antigravity/scripts/fireclick.sh");
    assert!(staged_launcher.is_file());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_ne!(
            fs::metadata(&staged_launcher)
                .expect("stat")
                .permissions()
                .mode()
                & 0o111,
            0,
            "staged launcher script must retain executable bit"
        );
    }

    let agy = rep
        .health
        .harnesses
        .iter()
        .find(|h| h.harness == HarnessKind::Antigravity)
        .expect("agy");
    let pi = rep
        .health
        .harnesses
        .iter()
        .find(|h| h.harness == HarnessKind::Pi)
        .expect("pi");
    assert_eq!(agy.status, HarnessStatus::Ok);
    assert_eq!(
        agy.source_path.as_deref(),
        Some(
            fc_home
                .join("plugins/plugins/antigravity")
                .to_string_lossy()
                .as_ref()
        ),
        "live Antigravity link must point to staged ~/.agents/fireclick/plugins, not mutable repo checkout"
    );
    assert_eq!(pi.status, HarnessStatus::Missing);
}

#[test]
fn update_never_downgrades_newer_local_build_against_older_remote_release() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = tmp.path().join("home");
    let fc_home = home.join(".agents/fireclick");
    let bin_dir = fc_home.join("bin");
    fs::create_dir_all(&bin_dir).expect("mkdir");
    write_executable_script(
        &bin_dir.join("fireclick"),
        "#!/bin/sh\necho '{\"name\":\"fireclick\",\"version\":\"0.7.0\"}'\n",
    );

    let mut routes: HashMap<String, (u16, Vec<u8>)> = HashMap::new();
    routes.insert(
        "/api/latest".to_string(),
        (200, br#"{"tag_name":"v0.5.4"}"#.to_vec()),
    );
    let server = MockHttpServer::start(routes);

    let paths = HostPaths {
        home_dir: home,
        fireclick_home: fc_home,
        path_env: "/usr/bin:/bin".to_string(),
    };

    let check = run_update(
        &paths,
        &UpdateOptions {
            check_only: true,
            api_url: Some(format!("{}/api/latest", server.addr)),
            ..UpdateOptions::default()
        },
    )
    .expect("check ok");
    assert!(check.health.all_ok);
    assert_eq!(check.target_version, "0.7.0");

    let rep = run_update(
        &paths,
        &UpdateOptions {
            api_url: Some(format!("{}/api/latest", server.addr)),
            ..UpdateOptions::default()
        },
    )
    .expect("update no-op ok");
    assert!(!rep.binary_updated);
    assert!(!rep.plugins_updated);
    assert!(rep.health.all_ok);
    assert_eq!(rep.target_version, "0.7.0");
}

#[test]
fn update_stage_only_stages_binary_and_plugins_without_touching_harness_configs() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = tmp.path().join("home");
    let fc_home = home.join(".agents/fireclick");
    let fake_bin_dir = tmp.path().join("fake-path");
    fs::create_dir_all(home.join(".gemini/config/plugins")).expect("mkdir agy");
    fs::create_dir_all(home.join(".pi/agent")).expect("mkdir pi");
    fs::create_dir_all(home.join(".codex")).expect("mkdir codex");
    fs::create_dir_all(&fake_bin_dir).expect("mkdir fake bin");

    let pi_settings_path = home.join(".pi/agent/settings.json");
    let pi_settings_orig = "{\n  \"packages\": [\"npm:example\"]\n}\n";
    fs::write(&pi_settings_path, pi_settings_orig).expect("write pi settings");

    let codex_cfg_path = home.join(".codex/config.toml");
    let codex_cfg_orig = "# managed by fleet tool\nmodel = \"gpt-6.3\"\n";
    fs::write(&codex_cfg_path, codex_cfg_orig).expect("write codex cfg");

    // Stage mock v0.9.2 release archives.
    let dist_stage = tmp.path().join("dist-stage");
    let bin_stage = dist_stage.join("bin-pkg");
    let plugins_stage = dist_stage.join("plugins-pkg");
    fs::create_dir_all(&bin_stage).expect("mkdir bin_stage");
    write_executable_script(
        &bin_stage.join("fireclick"),
        "#!/bin/sh\necho '{\"name\":\"fireclick\",\"version\":\"0.9.2\"}'\n",
    );
    seed_plugin_tree(&plugins_stage, "0.9.2");

    let bin_asset = platform_binary_asset().expect("supported platform");
    let bin_tar = build_test_tar_gz(&bin_stage, &dist_stage.join(bin_asset), &["fireclick"]);
    let bin_sha = format!("{}  {bin_asset}\n", sha256_hex(&bin_tar));
    let plugins_tar = build_test_tar_gz(
        &plugins_stage,
        &dist_stage.join(PLUGINS_ARCHIVE_ASSET),
        &[".claude-plugin", ".agents", "plugins"],
    );
    let plugins_sha = format!("{}  {PLUGINS_ARCHIVE_ASSET}\n", sha256_hex(&plugins_tar));

    let mut routes: HashMap<String, (u16, Vec<u8>)> = HashMap::new();
    routes.insert(
        "/api/latest".to_string(),
        (200, br#"{"tag_name":"v0.9.2"}"#.to_vec()),
    );
    routes.insert(format!("/ok/{bin_asset}"), (200, bin_tar));
    routes.insert(
        format!("/ok/{bin_asset}.sha256"),
        (200, bin_sha.into_bytes()),
    );
    routes.insert(format!("/ok/{PLUGINS_ARCHIVE_ASSET}"), (200, plugins_tar));
    routes.insert(
        format!("/ok/{PLUGINS_ARCHIVE_ASSET}.sha256"),
        (200, plugins_sha.into_bytes()),
    );
    let server = MockHttpServer::start(routes);

    let paths = HostPaths {
        home_dir: home.clone(),
        fireclick_home: fc_home.clone(),
        path_env: format!("{}:/usr/bin:/bin", fake_bin_dir.display()),
    };

    // 1. Contradictory flags `--stage-only` + `--harness` MUST fail with usage error.
    let conflict_err = run_update(
        &paths,
        &UpdateOptions {
            stage_only: true,
            harnesses: vec![HarnessKind::Pi],
            api_url: Some(format!("{}/api/latest", server.addr)),
            release_base_url: Some(format!("{}/ok", server.addr)),
            ..UpdateOptions::default()
        },
    );
    assert!(
        conflict_err.is_err(),
        "--stage-only + --harness must be rejected"
    );

    // 2. `--check --stage-only` reports not-ok before staging without modifying disk.
    let pre_check = run_update(
        &paths,
        &UpdateOptions {
            check_only: true,
            stage_only: true,
            api_url: Some(format!("{}/api/latest", server.addr)),
            release_base_url: Some(format!("{}/ok", server.addr)),
            ..UpdateOptions::default()
        },
    )
    .expect("pre check stage-only");
    assert!(pre_check.stage_only);
    assert!(!pre_check.health.all_ok);
    assert!(!fc_home.join("bin/fireclick").exists());

    // 3. `--stage-only` installs binary + stages plugins, reports `all_ok: true` even when
    //    harnesses are unmanaged/uninstalled, and leaves every harness config untouched.
    let rep = run_update(
        &paths,
        &UpdateOptions {
            stage_only: true,
            api_url: Some(format!("{}/api/latest", server.addr)),
            release_base_url: Some(format!("{}/ok", server.addr)),
            ..UpdateOptions::default()
        },
    )
    .expect("stage-only update ok");
    assert!(rep.stage_only);
    assert!(rep.binary_updated);
    assert!(rep.plugins_updated);
    assert_eq!(
        rep.mcp_recycled, 0,
        "isolated HostPaths update must never signal unrelated host MCP processes"
    );
    assert!(
        rep.health.all_ok,
        "stage-only must report all_ok=true once staged binary + plugins match target version even if harness configs are managed externally: {:?}",
        rep.health
    );
    assert_eq!(
        rep.health.installed_binary_version.as_deref(),
        Some("0.9.2")
    );
    assert_eq!(rep.health.staged_plugins_version.as_deref(), Some("0.9.2"));
    assert!(
        rep.actions
            .iter()
            .any(|a| a.target == "harnesses" && a.status == "skipped"),
        "expected skipped harnesses action, got: {:?}",
        rep.actions
    );
    assert!(!home.join(".gemini/config/plugins/fireclick").exists());
    assert_eq!(
        fs::read_to_string(&pi_settings_path).expect("read pi settings"),
        pi_settings_orig,
        "Pi settings.json must remain byte-for-byte untouched under --stage-only"
    );
    assert_eq!(
        fs::read_to_string(&codex_cfg_path).expect("read codex cfg"),
        codex_cfg_orig,
        "Codex config.toml must remain byte-for-byte untouched under --stage-only"
    );

    // 4. Post-staging `--check --stage-only` reports `all_ok: true` even while harnesses stay unwired.
    let post_check = run_update(
        &paths,
        &UpdateOptions {
            check_only: true,
            stage_only: true,
            api_url: Some(format!("{}/api/latest", server.addr)),
            release_base_url: Some(format!("{}/ok", server.addr)),
            ..UpdateOptions::default()
        },
    )
    .expect("post check stage-only");
    assert!(post_check.stage_only);
    assert!(post_check.health.all_ok);

    // 5. Re-running `--stage-only` is an idempotent no-op.
    let noop = run_update(
        &paths,
        &UpdateOptions {
            stage_only: true,
            api_url: Some(format!("{}/api/latest", server.addr)),
            release_base_url: Some(format!("{}/ok", server.addr)),
            ..UpdateOptions::default()
        },
    )
    .expect("noop stage-only");
    assert!(!noop.binary_updated);
    assert!(!noop.plugins_updated);
    assert!(noop.health.all_ok);

    // 6. STAGE-01 regression: deleting or skewing any one of the 5 staged manifests fails
    //    `--check --stage-only` and forces restaging on the next `--stage-only` run.
    let staged_pi_pkg = fc_home.join("plugins/plugins/pi/package.json");
    fs::remove_file(&staged_pi_pkg).expect("remove staged pi manifest");
    let broken_check = run_update(
        &paths,
        &UpdateOptions {
            check_only: true,
            stage_only: true,
            api_url: Some(format!("{}/api/latest", server.addr)),
            release_base_url: Some(format!("{}/ok", server.addr)),
            ..UpdateOptions::default()
        },
    )
    .expect("broken check stage-only");
    assert!(!broken_check.health.all_ok);
    assert_eq!(broken_check.health.staged_plugins_version, None);

    let repaired = run_update(
        &paths,
        &UpdateOptions {
            stage_only: true,
            api_url: Some(format!("{}/api/latest", server.addr)),
            release_base_url: Some(format!("{}/ok", server.addr)),
            ..UpdateOptions::default()
        },
    )
    .expect("repair incomplete staged bundle");
    assert!(repaired.plugins_updated);
    assert!(repaired.health.all_ok);
    assert!(staged_pi_pkg.is_file());

    // 7. STAGE-04 regression: pinned `--version` and `--plugins-only` agree between `--check` and apply.
    write_executable_script(
        &fc_home.join("bin/fireclick"),
        "#!/bin/sh\necho '{\"name\":\"fireclick\",\"version\":\"0.9.1\"}'\n",
    );
    let plugins_only_check = run_update(
        &paths,
        &UpdateOptions {
            check_only: true,
            stage_only: true,
            plugins_only: true,
            api_url: Some(format!("{}/api/latest", server.addr)),
            release_base_url: Some(format!("{}/ok", server.addr)),
            ..UpdateOptions::default()
        },
    )
    .expect("plugins-only stage check");
    assert!(
        plugins_only_check.health.all_ok,
        "staged plugins match latest v0.9.2 so --check --stage-only --plugins-only must be ok"
    );
    let plugins_only_human = render_update_human(&plugins_only_check);
    assert!(
        plugins_only_human.contains("requested staged artifacts are up-to-date"),
        "STAGE-08: expected artifact-scoped wording, got:\n{plugins_only_human}"
    );

    seed_plugin_tree(&fc_home.join("plugins"), "0.9.1");
    let pinned_check = run_update(
        &paths,
        &UpdateOptions {
            check_only: true,
            stage_only: true,
            version: Some("v0.9.1".to_string()),
            api_url: Some(format!("{}/api/latest", server.addr)),
            release_base_url: Some(format!("{}/ok", server.addr)),
            ..UpdateOptions::default()
        },
    )
    .expect("pinned version stage check");
    assert!(
        pinned_check.health.all_ok,
        "pinned --check --stage-only --version v0.9.1 must not fail just because v0.9.2 exists remotely"
    );

    // STAGE-05 regression (pinned standalone): standalone `--check --version v0.9.1` STILL
    // checks remote freshness when latest v0.9.2 exists, preserving master behavior.
    let clean_home = tmp.path().join("clean-standalone-home");
    let clean_fc_home = clean_home.join(".agents/fireclick");
    write_executable_script(
        &clean_fc_home.join("bin/fireclick"),
        "#!/bin/sh\necho '{\"name\":\"fireclick\",\"version\":\"0.9.1\"}'\n",
    );
    let clean_paths = HostPaths {
        home_dir: clean_home,
        fireclick_home: clean_fc_home,
        path_env: "/usr/bin:/bin".to_string(),
    };
    let standalone_pinned_check = run_update(
        &clean_paths,
        &UpdateOptions {
            check_only: true,
            plugins_only: true,
            version: Some("v0.9.1".to_string()),
            api_url: Some(format!("{}/api/latest", server.addr)),
            ..UpdateOptions::default()
        },
    )
    .expect("standalone pinned check");
    assert!(
        !standalone_pinned_check.health.all_ok,
        "standalone --check --plugins-only --version v0.9.1 must still flag published v0.9.2 drift"
    );

    // 8. STAGE-05 regression: standalone `--check --plugins-only --from-repo` still requires
    //    a matching installed binary (preserving master behavior outside --stage-only).
    let repo_v2 = tmp.path().join("repo-v2");
    seed_plugin_tree(&repo_v2, "0.9.2");
    fs::write(
        repo_v2.join("Cargo.toml"),
        "[workspace.package]\nversion = \"0.9.2\"\n",
    )
    .expect("write Cargo.toml");
    let empty_home = tmp.path().join("empty-home");
    let empty_paths = HostPaths {
        home_dir: empty_home.clone(),
        fireclick_home: empty_home.join(".agents/fireclick"),
        path_env: "/usr/bin:/bin".to_string(),
    };
    let standalone_check = run_update(
        &empty_paths,
        &UpdateOptions {
            check_only: true,
            plugins_only: true,
            from_repo: Some(repo_v2),
            ..UpdateOptions::default()
        },
    )
    .expect("standalone check");
    assert!(
        !standalone_check.health.all_ok,
        "standalone --check --plugins-only without installed binary must stay unhealthy"
    );

    // 9. STAGE-06 regression: local binary ahead of published release with mismatched staged
    //    plugins MUST fail honestly under `--stage-only`, and succeed once staged plugins match.
    write_executable_script(
        &fc_home.join("bin/fireclick"),
        "#!/bin/sh\necho '{\"name\":\"fireclick\",\"version\":\"0.9.3\"}'\n",
    );
    let ahead_mismatch = run_update(
        &paths,
        &UpdateOptions {
            stage_only: true,
            api_url: Some(format!("{}/api/latest", server.addr)),
            release_base_url: Some(format!("{}/ok", server.addr)),
            ..UpdateOptions::default()
        },
    )
    .expect("ahead mismatch stage-only");
    assert!(!ahead_mismatch.health.all_ok);
    assert!(
        ahead_mismatch
            .actions
            .iter()
            .any(|a| a.target == "plugins" && a.status == "failed"),
        "expected failed plugins action when ahead binary lacks matching staged plugins: {:?}",
        ahead_mismatch.actions
    );

    seed_plugin_tree(&fc_home.join("plugins"), "0.9.3");
    let ahead_match = run_update(
        &paths,
        &UpdateOptions {
            stage_only: true,
            api_url: Some(format!("{}/api/latest", server.addr)),
            release_base_url: Some(format!("{}/ok", server.addr)),
            ..UpdateOptions::default()
        },
    )
    .expect("ahead match stage-only");
    assert!(ahead_match.health.all_ok);
    assert!(
        ahead_match
            .actions
            .iter()
            .any(|a| a.target == "plugins" && a.status == "up_to_date")
    );
}

#[test]
fn update_cli_from_repo_stage_only_json_and_conflict_exit_codes() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let repo = tmp.path().join("repo");
    seed_plugin_tree(&repo, "0.9.2");
    fs::write(
        repo.join("Cargo.toml"),
        "[workspace.package]\nversion = \"0.9.2\"\n",
    )
    .expect("write Cargo.toml");
    write_executable_script(
        &repo.join("target/release/fireclick"),
        "#!/bin/sh\necho '{\"name\":\"fireclick\",\"version\":\"0.9.2\"}'\n",
    );
    write_executable_script(
        &repo.join("plugins/antigravity/scripts/fireclick.sh"),
        "#!/bin/sh\necho ok\n",
    );

    let home = tmp.path().join("home");
    let fc_home = home.join(".agents/fireclick");
    fs::create_dir_all(home.join(".gemini/config/plugins")).expect("mkdir agy");
    fs::create_dir_all(home.join(".pi/agent")).expect("mkdir pi");
    let pi_settings_path = home.join(".pi/agent/settings.json");
    fs::write(&pi_settings_path, "{\"packages\":[]}\n").expect("write pi");

    let fc_bin = env!("CARGO_BIN_EXE_fireclick");

    // 1. CLI `--stage-only --harness pi` AND `--stage-only --harness all` (STAGE-03) must exit 2
    //    with JSON errors before touching disk.
    for harness_arg in ["pi", "all"] {
        let conflict = Command::new(fc_bin)
            .args([
                "--json",
                "update",
                "--from-repo",
                &repo.display().to_string(),
                "--stage-only",
                "--harness",
                harness_arg,
            ])
            .env("HOME", &home)
            .env("FIRECLICK_HOME", &fc_home)
            .output()
            .expect("run conflict cli");
        assert_eq!(
            conflict.status.code(),
            Some(2),
            "expected exit 2 for --stage-only --harness {harness_arg}"
        );
        let err_json: Value =
            serde_json::from_slice(&conflict.stderr).expect("parse conflict json error");
        assert_eq!(err_json["isError"], json!(true));
        assert!(!fc_home.join("bin/fireclick").exists());
    }

    // 2. CLI `--from-repo <path> --stage-only --json` exits 0, stages binary + plugins, and
    //    leaves Antigravity and Pi untouched.
    let ok = Command::new(fc_bin)
        .args([
            "--json",
            "update",
            "--from-repo",
            &repo.display().to_string(),
            "--stage-only",
        ])
        .env("HOME", &home)
        .env("FIRECLICK_HOME", &fc_home)
        .output()
        .expect("run stage-only cli");
    assert_eq!(
        ok.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&ok.stderr)
    );
    let parsed: Value = serde_json::from_slice(&ok.stdout).expect("parse json report");
    assert_eq!(parsed["stage_only"], json!(true));
    assert_eq!(parsed["binary_updated"], json!(true));
    assert_eq!(parsed["plugins_updated"], json!(true));
    assert_eq!(parsed["mcp_recycled"], json!(0));
    assert_eq!(parsed["health"]["all_ok"], json!(true));
    assert_eq!(parsed["health"]["staged_plugins_version"], json!("0.9.2"));
    assert!(!home.join(".gemini/config/plugins/fireclick").exists());
    assert_eq!(
        fs::read_to_string(&pi_settings_path).expect("read pi"),
        "{\"packages\":[]}\n"
    );

    // 3. STAGE-07 CLI regression: if `--from-repo` has a stale binary whose `--version-json`
    //    does not match Cargo.toml, Phase 1 validation rejects it BEFORE touching disk (exit 2,
    //    JSON error, and previously installed v0.9.2 binary SHA-256 preserved untouched).
    let orig_installed_sha =
        sha256_hex(&fs::read(fc_home.join("bin/fireclick")).expect("read installed bin"));
    write_executable_script(
        &repo.join("target/release/fireclick"),
        "#!/bin/sh\necho '{\"name\":\"fireclick\",\"version\":\"0.9.1\"}'\n",
    );
    let stale_bin_run = Command::new(fc_bin)
        .args([
            "--json",
            "update",
            "--from-repo",
            &repo.display().to_string(),
            "--stage-only",
            "--force",
        ])
        .env("HOME", &home)
        .env("FIRECLICK_HOME", &fc_home)
        .output()
        .expect("run stale bin cli");
    assert_eq!(
        stale_bin_run.status.code(),
        Some(2),
        "mismatched repo binary must fail Phase 1 validation with exit 2, stderr: {}",
        String::from_utf8_lossy(&stale_bin_run.stderr)
    );
    let stale_err: Value =
        serde_json::from_slice(&stale_bin_run.stderr).expect("parse stale binary json error");
    assert_eq!(stale_err["isError"], json!(true));
    assert_eq!(
        sha256_hex(&fs::read(fc_home.join("bin/fireclick")).expect("read preserved bin")),
        orig_installed_sha,
        "working installed v0.9.2 binary must remain untouched when repo binary version mismatches"
    );
}

#[cfg(unix)]
#[test]
fn update_validates_plugins_before_binary_swap_and_recycles_only_matching_mcp_process() {
    struct ChildGuard(Child);
    impl Drop for ChildGuard {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    let tmp = tempfile::tempdir().expect("tempdir");

    // Compile a tiny (~490 KB) real native Mach-O/ELF binary so kernel exe inspection
    // (`proc_pidpath` on macOS, `/proc/<pid>/exe` on Linux) is exercised at full speed without
    // hashing the ~130 MB debug CLI binary under unoptimized SHA-256.
    let stub_src = tmp.path().join("stub_fireclick.rs");
    let stub_bin = tmp.path().join("stub_fireclick");
    fs::write(
        &stub_src,
        r##"fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.iter().any(|a| a == "--version-json") {
        println!(r#"{{"name":"fireclick","version":"0.9.1"}}"#);
        return;
    }
    let mut buf = String::new();
    let _ = std::io::stdin().read_line(&mut buf);
}
"##,
    )
    .expect("write stub src");
    let rustc = std::env::var("RUSTC").unwrap_or_else(|_| "rustc".to_string());
    let compile_status = Command::new(&rustc)
        .args(["-o"])
        .arg(&stub_bin)
        .arg(&stub_src)
        .status()
        .expect("run rustc for stub binary");
    assert!(compile_status.success(), "rustc failed to build test stub");

    let home_a = tmp.path().join("home-a");
    let fc_a = home_a.join(".agents/fireclick");
    let bin_a = fc_a.join("bin/fireclick");
    fs::create_dir_all(bin_a.parent().expect("parent")).expect("mkdir bin_a");
    fs::copy(&stub_bin, &bin_a).expect("copy bin_a");

    let home_b = tmp.path().join("home-b");
    let fc_b = home_b.join(".agents/fireclick");
    let bin_b = fc_b.join("bin/fireclick");
    fs::create_dir_all(bin_b.parent().expect("parent")).expect("mkdir bin_b");
    fs::copy(&stub_bin, &bin_b).expect("copy bin_b");

    let paths_a = HostPaths {
        home_dir: home_a.clone(),
        fireclick_home: fc_a.clone(),
        path_env: "/usr/bin:/bin".to_string(),
    };
    let paths_b = HostPaths {
        home_dir: home_b.clone(),
        fireclick_home: fc_b.clone(),
        path_env: "/usr/bin:/bin".to_string(),
    };

    // 1. Matching absolute path `bin_a mcp` -> MUST be recycled.
    let mut proc_a_abs = ChildGuard(
        Command::new(&bin_a)
            .arg("mcp")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn target abs mcp"),
    );
    // 2. Matching bare argv0 `fireclick mcp` launched via PATH from `bin_a` -> MUST be recycled
    //    via kernel-verified exe identity even though `paths_a.path_env` excludes `fc_a/bin`.
    let mut proc_a_bare = ChildGuard(
        Command::new("fireclick")
            .arg("mcp")
            .env(
                "PATH",
                format!("{}:/usr/bin:/bin", fc_a.join("bin").display()),
            )
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn target bare mcp"),
    );
    // 3. Matching `bin_a --cwd "/tmp/project dir" mcp` (whitespace inside --cwd) -> MUST be recycled.
    let mut proc_a_cwd_space_mcp = ChildGuard(
        Command::new(&bin_a)
            .args(["--cwd", "/tmp/project dir", "mcp"])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn target cwd-with-space mcp"),
    );
    // 4. Same binary `bin_a` running non-MCP subcommand (`ui --filter mcp`) -> MUST NOT be recycled.
    let mut proc_a_ui = ChildGuard(
        Command::new(&bin_a)
            .args(["ui", "--filter", "mcp"])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn decoy ui --filter mcp"),
    );
    // 5. Same binary `bin_a` with whitespace-containing --cwd ending in `mcp` before `ui`
    //    (`--cwd "/tmp/project mcp" ui`) -> MUST NOT be recycled (proves native argv boundaries!).
    let mut proc_a_cwd_space_ui = ChildGuard(
        Command::new(&bin_a)
            .args(["--cwd", "/tmp/project mcp", "ui"])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn decoy cwd-ending-in-mcp ui"),
    );
    // 6. Different installation `bin_b mcp` -> MUST NOT be recycled.
    let mut proc_b_mcp = ChildGuard(
        Command::new(&bin_b)
            .arg("mcp")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn unrelated install mcp"),
    );

    let pid_a_abs = proc_a_abs.0.id();
    let pid_a_bare = proc_a_bare.0.id();
    let pid_a_cwd_space_mcp = proc_a_cwd_space_mcp.0.id();
    let pid_a_ui = proc_a_ui.0.id();
    let pid_a_cwd_space_ui = proc_a_cwd_space_ui.0.id();
    let pid_b_mcp = proc_b_mcp.0.id();

    // Wait briefly until kernel inspection sees the exact matching MCP PIDs for each installation.
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let seen_a = inspect_mcp_processes_for_host(&paths_a);
        let seen_b = inspect_mcp_processes_for_host(&paths_b);
        if seen_a.iter().any(|p| p.pid == pid_a_abs)
            && seen_a.iter().any(|p| p.pid == pid_a_bare)
            && seen_a.iter().any(|p| p.pid == pid_a_cwd_space_mcp)
            && seen_b.iter().any(|p| p.pid == pid_b_mcp)
        {
            assert!(
                !seen_a.iter().any(|p| p.pid == pid_a_ui),
                "non-MCP subcommand `ui --filter mcp` should be excluded from MCP inspection"
            );
            assert!(
                !seen_a.iter().any(|p| p.pid == pid_a_cwd_space_ui),
                "non-MCP `--cwd '/tmp/project mcp' ui` should be excluded from MCP inspection"
            );
            assert!(
                !seen_a.iter().any(|p| p.pid == pid_b_mcp),
                "installation A should exclude installation B's MCP process"
            );
            assert!(
                !seen_b.iter().any(|p| p.pid == pid_a_abs
                    || p.pid == pid_a_bare
                    || p.pid == pid_a_cwd_space_mcp),
                "installation B should exclude installation A's MCP processes"
            );
            break;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for spawned MCP processes; seen_a={seen_a:?}, seen_b={seen_b:?}"
        );
        thread::sleep(Duration::from_millis(50));
    }

    // Build a `--from-repo` update targeting v9.9.9.
    let repo = tmp.path().join("repo-v999");
    seed_plugin_tree(&repo, "9.9.9");
    fs::write(
        repo.join("Cargo.toml"),
        "[workspace.package]\nversion = \"9.9.9\"\n",
    )
    .expect("write Cargo.toml");

    let orig_bin_a_sha = sha256_hex(&fs::read(&bin_a).expect("read orig bin_a"));

    // 1. STAGE-07 negative control (stale binary version): repo binary reporting v0.9.1 for
    //    target v9.9.9 MUST fail Phase 1 validation BEFORE replacing `bin_a`, staging plugins,
    //    or recycling any live MCP process!
    write_executable_script(
        &repo.join("target/release/fireclick"),
        "#!/bin/sh\necho '{\"name\":\"fireclick\",\"version\":\"0.9.1\"}'\n",
    );
    let bad_bin_res = run_update(
        &paths_a,
        &UpdateOptions {
            from_repo: Some(repo.clone()),
            stage_only: true,
            ..UpdateOptions::default()
        },
    );
    assert!(
        bad_bin_res.is_err(),
        "mismatched binary version should abort before committing binary or plugins"
    );
    assert_eq!(
        sha256_hex(&fs::read(&bin_a).expect("read bin_a after stale binary failure")),
        orig_bin_a_sha,
        "binary should remain untouched when candidate binary fails version validation"
    );
    assert!(
        !fc_a.join("plugins").exists(),
        "plugins should not be staged when candidate binary fails validation"
    );
    assert!(proc_a_abs.0.try_wait().expect("try_wait a_abs").is_none());
    assert!(proc_a_bare.0.try_wait().expect("try_wait a_bare").is_none());
    assert!(
        proc_a_cwd_space_mcp
            .0
            .try_wait()
            .expect("try_wait a_cwd_space_mcp")
            .is_none()
    );

    // 2. STAGE-07 negative control (broken plugin bundle): valid v9.9.9 binary paired with a
    //    missing pi manifest MUST abort BEFORE replacing `bin_a` or signaling any process.
    write_executable_script(
        &repo.join("target/release/fireclick"),
        "#!/bin/sh\necho '{\"name\":\"fireclick\",\"version\":\"9.9.9\"}'\n",
    );
    fs::remove_file(repo.join("plugins/pi/package.json")).expect("break pi manifest");
    let bad_res = run_update(
        &paths_a,
        &UpdateOptions {
            from_repo: Some(repo.clone()),
            stage_only: true,
            ..UpdateOptions::default()
        },
    );
    assert!(
        bad_res.is_err(),
        "incomplete plugin bundle should fail before committing binary"
    );
    assert_eq!(
        sha256_hex(&fs::read(&bin_a).expect("read bin_a after failed update")),
        orig_bin_a_sha,
        "binary should remain untouched when plugin bundle validation fails"
    );
    assert!(proc_a_abs.0.try_wait().expect("try_wait a_abs").is_none());
    assert!(proc_a_bare.0.try_wait().expect("try_wait a_bare").is_none());
    assert!(
        proc_a_cwd_space_mcp
            .0
            .try_wait()
            .expect("try_wait a_cwd_space_mcp")
            .is_none()
    );
    assert!(proc_a_ui.0.try_wait().expect("try_wait a_ui").is_none());
    assert!(
        proc_a_cwd_space_ui
            .0
            .try_wait()
            .expect("try_wait a_cwd_space_ui")
            .is_none()
    );
    assert!(proc_b_mcp.0.try_wait().expect("try_wait b_mcp").is_none());

    // 3. Repair the plugin bundle and retry: binary commits, ONLY the 3 matching MCP processes
    //    (`proc_a_abs`, `proc_a_bare`, `proc_a_cwd_space_mcp`) are recycled, while `proc_a_ui`,
    //    `proc_a_cwd_space_ui`, and `proc_b_mcp` stay alive!
    fs::write(
        repo.join("plugins/pi/package.json"),
        json!({"name": "fireclick-pi", "version": "9.9.9"}).to_string(),
    )
    .expect("restore pi manifest");

    let rep = run_update(
        &paths_a,
        &UpdateOptions {
            from_repo: Some(repo),
            stage_only: true,
            ..UpdateOptions::default()
        },
    )
    .expect("retry update after fixing bundle");
    assert!(rep.binary_updated);
    assert!(rep.plugins_updated);
    assert!(rep.health.all_ok);
    assert_eq!(
        rep.mcp_recycled, 3,
        "retry should recycle the 3 matching MCP processes (abs + bare + cwd-with-space) for installation A"
    );

    let exit_deadline = Instant::now() + Duration::from_secs(3);
    loop {
        if proc_a_abs.0.try_wait().expect("try_wait a_abs").is_some()
            && proc_a_bare.0.try_wait().expect("try_wait a_bare").is_some()
            && proc_a_cwd_space_mcp
                .0
                .try_wait()
                .expect("try_wait a_cwd_space_mcp")
                .is_some()
        {
            break;
        }
        assert!(
            Instant::now() < exit_deadline,
            "expected matching MCP processes ({pid_a_abs}, {pid_a_bare}, {pid_a_cwd_space_mcp}) to exit after SIGTERM"
        );
        thread::sleep(Duration::from_millis(50));
    }
    assert!(
        proc_a_ui.0.try_wait().expect("try_wait a_ui").is_none(),
        "same-binary non-MCP process `ui --filter mcp` pid={pid_a_ui} should remain running"
    );
    assert!(
        proc_a_cwd_space_ui
            .0
            .try_wait()
            .expect("try_wait a_cwd_space_ui")
            .is_none(),
        "same-binary non-MCP `--cwd '/tmp/project mcp' ui` pid={pid_a_cwd_space_ui} should remain running"
    );
    assert!(
        proc_b_mcp.0.try_wait().expect("try_wait b_mcp").is_none(),
        "unrelated installation B MCP process pid={pid_b_mcp} should remain running"
    );
}

#[test]
fn missing_required_model_keys_fails_health_and_repairs_on_from_repo_update() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let repo = tmp.path().join("repo");
    seed_plugin_tree(&repo, "0.8.0");
    fs::write(
        repo.join("Cargo.toml"),
        "[workspace.package]\nversion = \"0.8.0\"\n",
    )
    .expect("write Cargo.toml");
    write_executable_script(
        &repo.join("target/release/fireclick"),
        "#!/bin/sh\necho '{\"name\":\"fireclick\",\"version\":\"0.8.0\"}'\n",
    );

    let home = tmp.path().join("home");
    let fc_home = home.join(".agents/fireclick");
    fs::create_dir_all(home.join(".pi/agent")).expect("mkdir");
    fs::write(home.join(".pi/agent/settings.json"), r#"{"packages":[]}"#).expect("write");

    let paths = HostPaths {
        home_dir: home,
        fireclick_home: fc_home.clone(),
        path_env: "/usr/bin:/bin".to_string(),
    };

    // 1. Initial install stages everything cleanly and reports Pi + staged bundle healthy.
    let rep = run_update(
        &paths,
        &UpdateOptions {
            harnesses: vec![HarnessKind::Pi],
            from_repo: Some(repo.clone()),
            ..UpdateOptions::default()
        },
    )
    .expect("initial install");
    assert_eq!(rep.health.staged_plugins_version.as_deref(), Some("0.8.0"));
    assert_eq!(
        rep.health
            .harnesses
            .iter()
            .find(|h| h.harness == HarnessKind::Pi)
            .expect("pi")
            .status,
        HarnessStatus::Ok
    );

    // 2. Delete staged `plugins/pi/model-keys.ts`: both staged bundle health and Pi health must fail closed!
    let staged_pi_keys = fc_home.join("plugins/plugins/pi/model-keys.ts");
    assert!(staged_pi_keys.is_file());
    fs::remove_file(&staged_pi_keys).expect("remove pi model-keys.ts");

    let degraded = inspect_host_health(&paths, "0.8.0", false, None);
    assert_eq!(
        degraded.staged_plugins_version, None,
        "staged bundle missing plugins/pi/model-keys.ts must not report healthy version"
    );
    let degraded_pi = degraded
        .harnesses
        .iter()
        .find(|h| h.harness == HarnessKind::Pi)
        .expect("pi");
    assert_eq!(degraded_pi.status, HarnessStatus::Missing);
    assert!(
        degraded_pi.detail.contains("model-keys.ts"),
        "expected model-keys.ts diagnostic, got: {}",
        degraded_pi.detail
    );

    // 3. Re-running `run_update --from-repo` must detect degraded staging and repair it cleanly.
    let repaired = run_update(
        &paths,
        &UpdateOptions {
            harnesses: vec![HarnessKind::Pi],
            from_repo: Some(repo),
            ..UpdateOptions::default()
        },
    )
    .expect("repair update");
    assert!(repaired.plugins_updated);
    assert!(staged_pi_keys.is_file());
    assert_eq!(
        repaired.health.staged_plugins_version.as_deref(),
        Some("0.8.0")
    );
    assert_eq!(
        repaired
            .health
            .harnesses
            .iter()
            .find(|h| h.harness == HarnessKind::Pi)
            .expect("pi")
            .status,
        HarnessStatus::Ok
    );
}
