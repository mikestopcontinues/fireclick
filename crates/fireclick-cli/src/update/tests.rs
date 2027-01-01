use super::*;

#[test]
fn parse_semver_handles_optional_v_and_ordering() {
    assert_eq!(parse_semver("0.5.4"), Some((0, 5, 4)));
    assert_eq!(parse_semver("v0.6.0"), Some((0, 6, 0)));
    assert_eq!(parse_semver("v1.2.3-rc1"), Some((1, 2, 3)));
    assert_eq!(parse_semver("not-a-ver"), None);
    assert!(parse_semver("0.6.0") > parse_semver("0.5.4"));
}

#[test]
fn sha256_verification_accepts_valid_and_rejects_tampered() {
    let data = b"fireclick-archive-bytes";
    let mut h = Sha256::new();
    h.update(data);
    let hex = format!("{:x}", h.finalize());
    let sidecar = format!("{hex}  fireclick-plugins.tar.gz\n");
    assert!(verify_sha256_hex(data, &sidecar, "fireclick-plugins.tar.gz").is_ok());

    let bad_sidecar = format!("{}  fireclick-plugins.tar.gz\n", "0".repeat(64));
    assert!(verify_sha256_hex(data, &bad_sidecar, "fireclick-plugins.tar.gz").is_err());
}

#[test]
fn is_fireclick_mcp_command_matches_only_mcp_subcommand() {
    assert!(is_fireclick_mcp_command("/opt/fireclick/bin/fireclick mcp"));
    assert!(is_fireclick_mcp_command("fireclick --cwd /tmp/repo mcp"));
    assert!(is_fireclick_mcp_command(
        "fireclick --cwd=/tmp/repo --json --backend local mcp"
    ));
    assert!(!is_fireclick_mcp_command("fireclick doctor"));
    assert!(!is_fireclick_mcp_command("fireclick ui --filter mcp"));
    assert!(!is_fireclick_mcp_command("fireclick --cwd mcp doctor"));
    assert!(!is_fireclick_mcp_command("fireclick -- mcp"));
    assert!(!is_fireclick_mcp_command("node scripts/mcp.js"));
}

#[test]
fn parse_harness_list_supports_aliases_and_all() {
    let parsed = parse_harness_list(&["agy,claude-code".into(), "codex".into()]);
    assert_eq!(
        parsed.ok(),
        Some(vec![
            HarnessKind::Antigravity,
            HarnessKind::Claude,
            HarnessKind::Codex
        ])
    );
    assert_eq!(parse_harness_list(&["all".into()]).ok(), Some(Vec::new()));
    assert!(parse_harness_list(&["unknown-harness".into()]).is_err());
}

