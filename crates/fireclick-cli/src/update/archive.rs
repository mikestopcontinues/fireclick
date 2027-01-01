use crate::runtime::CliError;
use fc_ai::http::{block_on_io, build_http_client, read_response_bytes_limited};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::env;
use std::fs;
use std::io::{self, Read, Write};
use std::path::{Component, Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use super::{
    DEFAULT_RELEASE_API_URL, HostInstallHealth, HostPaths, MAX_API_JSON_BYTES,
    MAX_DECOMPRESSED_ARCHIVE_BYTES, MAX_SIDECAR_BYTES, MAX_TAR_ENTRIES, RemoteReleaseStatus,
    UpdateActionResult, UpdateOptions, is_executable_file, normalize_tag, parse_semver,
};

pub(super) fn read_json_version(path: &Path) -> Option<String> {
    let text = fs::read_to_string(path).ok()?;
    let val: Value = serde_json::from_str(&text).ok()?;
    val.get("version")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
}

pub(super) fn read_cargo_workspace_version(repo_root: &Path) -> Result<String, CliError> {
    let path = repo_root.join("Cargo.toml");
    let text = fs::read_to_string(&path).map_err(|e| {
        CliError::Usage(format!(
            "failed to read '{}' for --from-repo: {e}",
            path.display()
        ))
    })?;
    let parsed: toml::Value = toml::from_str(&text)
        .map_err(|e| CliError::Usage(format!("failed to parse '{}': {e}", path.display())))?;
    let ver = parsed
        .get("workspace")
        .and_then(|w| w.get("package"))
        .and_then(|p| p.get("version"))
        .and_then(toml::Value::as_str)
        .ok_or_else(|| {
            CliError::Usage(format!(
                "missing [workspace.package] version in '{}'",
                path.display()
            ))
        })?;
    Ok(ver.to_string())
}

pub(super) fn probe_binary_version(bin_path: &Path) -> Option<String> {
    if !is_executable_file(bin_path) {
        return None;
    }
    let output = Command::new(bin_path).arg("--version-json").output().ok()?;
    if !output.status.success() {
        return None;
    }
    let parsed: Value = serde_json::from_slice(&output.stdout).ok()?;
    parsed
        .get("version")
        .and_then(Value::as_str)
        .map(ToString::to_string)
}

pub(super) const STAGED_PLUGIN_MANIFESTS: [&str; 7] = [
    "plugins/antigravity/plugin.json",
    "plugins/claude-code/.claude-plugin/plugin.json",
    "plugins/codex/.codex-plugin/plugin.json",
    "plugins/grok/.grok-plugin/plugin.json",
    "plugins/pi/package.json",
    "plugins/pi-roam/package.json",
    "plugins/pi-roam/plugin.json",
];

pub(super) const STAGED_PLUGIN_REQUIRED_FILES: &[&str] = &[
    "plugins/pi/index.ts",
    "plugins/pi/model-keys.ts",
    "plugins/pi-roam/plugin.ts",
    "plugins/pi-roam/core.ts",
    "plugins/pi-roam/model-keys.ts",
    "plugins/pi-roam/worker.ts",
];

pub(super) fn read_staged_plugins_version(plugins_dir: &Path) -> Option<String> {
    let mut expected: Option<String> = None;
    for rel in STAGED_PLUGIN_MANIFESTS {
        let ver = read_json_version(&plugins_dir.join(rel))?;
        match &expected {
            Some(first) if first != &ver => return None,
            None => expected = Some(ver),
            Some(_) => {}
        }
    }
    for rel in STAGED_PLUGIN_REQUIRED_FILES {
        if !plugins_dir.join(rel).is_file() {
            return None;
        }
    }
    expected
}

pub(super) fn validate_staged_plugin_bundle(
    stage_dir: &Path,
    expected_version: &str,
    source_desc: &str,
) -> Result<(), CliError> {
    for rel in STAGED_PLUGIN_MANIFESTS {
        let manifest = stage_dir.join(rel);
        let Some(ver) = read_json_version(&manifest) else {
            return Err(CliError::Usage(format!(
                "{source_desc} missing or invalid staged plugin manifest `{rel}`"
            )));
        };
        if ver != expected_version {
            return Err(CliError::Usage(format!(
                "{source_desc} manifest `{rel}` version v{ver} does not match expected v{expected_version}"
            )));
        }
    }
    for rel in STAGED_PLUGIN_REQUIRED_FILES {
        if !stage_dir.join(rel).is_file() {
            return Err(CliError::Usage(format!(
                "{source_desc} missing required runtime plugin file `{rel}`"
            )));
        }
    }
    Ok(())
}

pub(super) fn prepare_repo_binary_snapshot(
    paths: &HostPaths,
    repo_bin: &Path,
    expected_version: &str,
) -> Result<(PathBuf, TempDirCleanup), CliError> {
    if !is_executable_file(repo_bin) {
        return Err(CliError::Usage(format!(
            "expected built release binary at '{}' (run `cargo build --release --bin fireclick` first)",
            repo_bin.display()
        )));
    }
    let stage_dir_path = paths
        .fireclick_home
        .join(format!(".update-bin-stage.{}", std::process::id()));
    if stage_dir_path.exists() {
        let _ = fs::remove_dir_all(&stage_dir_path);
    }
    fs::create_dir_all(&stage_dir_path)?;
    let stage_cleanup = TempDirCleanup::new(stage_dir_path);
    let staged_bin = stage_cleanup.path().join("fireclick");
    fs::copy(repo_bin, &staged_bin)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&staged_bin, fs::Permissions::from_mode(0o755))?;
    }
    validate_staged_binary(
        &staged_bin,
        expected_version,
        &format!("repo binary '{}'", repo_bin.display()),
    )?;
    Ok((staged_bin, stage_cleanup))
}

