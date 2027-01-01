use crate::runtime::CliError;
use serde_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use super::{
    HarnessHealth, HarnessKind, HarnessStatus, HostPaths, UpdateActionResult,
    find_executable_in_path, parse_semver, read_json_version, write_file_atomically,
};

pub(super) fn inspect_antigravity(paths: &HostPaths, expected_version: &str) -> HarnessHealth {
    let gemini_dir = paths.home_dir.join(".gemini");
    let detected = gemini_dir.is_dir() || find_executable_in_path("agy", &paths.path_env).is_some();
    let plugin_path = gemini_dir.join("config/plugins/fireclick");

    if !detected {
        return HarnessHealth {
            harness: HarnessKind::Antigravity,
            detected: false,
            installed: false,
            installed_version: None,
            expected_version: expected_version.to_string(),
            source_path: None,
            status: HarnessStatus::NotInstalled,
            detail: "Antigravity not detected on host".to_string(),
        };
    }

    match fs::symlink_metadata(&plugin_path) {
        Err(_) => HarnessHealth {
            harness: HarnessKind::Antigravity,
            detected: true,
            installed: false,
            installed_version: None,
            expected_version: expected_version.to_string(),
            source_path: None,
            status: HarnessStatus::Missing,
            detail: format!("plugin not installed at {}", plugin_path.display()),
        },
        Ok(meta) => {
            let resolved_src = if meta.file_type().is_symlink() {
                fs::read_link(&plugin_path)
                    .ok()
                    .map(|p| p.display().to_string())
            } else {
                Some(plugin_path.display().to_string())
            };
            if meta.file_type().is_symlink() && !plugin_path.exists() {
                return HarnessHealth {
                    harness: HarnessKind::Antigravity,
                    detected: true,
                    installed: false,
                    installed_version: None,
                    expected_version: expected_version.to_string(),
                    source_path: resolved_src,
                    status: HarnessStatus::BrokenSymlink,
                    detail: format!("broken symlink at {}", plugin_path.display()),
                };
            }
            let manifest = plugin_path.join("plugin.json");
            let ver = read_json_version(&manifest);
            let (status, detail) = match ver.as_deref() {
                Some(v) if v == expected_version => (HarnessStatus::Ok, format!("v{v} installed")),
                Some(v) => (
                    HarnessStatus::Stale,
                    format!("v{v} installed (expected v{expected_version})"),
                ),
                None => (
                    HarnessStatus::Stale,
                    format!("missing version field in {}", manifest.display()),
                ),
            };
            HarnessHealth {
                harness: HarnessKind::Antigravity,
                detected: true,
                installed: true,
                installed_version: ver,
                expected_version: expected_version.to_string(),
                source_path: resolved_src,
                status,
                detail,
            }
        }
    }
}

pub(super) fn inspect_claude(paths: &HostPaths, expected_version: &str) -> HarnessHealth {
    let claude_dir = paths.home_dir.join(".claude");
    let detected =
        claude_dir.is_dir() || find_executable_in_path("claude", &paths.path_env).is_some();
    if !detected {
        return HarnessHealth {
            harness: HarnessKind::Claude,
            detected: false,
            installed: false,
            installed_version: None,
            expected_version: expected_version.to_string(),
            source_path: None,
            status: HarnessStatus::NotInstalled,
            detail: "Claude Code not detected on host".to_string(),
        };
    }

    let installed_json = claude_dir.join("plugins/installed_plugins.json");
    let mut found_ver: Option<String> = None;
    let mut found_path: Option<String> = None;

    if let Ok(text) = fs::read_to_string(&installed_json)
        && let Ok(val) = serde_json::from_str::<Value>(&text)
    {
        let entries = val
            .get("plugins")
            .and_then(|p| p.get("fireclick@fireclick-plugins"))
            .or_else(|| val.get("fireclick@fireclick-plugins"))
            .and_then(Value::as_array);
        if let Some(arr) = entries
            && let Some(first) = arr.first()
        {
            found_ver = first
                .get("version")
                .and_then(Value::as_str)
                .map(ToString::to_string);
            found_path = first
                .get("installPath")
                .and_then(Value::as_str)
                .map(ToString::to_string);
        }
    }

    if let Some(ref p) = found_path {
        let p_buf = PathBuf::from(p);
        if !p_buf.exists() {
            let detail = format!("registered installPath missing: {p}");
            return HarnessHealth {
                harness: HarnessKind::Claude,
                detected: true,
                installed: false,
                installed_version: found_ver,
                expected_version: expected_version.to_string(),
                source_path: found_path,
                status: HarnessStatus::Missing,
                detail,
            };
        }
        if found_ver.is_none() {
            found_ver = read_json_version(&p_buf.join(".claude-plugin/plugin.json"));
        }
    }

    let Some(ver) = found_ver else {
        return HarnessHealth {
            harness: HarnessKind::Claude,
            detected: true,
            installed: false,
            installed_version: None,
            expected_version: expected_version.to_string(),
            source_path: found_path,
            status: HarnessStatus::Missing,
            detail: "fireclick@fireclick-plugins not installed in Claude Code".to_string(),
        };
    };

    let (status, detail) = if ver == expected_version {
        (HarnessStatus::Ok, format!("v{ver} installed"))
    } else {
        (
            HarnessStatus::Stale,
            format!("v{ver} installed (expected v{expected_version})"),
        )
    };
    HarnessHealth {
        harness: HarnessKind::Claude,
        detected: true,
        installed: true,
        installed_version: Some(ver),
        expected_version: expected_version.to_string(),
        source_path: found_path,
        status,
        detail,
    }
}