#[test]
fn update_skips_binary_reinstall_and_mcp_recycle_when_sha256_identical_or_plugins_only() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let repo = tmp.path().join("repo");
    for d in [
        ".claude-plugin",
        ".agents/plugins",
        "plugins/antigravity",
        "plugins/claude-code/.claude-plugin",
        "plugins/codex/.codex-plugin",
        "plugins/grok/.grok-plugin",
        "plugins/pi",
        "plugins/pi-roam",
        "target/release",
    ] {
        fs::create_dir_all(repo.join(d)).expect("mkdir");
    }
    fs::write(
        repo.join("Cargo.toml"),
        "[workspace.package]\nversion = \"0.8.0\"\n",
    )
    .expect("write Cargo.toml");
    fs::write(
        repo.join("plugins/antigravity/plugin.json"),
        r#"{"name":"fireclick","version":"0.8.0"}"#,
    )
    .expect("write agy manifest");
    fs::write(
        repo.join("plugins/claude-code/.claude-plugin/plugin.json"),
        r#"{"name":"fireclick","version":"0.8.0"}"#,
    )
    .expect("write claude manifest");
    fs::write(
        repo.join("plugins/codex/.codex-plugin/plugin.json"),
        r#"{"name":"fireclick","version":"0.8.0"}"#,
    )
    .expect("write codex manifest");
    fs::write(
        repo.join("plugins/grok/.grok-plugin/plugin.json"),
        r#"{"name":"fireclick","version":"0.8.0"}"#,
    )
    .expect("write grok manifest");
    fs::write(
        repo.join("plugins/pi/package.json"),
        r#"{"name":"fireclick-pi","version":"0.8.0"}"#,
    )
    .expect("write pi pkg");
    fs::write(
        repo.join("plugins/pi-roam/package.json"),
        r#"{"name":"fireclick-pi-roam","version":"0.8.0"}"#,
    )
    .expect("write pi-roam pkg");
    fs::write(
        repo.join("plugins/pi-roam/plugin.json"),
        r#"{"name":"fireclick.harness","version":"0.8.0"}"#,
    )
    .expect("write pi-roam manifest");
    fs::write(
        repo.join("plugins/pi/index.ts"),
        "export default () => {};\n",
    )
    .expect("write pi index");
    for rel in archive::STAGED_PLUGIN_REQUIRED_FILES {
        let p = repo.join(rel);
        fs::create_dir_all(p.parent().expect("parent")).expect("mkdir");
        fs::write(&p, "export const OK = true;\n").expect("write required file");
    }

    let bin_body = "#!/bin/sh\necho '{\"name\":\"fireclick\",\"version\":\"0.8.0\"}'\n";
    let repo_bin = repo.join("target/release/fireclick");
    fs::write(&repo_bin, bin_body).expect("write repo bin");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&repo_bin, fs::Permissions::from_mode(0o755)).expect("chmod");
    }

    let home = tmp.path().join("home");
    let fc_home = home.join(".agents/fireclick");
    fs::create_dir_all(fc_home.join("bin")).expect("mkdir bin");
    let installed_bin = fc_home.join("bin/fireclick");
    fs::write(&installed_bin, bin_body).expect("seed identical installed bin");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&installed_bin, fs::Permissions::from_mode(0o755)).expect("chmod");
    }

    let paths = HostPaths {
        home_dir: home,
        fireclick_home: fc_home,
        path_env: "/usr/bin:/bin".to_string(),
    };

    // 1. `--from-repo --force` with identical binary SHA-256 must NOT mark binary_updated or recycle MCP.
    let same_sha_rep = run_update(
        &paths,
        &UpdateOptions {
            from_repo: Some(repo.clone()),
            force: true,
            harnesses: vec![HarnessKind::Antigravity],
            ..UpdateOptions::default()
        },
    )
    .expect("same-sha force update");
    assert!(
        !same_sha_rep.binary_updated,
        "identical binary SHA-256 must not mark binary_updated"
    );
    assert_eq!(same_sha_rep.mcp_recycled, 0);
    assert!(render_update_human(&same_sha_rep).contains("skipped recycling"));

    // 2. `--plugins-only --force` must NOT recycle MCP processes.
    let plugins_only_rep = run_update(
        &paths,
        &UpdateOptions {
            from_repo: Some(repo.clone()),
            plugins_only: true,
            force: true,
            harnesses: vec![HarnessKind::Antigravity],
            ..UpdateOptions::default()
        },
    )
    .expect("plugins-only force update");
    assert!(!plugins_only_rep.binary_updated);
    assert_eq!(plugins_only_rep.mcp_recycled, 0);

    // 3. When the repo binary bytes actually change, `--from-repo --force` installs it and marks binary_updated=true.
    fs::write(
        &repo_bin,
        "#!/bin/sh\n# v2\necho '{\"name\":\"fireclick\",\"version\":\"0.8.0\"}'\n",
    )
    .expect("update repo bin bytes");
    let changed_rep = run_update(
        &paths,
        &UpdateOptions {
            from_repo: Some(repo.clone()),
            force: true,
            harnesses: vec![HarnessKind::Antigravity],
            ..UpdateOptions::default()
        },
    )
    .expect("changed-sha force update");
    assert!(changed_rep.binary_updated);
    assert_eq!(file_sha256_hex(&installed_bin), file_sha256_hex(&repo_bin));

    // 4. M6 regression: if installed binary has identical SHA-256 but loses executable bits
    //    (e.g., 0o644), `run_update` MUST repair executable permissions instead of skipping!
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&installed_bin, fs::Permissions::from_mode(0o644))
            .expect("strip exec bit");
        assert!(
            !is_executable_file(&installed_bin),
            "precondition: installed binary must be non-executable"
        );

        let repair_rep = run_update(
            &paths,
            &UpdateOptions {
                from_repo: Some(repo),
                force: true,
                harnesses: vec![HarnessKind::Antigravity],
                ..UpdateOptions::default()
            },
        )
        .expect("permission-repair force update");
        assert!(
            repair_rep.binary_updated,
            "repairing non-executable binary must report binary_updated=true"
        );
        assert_eq!(
            repair_rep.mcp_recycled, 0,
            "permission-only repair on identical SHA-256 must not recycle MCP processes"
        );
        assert!(
            is_executable_file(&installed_bin),
            "installed binary must be executable again after repair"
        );
        assert!(
            repair_rep.health.installed_binary_exists,
            "final host health must report installed binary healthy"
        );
        assert!(
            repair_rep
                .actions
                .iter()
                .any(|a| a.target == "binary" && a.status == "updated"),
            "expected updated binary action on permission repair, got: {:?}",
            repair_rep.actions
        );
    }
}