pub(super) fn validate_staged_binary(
    bin_path: &Path,
    expected_version: &str,
    source_desc: &str,
) -> Result<(), CliError> {
    if !is_executable_file(bin_path) {
        return Err(CliError::Usage(format!(
            "{source_desc} is not an executable file at '{}'",
            bin_path.display()
        )));
    }
    let Some(actual) = probe_binary_version(bin_path) else {
        return Err(CliError::Usage(format!(
            "{source_desc} failed `--version-json` validation at '{}'",
            bin_path.display()
        )));
    };
    if actual != expected_version {
        return Err(CliError::Usage(format!(
            "{source_desc} reports version v{actual} but expected v{expected_version}"
        )));
    }
    Ok(())
}

pub(super) fn stage_only_artifacts_ok(
    health: &HostInstallHealth,
    target_version: &str,
    opts: &UpdateOptions,
) -> bool {
    let bin_ok = opts.plugins_only
        || (health.installed_binary_exists
            && health.installed_binary_version.as_deref() == Some(target_version));
    let plugins_ok =
        opts.binary_only || health.staged_plugins_version.as_deref() == Some(target_version);
    bin_ok && plugins_ok
}

pub fn check_latest_release(
    current_version: &str,
    api_url_override: Option<&str>,
) -> RemoteReleaseStatus {
    let api_url = api_url_override
        .map(ToString::to_string)
        .or_else(|| env::var("FIRECLICK_RELEASE_API_URL").ok())
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| DEFAULT_RELEASE_API_URL.to_string());

    let res: Result<(String, String), String> = (|| {
        let client = build_http_client(Duration::from_secs(10), Duration::from_secs(15));
        let url_clone = api_url.clone();
        let bytes: Vec<u8> = block_on_io(async move {
            let resp = client
                .get(&url_clone)
                .header("Accept", "application/vnd.github+json")
                .header(
                    "User-Agent",
                    format!("fireclick/{}", env!("CARGO_PKG_VERSION")),
                )
                .send()
                .await
                .map_err(|e| format!("request failed: {e}"))?;
            if !resp.status().is_success() {
                return Err(format!("HTTP {} from {}", resp.status(), url_clone));
            }
            read_response_bytes_limited(resp, MAX_API_JSON_BYTES).await
        })?;

        let val: Value =
            serde_json::from_slice(&bytes).map_err(|e| format!("invalid release JSON: {e}"))?;
        let tag = val
            .get("tag_name")
            .and_then(Value::as_str)
            .ok_or_else(|| "release JSON missing 'tag_name'".to_string())?;
        let (ver, norm_tag) = normalize_tag(tag).map_err(|e| e.to_string())?;
        Ok((norm_tag, ver))
    })();

    match res {
        Ok((latest_tag, latest_ver)) => {
            let update_available = match (parse_semver(current_version), parse_semver(&latest_ver))
            {
                (Some(cur), Some(lat)) => lat > cur,
                _ => latest_ver != current_version,
            };
            RemoteReleaseStatus {
                checked: true,
                latest_tag: Some(latest_tag),
                latest_version: Some(latest_ver),
                current_version: current_version.to_string(),
                update_available,
                source: api_url,
                error: None,
            }
        }
        Err(err) => RemoteReleaseStatus {
            checked: false,
            latest_tag: None,
            latest_version: None,
            current_version: current_version.to_string(),
            update_available: false,
            source: api_url,
            error: Some(err),
        },
    }
}