pub(super) fn inspect_codex(paths: &HostPaths, expected_version: &str) -> HarnessHealth {
    let codex_dir = paths.home_dir.join(".codex");
    let detected =
        codex_dir.is_dir() || find_executable_in_path("codex", &paths.path_env).is_some();
    if !detected {
        return HarnessHealth {
            harness: HarnessKind::Codex,
            detected: false,
            installed: false,
            installed_version: None,
            expected_version: expected_version.to_string(),
            source_path: None,
            status: HarnessStatus::NotInstalled,
            detail: "Codex not detected on host".to_string(),
        };
    }

    let config_path = codex_dir.join("config.toml");
    let mut enabled_in_config = false;
    let mut marketplace_source: Option<String> = None;
    if let Ok(text) = fs::read_to_string(&config_path)
        && let Ok(parsed) = toml::from_str::<toml::Value>(&text)
    {
        enabled_in_config = parsed
            .get("plugins")
            .and_then(|p| p.get("fireclick@fireclick-plugins"))
            .and_then(|e| e.get("enabled"))
            .and_then(toml::Value::as_bool)
            .unwrap_or(false);
        marketplace_source = parsed
            .get("marketplaces")
            .and_then(|m| m.get("fireclick-plugins"))
            .and_then(|e| e.get("source"))
            .and_then(toml::Value::as_str)
            .map(ToString::to_string);
    }

    let cache_dir = codex_dir.join("plugins/cache/fireclick-plugins/fireclick");
    let mut best_cached: Option<((u64, u64, u64), String, PathBuf)> = None;
    if let Ok(entries) = fs::read_dir(&cache_dir) {
        for entry in entries.flatten() {
            let dir_path = entry.path();
            if !dir_path.is_dir() {
                continue;
            }
            let manifest = dir_path.join(".codex-plugin/plugin.json");
            let ver = read_json_version(&manifest).or_else(|| {
                dir_path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .map(ToString::to_string)
            });
            if let Some(v) = ver
                && let Some(sv) = parse_semver(&v)
            {
                let replace = best_cached.as_ref().is_none_or(|(cur, _, _)| sv > *cur);
                if replace {
                    best_cached = Some((sv, v, dir_path));
                }
            }
        }
    }

    let Some((_, ver, cached_path)) = best_cached else {
        let detail = if enabled_in_config {
            "enabled in ~/.codex/config.toml but plugin cache is missing".to_string()
        } else {
            "fireclick@fireclick-plugins not installed in Codex".to_string()
        };
        return HarnessHealth {
            harness: HarnessKind::Codex,
            detected: true,
            installed: false,
            installed_version: None,
            expected_version: expected_version.to_string(),
            source_path: marketplace_source,
            status: HarnessStatus::Missing,
            detail,
        };
    };

    let source_display = marketplace_source.unwrap_or_else(|| cached_path.display().to_string());
    let (status, detail) = if ver == expected_version && enabled_in_config {
        (HarnessStatus::Ok, format!("v{ver} installed"))
    } else if ver != expected_version {
        (
            HarnessStatus::Stale,
            format!("v{ver} cached (expected v{expected_version})"),
        )
    } else {
        (
            HarnessStatus::Missing,
            format!("v{ver} cached but disabled in ~/.codex/config.toml"),
        )
    };

    HarnessHealth {
        harness: HarnessKind::Codex,
        detected: true,
        installed: enabled_in_config,
        installed_version: Some(ver),
        expected_version: expected_version.to_string(),
        source_path: Some(source_display),
        status,
        detail,
    }
}