#[test]
fn read_staged_plugins_version_requires_all_five_matching_manifests() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path();
    for rel in STAGED_PLUGIN_MANIFESTS {
        let path = root.join(rel);
        fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
        fs::write(&path, r#"{"name":"fireclick","version":"0.9.2"}"#).expect("write");
    }
    for rel in archive::STAGED_PLUGIN_REQUIRED_FILES {
        let path = root.join(rel);
        fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
        fs::write(&path, "export const OK = true;\n").expect("write required runtime file");
    }
    assert_eq!(read_staged_plugins_version(root).as_deref(), Some("0.9.2"));

    // Missing required runtime module (`model-keys.ts`) invalidates staged bundle.
    let roam_keys = root.join("plugins/pi-roam/model-keys.ts");
    fs::remove_file(&roam_keys).expect("remove pi-roam model-keys.ts");
    assert_eq!(read_staged_plugins_version(root), None);
    fs::write(&roam_keys, "export const OK = true;\n").expect("restore pi-roam model-keys.ts");
    assert_eq!(read_staged_plugins_version(root).as_deref(), Some("0.9.2"));

    // Version skew on a single manifest invalidates the whole staged bundle.
    let codex_manifest = root.join("plugins/codex/.codex-plugin/plugin.json");
    fs::write(&codex_manifest, r#"{"name":"fireclick","version":"0.9.1"}"#)
        .expect("write skewed manifest");
    assert_eq!(read_staged_plugins_version(root), None);

    // Missing manifest invalidates the whole staged bundle even if antigravity matches.
    fs::write(&codex_manifest, r#"{"name":"fireclick","version":"0.9.2"}"#)
        .expect("restore codex manifest");
    fs::remove_file(root.join("plugins/pi/package.json")).expect("remove pi manifest");
    assert_eq!(read_staged_plugins_version(root), None);
}

#[test]
fn mcp_process_matches_host_scopes_recycling_to_installed_binary() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home_a = tmp.path().join("home a");
    let fc_a = home_a.join(".agents/fireclick");
    let bin_a = fc_a.join("bin/fireclick");
    fs::create_dir_all(bin_a.parent().expect("parent")).expect("mkdir bin_a");
    fs::write(&bin_a, "#!/bin/sh\n").expect("write bin_a");

    let home_b = tmp.path().join("home-b");
    let fc_b = home_b.join(".agents/fireclick");
    let bin_b = fc_b.join("bin/fireclick");
    fs::create_dir_all(bin_b.parent().expect("parent")).expect("mkdir bin_b");
    fs::write(&bin_b, "#!/bin/sh\n").expect("write bin_b");

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&bin_a, fs::Permissions::from_mode(0o755)).expect("chmod a");
        fs::set_permissions(&bin_b, fs::Permissions::from_mode(0o755)).expect("chmod b");
    }

    let paths_a = HostPaths {
        home_dir: home_a,
        fireclick_home: fc_a.clone(),
        path_env: format!("{}:/usr/bin:/bin", fc_a.join("bin").display()),
    };
    let paths_b = HostPaths {
        home_dir: home_b,
        fireclick_home: fc_b,
        path_env: "/usr/bin:/bin".to_string(),
    };

    let bin_a_str = bin_a.to_string_lossy().into_owned();
    let bin_b_str = bin_b.to_string_lossy().into_owned();

    // Exact NUL-delimited argv matching handles spaces inside --cwd without false positives.
    assert!(mcp_process_matches_host_verified(
        &[&bin_a_str, "--cwd", "/tmp/project dir", "mcp"],
        None,
        &paths_a
    ));
    assert!(!mcp_process_matches_host_verified(
        &[&bin_a_str, "--cwd", "/tmp/project mcp", "ui"],
        None,
        &paths_a
    ));
    assert!(!mcp_process_matches_host_verified(
        &[&bin_b_str, "mcp"],
        None,
        &paths_a
    ));
    assert!(!mcp_process_matches_host_verified(
        &[&bin_a_str, "--cwd", "/tmp/repo", "mcp"],
        None,
        &paths_b
    ));
    assert!(!mcp_process_matches_host_verified(
        &[&bin_a_str, "ui", "--filter", "mcp"],
        None,
        &paths_a
    ));
    assert!(!mcp_process_matches_host_verified(
        &[&bin_a_str, "--cwd", "mcp", "doctor"],
        None,
        &paths_a
    ));

    // Fail closed when executable identity is relative or bare without kernel-verified exe,
    // even when FIRECLICK_HOME itself is relative.
    assert!(!mcp_process_matches_host_verified(
        &["./fireclick", "mcp"],
        None,
        &paths_a
    ));
    assert!(!mcp_process_matches_host_verified(
        &["fireclick", "mcp"],
        None,
        &paths_a
    ));
    let rel_paths = HostPaths {
        home_dir: PathBuf::from("."),
        fireclick_home: PathBuf::from(".fc"),
        path_env: "/usr/bin:/bin".to_string(),
    };
    assert!(!mcp_process_matches_host_verified(
        &[".fc/bin/fireclick", "mcp"],
        None,
        &rel_paths
    ));

    // Kernel-verified executable identity accepts bare/relative argv0 ONLY when exe matches
    // target_bin, and overrides spoofed argv0 when exe belongs to another installation.
    assert!(mcp_process_matches_host_verified(
        &["fireclick", "mcp"],
        Some(&bin_a),
        &paths_a
    ));
    assert!(mcp_process_matches_host_verified(
        &["./fireclick", "--cwd", "/tmp/project dir", "mcp"],
        Some(&bin_a),
        &paths_a
    ));
    assert!(!mcp_process_matches_host_verified(
        &["fireclick", "--cwd", "/tmp/project mcp", "ui"],
        Some(&bin_a),
        &paths_a
    ));
    assert!(!mcp_process_matches_host_verified(
        &["fireclick", "ui", "--filter", "mcp"],
        Some(&bin_a),
        &paths_a
    ));
    assert!(!mcp_process_matches_host_verified(
        &["fireclick", "mcp"],
        Some(&bin_b),
        &paths_a
    ));
    assert!(!mcp_process_matches_host_verified(
        &[&bin_a_str, "mcp"],
        Some(&bin_b),
        &paths_a
    ));
}