pub(super) fn file_sha256_hex(path: &Path) -> Option<String> {
    let bytes = fs::read(path).ok()?;
    let mut hasher = Sha256::new();
    hasher.update(&bytes);
    Some(format!("{:x}", hasher.finalize()))
}

pub(super) fn verify_sha256_hex(
    bytes: &[u8],
    sidecar_text: &str,
    asset_name: &str,
) -> Result<String, CliError> {
    let expected = sidecar_text
        .split_whitespace()
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    if expected.len() != 64 || !expected.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err(CliError::Usage(format!(
            "invalid SHA-256 sidecar for {asset_name}"
        )));
    }
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    let actual = format!("{:x}", hasher.finalize());
    if actual != expected {
        return Err(CliError::Usage(format!(
            "SHA-256 verification failed for {asset_name}: expected {expected}, got {actual}"
        )));
    }
    Ok(actual)
}

pub(super) fn download_verified_asset(
    base_url: &str,
    asset_name: &str,
    max_bytes: usize,
) -> Result<Vec<u8>, CliError> {
    let trimmed_base = base_url.trim_end_matches('/');
    let asset_url = format!("{trimmed_base}/{asset_name}");
    let sha_url = format!("{trimmed_base}/{asset_name}.sha256");

    let client = build_http_client(Duration::from_secs(10), Duration::from_secs(60));

    let (asset_bytes, sha_bytes): (Vec<u8>, Vec<u8>) = block_on_io(async move {
        let sha_resp = client
            .get(&sha_url)
            .header(
                "User-Agent",
                format!("fireclick/{}", env!("CARGO_PKG_VERSION")),
            )
            .send()
            .await
            .map_err(|e| format!("failed to fetch {sha_url}: {e}"))?;
        if !sha_resp.status().is_success() {
            return Err(format!(
                "missing or unreadable checksum sidecar at {sha_url} (HTTP {})",
                sha_resp.status()
            ));
        }
        let sha_raw = read_response_bytes_limited(sha_resp, MAX_SIDECAR_BYTES)
            .await
            .map_err(|e| format!("failed reading {sha_url}: {e}"))?;

        let asset_resp = client
            .get(&asset_url)
            .header(
                "User-Agent",
                format!("fireclick/{}", env!("CARGO_PKG_VERSION")),
            )
            .send()
            .await
            .map_err(|e| format!("failed to fetch {asset_url}: {e}"))?;
        if !asset_resp.status().is_success() {
            return Err(format!(
                "failed to download {asset_url} (HTTP {})",
                asset_resp.status()
            ));
        }
        let asset_raw = read_response_bytes_limited(asset_resp, max_bytes)
            .await
            .map_err(|e| format!("failed reading {asset_url}: {e}"))?;

        Ok::<(Vec<u8>, Vec<u8>), String>((asset_raw, sha_raw))
    })
    .map_err(CliError::Usage)?;

    let sidecar_str = String::from_utf8(sha_bytes).map_err(|e| {
        CliError::Usage(format!("non-UTF-8 checksum sidecar for {asset_name}: {e}"))
    })?;
    let _ = verify_sha256_hex(&asset_bytes, &sidecar_str, asset_name)?;
    Ok(asset_bytes)
}

pub(super) fn extract_tar_gz_safe(archive_bytes: &[u8], stage_dir: &Path) -> Result<(), CliError> {
    extract_tar_gz_safe_with_limits(
        archive_bytes,
        stage_dir,
        MAX_TAR_ENTRIES,
        MAX_DECOMPRESSED_ARCHIVE_BYTES,
    )
}