pub(super) fn inspect_grok(paths: &HostPaths, expected_version: &str) -> HarnessHealth {
    let grok_dir = paths.home_dir.join(".grok");
    let detected = grok_dir.is_dir() || find_executable_in_path("grok", &paths.path_env).is_some();
    if !detected {
        return HarnessHealth {
            harness: HarnessKind::Grok,
            detected: false,
            installed: false,
            installed_version: None,
            expected_version: expected_version.to_string(),
            source_path: None,
            status: HarnessStatus::NotInstalled,
            detail: "Grok not detected on host".to_string(),
        };
    }

    let registry_path = grok_dir.join("installed-plugins/registry.json");
    let mut found_ver: Option<String> = None;
    let mut found_source: Option<String> = None;
    let mut install_dir_exists = false;

    if let Ok(text) = fs::read_to_string(&registry_path)
        && let Ok(val) = serde_json::from_str::<Value>(&text)
        && let Some(repos) = val.get("repos").and_then(Value::as_object)
    {
        for repo in repos.values() {
            if let Some(fc) = repo.get("plugins").and_then(|p| p.get("fireclick")) {
                found_ver = fc
                    .get("version")
                    .and_then(Value::as_str)
                    .map(ToString::to_string);
                found_source = repo
                    .get("kind")
                    .and_then(|k| k.get("source_path"))
                    .and_then(Value::as_str)
                    .or_else(|| repo.get("path").and_then(Value::as_str))
                    .map(ToString::to_string);
                install_dir_exists = repo
                    .get("path")
                    .and_then(Value::as_str)
                    .is_some_and(|p| Path::new(p).exists());
                break;
            }
        }
    }

    let Some(ver) = found_ver else {
        return HarnessHealth {
            harness: HarnessKind::Grok,
            detected: true,
            installed: false,
            installed_version: None,
            expected_version: expected_version.to_string(),
            source_path: found_source,
            status: HarnessStatus::Missing,
            detail: "fireclick plugin not installed in Grok".to_string(),
        };
    };

    if !install_dir_exists {
        return HarnessHealth {
            harness: HarnessKind::Grok,
            detected: true,
            installed: false,
            installed_version: Some(ver),
            expected_version: expected_version.to_string(),
            source_path: found_source,
            status: HarnessStatus::Missing,
            detail: "Grok plugin directory listed in registry.json is missing on disk".to_string(),
        };
    }

    let (status, detail) = if ver == expected_version {
        (HarnessStatus::Ok, format!("v{ver} installed"))
    } else {
        (
            HarnessStatus::Stale,
            format!("v{ver} installed (expected v{expected_version})"),
        )
    };
    HarnessHealth {
        harness: HarnessKind::Grok,
        detected: true,
        installed: true,
        installed_version: Some(ver),
        expected_version: expected_version.to_string(),
        source_path: found_source,
        status,
        detail,
    }
}

fn is_fireclick_pi_package(entry: &str) -> bool {
    let norm = entry.replace('\\', "/");
    norm.ends_with("/plugins/pi") && norm.contains("fireclick")
}