#[test]
fn prepare_repo_binary_snapshot_isolates_validated_bytes_from_concurrent_repo_writes() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = tmp.path().join("home");
    let fc_home = home.join(".agents/fireclick");
    let repo_bin = tmp.path().join("repo/target/release/fireclick");
    fs::create_dir_all(repo_bin.parent().expect("parent")).expect("mkdir repo bin");
    let valid_body = "#!/bin/sh\necho '{\"name\":\"fireclick\",\"version\":\"0.9.2\"}'\n";
    fs::write(&repo_bin, valid_body).expect("write valid repo bin");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&repo_bin, fs::Permissions::from_mode(0o755)).expect("chmod");
    }

    let paths = HostPaths {
        home_dir: home,
        fireclick_home: fc_home.clone(),
        path_env: "/usr/bin:/bin".to_string(),
    };

    let (staged_bin, cleanup) =
        prepare_repo_binary_snapshot(&paths, &repo_bin, "0.9.2").expect("snapshot valid bin");
    let staged_sha = file_sha256_hex(&staged_bin).expect("hash staged snapshot");

    // Simulate a concurrent `cargo build` overwriting `target/release/fireclick` with a
    // mismatched/corrupted binary AFTER Phase-1 validation completed.
    fs::write(
        &repo_bin,
        "#!/bin/sh\necho '{\"name\":\"fireclick\",\"version\":\"0.0.0-corrupt\"}'\n",
    )
    .expect("overwrite repo bin");

    // Committing from the validated snapshot must install the original validated bytes.
    let dest_bin = paths.installed_binary_path();
    let outcome = reconcile_binary_from_staged_file(
        &staged_bin,
        &dest_bin,
        None,
        false,
        "0.9.2",
        "installed snapshot".to_string(),
    )
    .expect("commit snapshot");
    assert!(outcome.binary_updated);
    assert_eq!(
        file_sha256_hex(&dest_bin).as_deref(),
        Some(staged_sha.as_str())
    );
    assert_eq!(probe_binary_version(&dest_bin).as_deref(), Some("0.9.2"));

    let stage_dir = cleanup.path().to_path_buf();
    drop(cleanup);
    assert!(
        !stage_dir.exists(),
        "TempDirCleanup must remove binary snapshot directory on drop"
    );
}

fn build_gz_tar(
    build_entries: impl FnOnce(&mut tar::Builder<flate2::write::GzEncoder<Vec<u8>>>),
) -> Vec<u8> {
    let enc = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    let mut builder = tar::Builder::new(enc);
    build_entries(&mut builder);
    let enc = builder.into_inner().expect("finish tar");
    enc.finish().expect("finish gz")
}