pub(super) fn extract_tar_gz_safe_with_limits(
    archive_bytes: &[u8],
    stage_dir: &Path,
    max_entries: usize,
    max_decompressed_bytes: u64,
) -> Result<(), CliError> {
    fs::create_dir_all(stage_dir)?;
    let canon_stage = fs::canonicalize(stage_dir)?;

    let gz = flate2::read::GzDecoder::new(io::Cursor::new(archive_bytes));
    // Hard-cap total decompressed stream bytes from gzip to defeat compression bombs before RAM/disk exhaustion.
    let limited_gz = gz.take(max_decompressed_bytes.saturating_add(1));
    let mut archive = tar::Archive::new(limited_gz);
    archive.set_preserve_permissions(false);
    archive.set_preserve_mtime(false);
    archive.set_unpack_xattrs(false);

    let entries = archive
        .entries()
        .map_err(|e| CliError::Usage(format!("corrupt tar.gz archive: {e}")))?;

    let mut entry_count = 0usize;
    let mut total_bytes = 0u64;

    for raw_entry in entries {
        let entry =
            raw_entry.map_err(|e| CliError::Usage(format!("corrupt tar.gz archive entry: {e}")))?;
        entry_count += 1;
        if entry_count > max_entries {
            return Err(CliError::Usage(format!(
                "refusing tar archive exceeding maximum entry limit ({max_entries})"
            )));
        }

        let entry_type = entry.header().entry_type();
        if !matches!(
            entry_type,
            tar::EntryType::Regular | tar::EntryType::Directory
        ) {
            return Err(CliError::Usage(format!(
                "refusing tar archive containing disallowed entry type {entry_type:?}"
            )));
        }

        let path_bytes = entry.path_bytes();
        if path_bytes.contains(&0) {
            return Err(CliError::Usage(
                "refusing tar archive containing NUL byte in path".into(),
            ));
        }

        let entry_path = entry
            .path()
            .map_err(|e| CliError::Usage(format!("invalid tar entry path: {e}")))?
            .into_owned();
        let mut clean_rel = PathBuf::new();
        for comp in entry_path.components() {
            match comp {
                Component::RootDir | Component::Prefix(_) | Component::ParentDir => {
                    return Err(CliError::Usage(format!(
                        "refusing tar archive with unsafe path entry '{}'",
                        entry_path.display()
                    )));
                }
                Component::CurDir => {}
                Component::Normal(part) => clean_rel.push(part),
            }
        }

        if clean_rel.as_os_str().is_empty() {
            continue;
        }

        let dest = stage_dir.join(&clean_rel);
        if entry_type == tar::EntryType::Directory {
            fs::create_dir_all(&dest)?;
            let canon_dest = fs::canonicalize(&dest)?;
            if !canon_dest.starts_with(&canon_stage) {
                return Err(CliError::Usage(format!(
                    "refusing tar directory escaping stage dir: '{}'",
                    clean_rel.display()
                )));
            }
            continue;
        }

        let declared_size = entry
            .header()
            .size()
            .map_err(|e| CliError::Usage(format!("invalid tar entry size: {e}")))?;
        if total_bytes
            .checked_add(declared_size)
            .is_none_or(|sum| sum > max_decompressed_bytes)
        {
            return Err(CliError::Usage(format!(
                "refusing tar archive exceeding maximum decompressed size ({max_decompressed_bytes} bytes)"
            )));
        }

        let parent = dest.parent().ok_or_else(|| {
            CliError::Usage(format!(
                "tar entry '{}' has no parent directory",
                clean_rel.display()
            ))
        })?;
        fs::create_dir_all(parent)?;
        let canon_parent = fs::canonicalize(parent)?;
        if !canon_parent.starts_with(&canon_stage) {
            return Err(CliError::Usage(format!(
                "refusing tar entry escaping stage dir: '{}'",
                clean_rel.display()
            )));
        }

        if let Ok(meta) = fs::symlink_metadata(&dest)
            && meta.file_type().is_symlink()
        {
            return Err(CliError::Usage(format!(
                "refusing to overwrite symlink in stage dir: '{}'",
                clean_rel.display()
            )));
        }

        let remaining = max_decompressed_bytes.saturating_sub(total_bytes);
        #[cfg(unix)]
        let entry_mode = entry.header().mode().ok();
        let mut out_file = fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .open(&dest)?;
        let copied = io::copy(&mut entry.take(remaining.saturating_add(1)), &mut out_file)?;
        total_bytes = total_bytes.saturating_add(copied);
        if total_bytes > max_decompressed_bytes {
            drop(out_file);
            let _ = fs::remove_file(&dest);
            return Err(CliError::Usage(format!(
                "refusing tar archive exceeding maximum decompressed size ({max_decompressed_bytes} bytes)"
            )));
        }
        out_file.flush()?;
        drop(out_file);

        #[cfg(unix)]
        if let Some(mode) = entry_mode {
            use std::os::unix::fs::PermissionsExt;
            // Strip setuid/setgid/sticky bits while preserving standard rwx bits.
            let safe_mode = mode & 0o777;
            if safe_mode != 0 {
                fs::set_permissions(&dest, fs::Permissions::from_mode(safe_mode))?;
            }
        }
    }

    if entry_count == 0 {
        return Err(CliError::Usage("refusing empty tar archive".into()));
    }
    Ok(())
}