pub(super) fn inspect_pi(paths: &HostPaths, expected_version: &str) -> HarnessHealth {
    let pi_dir = paths.home_dir.join(".pi");
    let detected = pi_dir.is_dir() || find_executable_in_path("pi", &paths.path_env).is_some();
    if !detected {
        return HarnessHealth {
            harness: HarnessKind::Pi,
            detected: false,
            installed: false,
            installed_version: None,
            expected_version: expected_version.to_string(),
            source_path: None,
            status: HarnessStatus::NotInstalled,
            detail: "Pi not detected on host".to_string(),
        };
    }

    let settings_path = pi_dir.join("agent/settings.json");
    let mut matched_pkg: Option<String> = None;
    if let Ok(text) = fs::read_to_string(&settings_path)
        && let Ok(val) = serde_json::from_str::<Value>(&text)
        && let Some(pkgs) = val.get("packages").and_then(Value::as_array)
    {
        for p in pkgs {
            if let Some(s) = p.as_str()
                && is_fireclick_pi_package(s)
            {
                matched_pkg = Some(s.to_string());
                break;
            }
        }
    }

    let Some(pkg_path_str) = matched_pkg else {
        return HarnessHealth {
            harness: HarnessKind::Pi,
            detected: true,
            installed: false,
            installed_version: None,
            expected_version: expected_version.to_string(),
            source_path: None,
            status: HarnessStatus::Missing,
            detail: format!(
                "fireclick Pi package not listed in {}",
                settings_path.display()
            ),
        };
    };

    let pkg_dir = PathBuf::from(&pkg_path_str);
    for required in ["index.ts", "model-keys.ts"] {
        if !pkg_dir.join(required).is_file() {
            return HarnessHealth {
                harness: HarnessKind::Pi,
                detected: true,
                installed: false,
                installed_version: None,
                expected_version: expected_version.to_string(),
                source_path: Some(pkg_path_str),
                status: HarnessStatus::Missing,
                detail: format!("Pi package missing {required} at {}", pkg_dir.display()),
            };
        }
    }

    let ver = read_json_version(&pkg_dir.join("package.json"));
    let (status, detail) = match ver.as_deref() {
        Some(v) if v == expected_version => (HarnessStatus::Ok, format!("v{v} installed")),
        Some(v) => (
            HarnessStatus::Stale,
            format!("v{v} installed (expected v{expected_version})"),
        ),
        None => (
            HarnessStatus::Stale,
            format!("missing version in {}/package.json", pkg_dir.display()),
        ),
    };
    HarnessHealth {
        harness: HarnessKind::Pi,
        detected: true,
        installed: true,
        installed_version: ver,
        expected_version: expected_version.to_string(),
        source_path: Some(pkg_path_str),
        status,
        detail,
    }
}

fn run_harness_cmd(
    bin: &Path,
    args: &[&str],
    paths: &HostPaths,
) -> Result<(bool, String), CliError> {
    let out = Command::new(bin)
        .args(args)
        .env("HOME", &paths.home_dir)
        .env("PATH", &paths.path_env)
        .env("FIRECLICK_HOME", &paths.fireclick_home)
        .output()
        .map_err(|e| CliError::Usage(format!("failed to run '{}': {e}", bin.display())))?;
    let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
    let stdout = String::from_utf8_lossy(&out.stdout).trim().to_string();
    let combined = if stderr.is_empty() { stdout } else { stderr };
    Ok((out.status.success(), combined))
}

pub(super) fn reconcile_antigravity(
    paths: &HostPaths,
    plugin_root: &Path,
) -> Result<UpdateActionResult, CliError> {
    let src = plugin_root.join("plugins/antigravity");
    if !src.is_dir() {
        return Ok(UpdateActionResult {
            target: "antigravity".to_string(),
            status: "failed".to_string(),
            detail: format!("plugin source missing at {}", src.display()),
        });
    }
    let plugins_dir = paths.home_dir.join(".gemini/config/plugins");
    fs::create_dir_all(&plugins_dir)?;
    let target = plugins_dir.join("fireclick");

    if let Ok(meta) = fs::symlink_metadata(&target) {
        if meta.file_type().is_symlink() {
            let _ = fs::remove_file(&target);
        } else if meta.is_dir() {
            fs::remove_dir_all(&target)?;
        } else {
            fs::remove_file(&target)?;
        }
    }

    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&src, &target)?;
    }
    #[cfg(not(unix))]
    {
        return Ok(UpdateActionResult {
            target: "antigravity".to_string(),
            status: "failed".to_string(),
            detail: "symlink installation is only supported on Unix hosts".to_string(),
        });
    }

    Ok(UpdateActionResult {
        target: "antigravity".to_string(),
        status: "updated".to_string(),
        detail: format!("linked {} -> {}", target.display(), src.display()),
    })
}