#[test]
fn extract_tar_gz_safe_accepts_valid_archive_and_strips_suid_bits() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let archive = build_gz_tar(|b| {
        let mut dir_hdr = tar::Header::new_gnu();
        dir_hdr.set_entry_type(tar::EntryType::Directory);
        dir_hdr.set_size(0);
        dir_hdr.set_mode(0o755);
        dir_hdr.set_cksum();
        b.append_data(&mut dir_hdr, "sub", io::empty())
            .expect("dir");

        let body = b"#!/bin/sh\necho ok\n";
        let mut file_hdr = tar::Header::new_gnu();
        file_hdr.set_entry_type(tar::EntryType::Regular);
        file_hdr.set_size(body.len() as u64);
        file_hdr.set_mode(0o4755);
        file_hdr.set_cksum();
        b.append_data(&mut file_hdr, "sub/fireclick", &body[..])
            .expect("file");
    });

    let out = tmp.path().join("stage");
    extract_tar_gz_safe(&archive, &out).expect("valid tar should extract");
    let extracted = out.join("sub/fireclick");
    assert!(extracted.is_file());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(&extracted).expect("meta").permissions().mode() & 0o7777;
        assert_eq!(mode, 0o755, "setuid bit must be stripped");
    }
}

#[test]
fn extract_tar_gz_safe_rejects_symlinks_traversal_empty_and_oversized() {
    let tmp = tempfile::TempDir::new().expect("tempdir");

    // 1. Symlink entry must be rejected.
    let sym_tar = build_gz_tar(|b| {
        let mut hdr = tar::Header::new_gnu();
        hdr.set_entry_type(tar::EntryType::Symlink);
        hdr.set_size(0);
        hdr.set_cksum();
        b.append_link(&mut hdr, "evil-link", "/etc/passwd")
            .expect("symlink");
    });
    assert!(
        extract_tar_gz_safe(&sym_tar, &tmp.path().join("s1")).is_err(),
        "symlink tar entry must be rejected"
    );

    // 2. Hardlink entry must be rejected.
    let hard_tar = build_gz_tar(|b| {
        let mut hdr = tar::Header::new_gnu();
        hdr.set_entry_type(tar::EntryType::Link);
        hdr.set_size(0);
        hdr.set_cksum();
        b.append_link(&mut hdr, "hard-link", "other")
            .expect("hardlink");
    });
    assert!(
        extract_tar_gz_safe(&hard_tar, &tmp.path().join("s2")).is_err(),
        "hardlink tar entry must be rejected"
    );

    // 3. Parent directory traversal must be rejected (build raw header bypassing Builder::append check).
    let trav_tar = build_gz_tar(|b| {
        let body = b"pwned";
        let mut hdr = tar::Header::new_gnu();
        hdr.set_entry_type(tar::EntryType::Regular);
        hdr.set_size(body.len() as u64);
        let path_bytes = b"../escape.txt";
        hdr.as_gnu_mut().expect("gnu").name[..path_bytes.len()].copy_from_slice(path_bytes);
        hdr.set_cksum();
        let raw_hdr = hdr.as_bytes().to_vec();
        let inner = b.get_mut();
        inner.write_all(&raw_hdr).expect("hdr");
        let mut padded = vec![0u8; 512];
        padded[..body.len()].copy_from_slice(body);
        inner.write_all(&padded).expect("body");
    });
    assert!(
        extract_tar_gz_safe(&trav_tar, &tmp.path().join("s3")).is_err(),
        "../ traversal entry must be rejected"
    );

    // 4. Empty archive must be rejected.
    let empty_tar = build_gz_tar(|_| {});
    assert!(
        extract_tar_gz_safe(&empty_tar, &tmp.path().join("s4")).is_err(),
        "empty tar archive must be rejected"
    );

    // 5. Decompressed byte cap must be enforced cleanly.
    let big_tar = build_gz_tar(|b| {
        let body = vec![b'A'; 2048];
        let mut hdr = tar::Header::new_gnu();
        hdr.set_entry_type(tar::EntryType::Regular);
        hdr.set_size(body.len() as u64);
        hdr.set_mode(0o644);
        hdr.set_cksum();
        b.append_data(&mut hdr, "big.bin", &body[..]).expect("big");
    });
    assert!(
        extract_tar_gz_safe_with_limits(&big_tar, &tmp.path().join("s5"), 16, 1024).is_err(),
        "archive exceeding decompressed byte limit must be rejected"
    );
}