pub(super) struct BinaryInstallOutcome {
    pub(super) binary_updated: bool,
    pub(super) binary_changed: bool,
    pub(super) action: UpdateActionResult,
}

pub(super) fn reconcile_binary_from_staged_file(
    src_bin: &Path,
    dest_bin: &Path,
    prev_bin_sha: Option<&str>,
    prev_bin_exec: bool,
    target_version: &str,
    updated_detail: String,
) -> Result<BinaryInstallOutcome, CliError> {
    let new_bin_sha = file_sha256_hex(src_bin);
    let sha_matches = prev_bin_sha.is_some() && prev_bin_sha == new_bin_sha.as_deref();
    if sha_matches && prev_bin_exec {
        return Ok(BinaryInstallOutcome {
            binary_updated: false,
            binary_changed: false,
            action: UpdateActionResult {
                target: "binary".to_string(),
                status: "up_to_date".to_string(),
                detail: format!(
                    "binary SHA-256 unchanged at v{target_version} (skipping reinstall & MCP recycle)"
                ),
            },
        });
    }
    install_binary_atomically(src_bin, dest_bin)?;
    if sha_matches {
        Ok(BinaryInstallOutcome {
            binary_updated: true,
            binary_changed: false,
            action: UpdateActionResult {
                target: "binary".to_string(),
                status: "updated".to_string(),
                detail: format!(
                    "repaired non-executable binary permissions at v{target_version} (SHA-256 unchanged; skipping MCP recycle)"
                ),
            },
        })
    } else {
        Ok(BinaryInstallOutcome {
            binary_updated: true,
            binary_changed: true,
            action: UpdateActionResult {
                target: "binary".to_string(),
                status: "updated".to_string(),
                detail: updated_detail,
            },
        })
    }
}

fn install_binary_atomically(src_bin: &Path, dest_bin: &Path) -> Result<(), CliError> {
    if let Some(parent) = dest_bin.parent() {
        fs::create_dir_all(parent)?;
    }
    let tmp_dest = dest_bin.with_file_name(format!("fireclick.new.{}", std::process::id()));
    let copy_res = (|| -> Result<(), CliError> {
        fs::copy(src_bin, &tmp_dest)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&tmp_dest, fs::Permissions::from_mode(0o755))?;
        }
        let f = fs::File::open(&tmp_dest)?;
        f.sync_all()?;
        Ok(())
    })();
    if let Err(err) = copy_res {
        let _ = fs::remove_file(&tmp_dest);
        return Err(err);
    }
    if let Err(err) = fs::rename(&tmp_dest, dest_bin) {
        let _ = fs::remove_file(&tmp_dest);
        return Err(err.into());
    }
    Ok(())
}

fn copy_dir_filtered(src: &Path, dst: &Path) -> Result<(), CliError> {
    fs::create_dir_all(dst)?;
    for entry in fs::read_dir(src)? {
        let entry = entry?;
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if name_str == ".DS_Store" || name_str == "node_modules" {
            continue;
        }
        let src_path = entry.path();
        let dst_path = dst.join(&name);
        let file_type = entry.file_type()?;
        if file_type.is_dir() {
            copy_dir_filtered(&src_path, &dst_path)?;
        } else if file_type.is_file() {
            fs::copy(&src_path, &dst_path)?;
            #[cfg(unix)]
            {
                let perms = fs::metadata(&src_path)?.permissions();
                fs::set_permissions(&dst_path, perms)?;
            }
        } else if file_type.is_symlink() {
            // Dereference symlinks inside repo plugin trees so staged bundles are self-contained.
            if src_path.is_dir() {
                copy_dir_filtered(&src_path, &dst_path)?;
            } else if src_path.is_file() {
                fs::copy(&src_path, &dst_path)?;
                #[cfg(unix)]
                {
                    let perms = fs::metadata(&src_path)?.permissions();
                    fs::set_permissions(&dst_path, perms)?;
                }
            }
        }
    }
    Ok(())
}