pub(super) fn reconcile_claude(
    paths: &HostPaths,
    plugin_root: &Path,
) -> Result<UpdateActionResult, CliError> {
    let Some(claude_bin) = find_executable_in_path("claude", &paths.path_env) else {
        return Ok(UpdateActionResult {
            target: "claude".to_string(),
            status: "skipped".to_string(),
            detail: "`claude` CLI not found on PATH".to_string(),
        });
    };

    let known_path = paths
        .home_dir
        .join(".claude/plugins/known_marketplaces.json");
    let root_str = plugin_root.display().to_string();
    let existing_loc = fs::read_to_string(&known_path)
        .ok()
        .and_then(|t| serde_json::from_str::<Value>(&t).ok())
        .and_then(|v| {
            v.get("fireclick-plugins").and_then(|entry| {
                entry
                    .get("installLocation")
                    .and_then(Value::as_str)
                    .or_else(|| {
                        entry
                            .get("source")
                            .and_then(|s| s.get("path"))
                            .and_then(Value::as_str)
                    })
                    .map(ToString::to_string)
            })
        });

    match existing_loc.as_deref() {
        None => {
            let _ = run_harness_cmd(
                &claude_bin,
                &["plugin", "marketplace", "add", &root_str],
                paths,
            );
        }
        Some(loc) if loc != root_str => {
            let _ = run_harness_cmd(
                &claude_bin,
                &["plugin", "marketplace", "remove", "fireclick-plugins"],
                paths,
            );
            let _ = run_harness_cmd(
                &claude_bin,
                &["plugin", "marketplace", "add", &root_str],
                paths,
            );
        }
        Some(_) => {
            let _ = run_harness_cmd(
                &claude_bin,
                &["plugin", "marketplace", "update", "fireclick-plugins"],
                paths,
            );
        }
    }

    let (ok, msg) = run_harness_cmd(
        &claude_bin,
        &["plugin", "update", "fireclick@fireclick-plugins"],
        paths,
    )?;
    if ok {
        return Ok(UpdateActionResult {
            target: "claude".to_string(),
            status: "updated".to_string(),
            detail: "updated fireclick@fireclick-plugins".to_string(),
        });
    }

    let (inst_ok, inst_msg) = run_harness_cmd(
        &claude_bin,
        &["plugin", "install", "fireclick@fireclick-plugins"],
        paths,
    )?;
    if inst_ok {
        Ok(UpdateActionResult {
            target: "claude".to_string(),
            status: "updated".to_string(),
            detail: "installed fireclick@fireclick-plugins".to_string(),
        })
    } else {
        Ok(UpdateActionResult {
            target: "claude".to_string(),
            status: "failed".to_string(),
            detail: format!("update failed ({msg}); install failed ({inst_msg})"),
        })
    }
}

pub(super) fn reconcile_codex(
    paths: &HostPaths,
    plugin_root: &Path,
) -> Result<UpdateActionResult, CliError> {
    let Some(codex_bin) = find_executable_in_path("codex", &paths.path_env) else {
        return Ok(UpdateActionResult {
            target: "codex".to_string(),
            status: "skipped".to_string(),
            detail: "`codex` CLI not found on PATH".to_string(),
        });
    };

    let config_path = paths.home_dir.join(".codex/config.toml");
    let root_str = plugin_root.display().to_string();
    let current_source = fs::read_to_string(&config_path)
        .ok()
        .and_then(|t| toml::from_str::<toml::Value>(&t).ok())
        .and_then(|v| {
            v.get("marketplaces")
                .and_then(|m| m.get("fireclick-plugins"))
                .and_then(|e| e.get("source"))
                .and_then(toml::Value::as_str)
                .map(ToString::to_string)
        });

    match current_source.as_deref() {
        None => {
            let _ = run_harness_cmd(
                &codex_bin,
                &["plugin", "marketplace", "add", &root_str],
                paths,
            );
        }
        Some(loc) if loc != root_str => {
            let _ = run_harness_cmd(
                &codex_bin,
                &["plugin", "marketplace", "remove", "fireclick-plugins"],
                paths,
            );
            let _ = run_harness_cmd(
                &codex_bin,
                &["plugin", "marketplace", "add", &root_str],
                paths,
            );
        }
        Some(_) => {}
    }

    // Remove stale local cache entry first so `codex plugin add` copies the fresh plugin version.
    let _ = run_harness_cmd(
        &codex_bin,
        &["plugin", "remove", "fireclick@fireclick-plugins"],
        paths,
    );
    let (ok, msg) = run_harness_cmd(
        &codex_bin,
        &["plugin", "add", "fireclick@fireclick-plugins"],
        paths,
    )?;

    if ok {
        Ok(UpdateActionResult {
            target: "codex".to_string(),
            status: "updated".to_string(),
            detail: "re-installed fireclick@fireclick-plugins".to_string(),
        })
    } else {
        Ok(UpdateActionResult {
            target: "codex".to_string(),
            status: "failed".to_string(),
            detail: format!("codex plugin add failed: {msg}"),
        })
    }
}