pub(super) fn stage_plugins_from_repo(repo_root: &Path, stage_dir: &Path) -> Result<(), CliError> {
    fs::create_dir_all(stage_dir.join(".claude-plugin"))?;
    fs::create_dir_all(stage_dir.join(".agents/plugins"))?;
    fs::create_dir_all(stage_dir.join("plugins"))?;

    let claude_mkt = repo_root.join(".claude-plugin/marketplace.json");
    if claude_mkt.is_file() {
        fs::copy(
            &claude_mkt,
            stage_dir.join(".claude-plugin/marketplace.json"),
        )?;
    }
    let agents_mkt = repo_root.join(".agents/plugins/marketplace.json");
    if agents_mkt.is_file() {
        fs::copy(
            &agents_mkt,
            stage_dir.join(".agents/plugins/marketplace.json"),
        )?;
    }

    for dir in [
        "antigravity",
        "claude-code",
        "codex",
        "grok",
        "pi",
        "pi-roam",
    ] {
        let src_dir = repo_root.join("plugins").join(dir);
        if !src_dir.is_dir() {
            return Err(CliError::Usage(format!(
                "missing expected plugin directory '{}' in --from-repo '{}'",
                src_dir.display(),
                repo_root.display()
            )));
        }
        copy_dir_filtered(&src_dir, &stage_dir.join("plugins").join(dir))?;
    }
    Ok(())
}

pub(super) fn swap_directory_atomically(
    staged_dir: &Path,
    target_dir: &Path,
) -> Result<(), CliError> {
    if let Some(parent) = target_dir.parent() {
        fs::create_dir_all(parent)?;
    }
    let backup_dir = target_dir.with_file_name(format!(
        "{}.prev.{}",
        target_dir
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("plugins"),
        std::process::id()
    ));
    if backup_dir.exists() {
        let _ = fs::remove_dir_all(&backup_dir);
    }
    let had_existing = target_dir.exists();
    if had_existing {
        fs::rename(target_dir, &backup_dir)?;
    }
    if let Err(err) = fs::rename(staged_dir, target_dir) {
        if had_existing && backup_dir.exists() {
            let _ = fs::rename(&backup_dir, target_dir);
        }
        return Err(err.into());
    }
    if backup_dir.exists() {
        let _ = fs::remove_dir_all(&backup_dir);
    }
    Ok(())
}

pub(super) fn write_file_atomically(path: &Path, content: &[u8]) -> Result<(), CliError> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let tmp = path.with_file_name(format!(
        ".{}.tmp.{}",
        path.file_name().and_then(|n| n.to_str()).unwrap_or("file"),
        std::process::id()
    ));
    let mut f = fs::File::create(&tmp)?;
    f.write_all(content)?;
    f.sync_all()?;
    drop(f);
    fs::rename(&tmp, path)?;
    Ok(())
}

pub(super) struct TempDirCleanup {
    path: PathBuf,
    armed: bool,
}

impl TempDirCleanup {
    pub(super) fn new(path: PathBuf) -> Self {
        Self { path, armed: true }
    }

    pub(super) fn path(&self) -> &Path {
        &self.path
    }

    pub(super) fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for TempDirCleanup {
    fn drop(&mut self) {
        if self.armed && self.path.exists() {
            let _ = fs::remove_dir_all(&self.path);
        }
    }
}

pub(super) enum PreparedBinary {
    Skipped,
    UpToDate {
        detail: String,
    },
    DryRun {
        detail: String,
    },
    Ready {
        src_path: PathBuf,
        cleanup: Option<TempDirCleanup>,
        detail: String,
    },
}

pub(super) enum PreparedPlugins {
    Skipped,
    UpToDate {
        detail: String,
    },
    Failed {
        detail: String,
    },
    DryRun {
        detail: String,
    },
    Ready {
        stage_dir: TempDirCleanup,
        detail: String,
    },
}