pub(super) fn reconcile_grok(
    paths: &HostPaths,
    plugin_root: &Path,
) -> Result<UpdateActionResult, CliError> {
    let Some(grok_bin) = find_executable_in_path("grok", &paths.path_env) else {
        return Ok(UpdateActionResult {
            target: "grok".to_string(),
            status: "skipped".to_string(),
            detail: "`grok` CLI not found on PATH".to_string(),
        });
    };

    let grok_src = plugin_root.join("plugins/grok");
    if !grok_src.is_dir() {
        return Ok(UpdateActionResult {
            target: "grok".to_string(),
            status: "failed".to_string(),
            detail: format!("plugin source missing at {}", grok_src.display()),
        });
    }
    let grok_src_str = grok_src.display().to_string();
    let _ = run_harness_cmd(&grok_bin, &["plugin", "uninstall", "fireclick"], paths);
    let (ok, msg) = run_harness_cmd(
        &grok_bin,
        &["plugin", "install", &grok_src_str, "--trust"],
        paths,
    )?;

    if ok {
        Ok(UpdateActionResult {
            target: "grok".to_string(),
            status: "updated".to_string(),
            detail: format!("installed from {grok_src_str}"),
        })
    } else {
        Ok(UpdateActionResult {
            target: "grok".to_string(),
            status: "failed".to_string(),
            detail: format!("grok plugin install failed: {msg}"),
        })
    }
}

pub(super) fn reconcile_pi(
    paths: &HostPaths,
    plugin_root: &Path,
) -> Result<UpdateActionResult, CliError> {
    let pi_src = plugin_root.join("plugins/pi");
    for required in ["index.ts", "model-keys.ts"] {
        if !pi_src.join(required).is_file() {
            return Ok(UpdateActionResult {
                target: "pi".to_string(),
                status: "failed".to_string(),
                detail: format!("Pi plugin missing {required} at {}", pi_src.display()),
            });
        }
    }
    let pi_src_str = pi_src.display().to_string();
    let settings_path = paths.home_dir.join(".pi/agent/settings.json");
    let mut root: Value = if settings_path.is_file() {
        let raw = fs::read_to_string(&settings_path)?;
        serde_json::from_str(&raw).map_err(|e| {
            CliError::Usage(format!("failed to parse {}: {e}", settings_path.display()))
        })?
    } else {
        json!({})
    };

    let Some(obj) = root.as_object_mut() else {
        return Ok(UpdateActionResult {
            target: "pi".to_string(),
            status: "failed".to_string(),
            detail: format!("{} is not a JSON object", settings_path.display()),
        });
    };

    let pkgs = obj
        .entry("packages".to_string())
        .or_insert_with(|| Value::Array(Vec::new()));
    let Some(arr) = pkgs.as_array_mut() else {
        return Ok(UpdateActionResult {
            target: "pi".to_string(),
            status: "failed".to_string(),
            detail: format!("'packages' in {} is not an array", settings_path.display()),
        });
    };

    let mut replaced = false;
    let mut already_exact = false;
    for entry in arr.iter_mut() {
        if let Some(s) = entry.as_str()
            && is_fireclick_pi_package(s)
        {
            if s == pi_src_str {
                already_exact = true;
            } else {
                *entry = Value::String(pi_src_str.clone());
                replaced = true;
            }
            break;
        }
    }

    if already_exact {
        return Ok(UpdateActionResult {
            target: "pi".to_string(),
            status: "up_to_date".to_string(),
            detail: format!("packages already references {pi_src_str}"),
        });
    }
    if !replaced {
        arr.push(Value::String(pi_src_str.clone()));
    }

    let serialized = serde_json::to_string_pretty(&root)? + "\n";
    write_file_atomically(&settings_path, serialized.as_bytes())?;
    Ok(UpdateActionResult {
        target: "pi".to_string(),
        status: "updated".to_string(),
        detail: format!("wired {pi_src_str} in {}", settings_path.display()),
    })
}
