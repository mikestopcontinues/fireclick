use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use super::{HostPaths, McpProcessStatus};

pub fn inspect_mcp_processes() -> Vec<McpProcessStatus> {
    let my_pid = std::process::id();
    let Ok(output) = Command::new("ps").args(["-eo", "pid=,args="]).output() else {
        return Vec::new();
    };
    if !output.status.success() {
        return Vec::new();
    }
    let text = String::from_utf8_lossy(&output.stdout);
    let mut out = Vec::new();
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Some((pid_str, args_str)) = trimmed.split_once(char::is_whitespace) else {
            continue;
        };
        let Ok(pid) = pid_str.trim().parse::<u32>() else {
            continue;
        };
        if pid == my_pid {
            continue;
        }
        let cmd = args_str.trim();
        if is_fireclick_mcp_command(cmd) {
            out.push(McpProcessStatus {
                pid,
                command: cmd.to_string(),
            });
        }
    }
    out
}

fn canonicalize_binary_path(path: &Path) -> PathBuf {
    if let Ok(canon) = fs::canonicalize(path) {
        return canon;
    }
    if let (Some(parent), Some(file_name)) = (path.parent(), path.file_name())
        && let Ok(canon_parent) = fs::canonicalize(parent)
    {
        return canon_parent.join(file_name);
    }
    path.to_path_buf()
}

fn is_mcp_subcommand_tokens<'a>(mut tokens: impl Iterator<Item = &'a str>) -> bool {
    while let Some(tok) = tokens.next() {
        match tok {
            "--json" | "--version-json" => {}
            "--cwd" | "--backend" | "--remote-url" => {
                if tokens.next().is_none() {
                    return false;
                }
            }
            s if s.starts_with("--cwd=")
                || s.starts_with("--backend=")
                || s.starts_with("--remote-url=") => {}
            "--" => return false,
            s if s.starts_with('-') => return false,
            subcmd => return subcmd == "mcp",
        }
    }
    false
}

#[cfg(target_os = "macos")]
fn verified_process_exe(pid: u32) -> Option<PathBuf> {
    use std::ffi::OsString;
    use std::os::unix::ffi::OsStringExt;

    const PROC_PIDPATHINFO_MAXSIZE: usize = 4096;
    unsafe extern "C" {
        fn proc_pidpath(pid: i32, buffer: *mut u8, buffersize: u32) -> i32;
    }

    let pid_i32 = i32::try_from(pid).ok()?;
    let mut buf = vec![0_u8; PROC_PIDPATHINFO_MAXSIZE];
    // SAFETY: `proc_pidpath` writes at most `buffersize` bytes into `buf` and returns
    // the byte length written (> 0) on success or <= 0 on failure.
    let len = unsafe { proc_pidpath(pid_i32, buf.as_mut_ptr(), buf.len() as u32) };
    if len <= 0 {
        return None;
    }
    let len_usize = usize::try_from(len).ok()?;
    if len_usize > buf.len() {
        return None;
    }
    buf.truncate(len_usize);
    Some(PathBuf::from(OsString::from_vec(buf)))
}

#[cfg(target_os = "linux")]
fn verified_process_exe(pid: u32) -> Option<PathBuf> {
    let raw = fs::read_link(format!("/proc/{pid}/exe")).ok()?;
    let raw_str = raw.to_string_lossy();
    if let Some(stripped) = raw_str.strip_suffix(" (deleted)") {
        Some(PathBuf::from(stripped))
    } else {
        Some(raw)
    }
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn verified_process_exe(_pid: u32) -> Option<PathBuf> {
    None
}

#[cfg(target_os = "macos")]
fn verified_process_argv(pid: u32) -> Option<Vec<String>> {
    use std::ffi::OsString;
    use std::os::unix::ffi::OsStringExt;

    const CTL_KERN: i32 = 1;
    const KERN_PROCARGS2: i32 = 49;
    unsafe extern "C" {
        fn sysctl(
            name: *const i32,
            namelen: u32,
            oldp: *mut u8,
            oldlenp: *mut usize,
            newp: *const u8,
            newlen: usize,
        ) -> i32;
    }

    let pid_i32 = i32::try_from(pid).ok()?;
    let mib = [CTL_KERN, KERN_PROCARGS2, pid_i32];
    let mut size: usize = 0;
    // SAFETY: Standard Darwin `KERN_PROCARGS2` size probe with null `oldp`.
    let rc = unsafe {
        sysctl(
            mib.as_ptr(),
            mib.len() as u32,
            std::ptr::null_mut(),
            &raw mut size,
            std::ptr::null(),
            0,
        )
    };
    if rc != 0 || size < 4 {
        return None;
    }
    let mut buf = vec![0_u8; size];
    // SAFETY: `buf` has capacity `size` matching `&raw mut size`.
    let rc = unsafe {
        sysctl(
            mib.as_ptr(),
            mib.len() as u32,
            buf.as_mut_ptr(),
            &raw mut size,
            std::ptr::null(),
            0,
        )
    };
    if rc != 0 || size < 4 || size > buf.len() {
        return None;
    }
    buf.truncate(size);
    let argc = i32::from_ne_bytes([buf[0], buf[1], buf[2], buf[3]]);
    if argc <= 0 || argc > 10_000 {
        return None;
    }
    let argc_usize = usize::try_from(argc).ok()?;
    let mut idx = 4;
    // Skip `exec_path` and its trailing NUL alignment padding to reach `argv[0]`.
    while idx < buf.len() && buf[idx] != 0 {
        idx += 1;
    }
    while idx < buf.len() && buf[idx] == 0 {
        idx += 1;
    }
    let mut argv = Vec::with_capacity(argc_usize.min(64));
    for _ in 0..argc_usize {
        if idx >= buf.len() {
            return None;
        }
        let start = idx;
        while idx < buf.len() && buf[idx] != 0 {
            idx += 1;
        }
        if idx >= buf.len() {
            return None;
        }
        argv.push(
            OsString::from_vec(buf[start..idx].to_vec())
                .to_string_lossy()
                .into_owned(),
        );
        idx += 1;
    }
    Some(argv)
}

#[cfg(target_os = "linux")]
fn verified_process_argv(pid: u32) -> Option<Vec<String>> {
    use std::ffi::OsString;
    use std::os::unix::ffi::OsStringExt;

    let bytes = fs::read(format!("/proc/{pid}/cmdline")).ok()?;
    if bytes.is_empty() {
        return None;
    }
    let slice = bytes.strip_suffix(&[0]).unwrap_or(&bytes);
    let argv: Vec<String> = slice
        .split(|&b| b == 0)
        .map(|part| {
            OsString::from_vec(part.to_vec())
                .to_string_lossy()
                .into_owned()
        })
        .collect();
    if argv.is_empty() { None } else { Some(argv) }
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn verified_process_argv(_pid: u32) -> Option<Vec<String>> {
    None
}

pub(super) fn mcp_process_matches_host_verified(
    argv: &[&str],
    verified_exe: Option<&Path>,
    paths: &HostPaths,
) -> bool {
    let Some((&argv0, rest)) = argv.split_first() else {
        return false;
    };
    let target_bin = canonicalize_binary_path(&paths.installed_binary_path());

    // 1. Verify executable identity strictly; fail closed whenever ambiguous (reject relative
    //    `argv0` unconditionally when kernel exe identity is unavailable, even if FIRECLICK_HOME is relative).
    if let Some(exe) = verified_exe {
        if !exe.is_absolute() || canonicalize_binary_path(exe) != target_bin {
            return false;
        }
    } else {
        let argv0_path = Path::new(argv0);
        if !argv0_path.is_absolute() || canonicalize_binary_path(argv0_path) != target_bin {
            return false;
        }
    }

    // 2. Verify actual `mcp` subcommand position from exact NUL-delimited argv boundaries.
    is_mcp_subcommand_tokens(rest.iter().copied())
}

#[derive(Debug, Clone)]
pub(super) struct CapturedMcpProcess {
    pid: u32,
    exe: PathBuf,
    argv: Vec<String>,
}

pub(super) fn inspect_mcp_processes_for_host_captured(
    paths: &HostPaths,
) -> Vec<CapturedMcpProcess> {
    let my_pid = std::process::id();
    let Ok(output) = Command::new("ps").args(["-eo", "pid="]).output() else {
        return Vec::new();
    };
    if !output.status.success() {
        return Vec::new();
    }
    let text = String::from_utf8_lossy(&output.stdout);
    let mut out = Vec::new();
    for line in text.lines() {
        let Ok(pid) = line.trim().parse::<u32>() else {
            continue;
        };
        if pid == my_pid {
            continue;
        }
        // Fail closed unless both kernel executable path and exact native argv are available.
        let Some(exe) = verified_process_exe(pid) else {
            continue;
        };
        let Some(argv) = verified_process_argv(pid) else {
            continue;
        };
        let argv_refs: Vec<&str> = argv.iter().map(String::as_str).collect();
        if mcp_process_matches_host_verified(&argv_refs, Some(&exe), paths) {
            out.push(CapturedMcpProcess { pid, exe, argv });
        }
    }
    out
}

pub fn inspect_mcp_processes_for_host(paths: &HostPaths) -> Vec<McpProcessStatus> {
    inspect_mcp_processes_for_host_captured(paths)
        .into_iter()
        .map(|p| McpProcessStatus {
            pid: p.pid,
            command: p.argv.join(" "),
        })
        .collect()
}

pub(super) fn is_fireclick_mcp_command(cmd: &str) -> bool {
    let mut tokens = cmd.split_whitespace();
    let Some(first) = tokens.next() else {
        return false;
    };
    let bin_name = Path::new(first)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(first);
    if bin_name != "fireclick" {
        return false;
    }
    is_mcp_subcommand_tokens(tokens)
}

pub(super) fn recycle_captured_mcp_processes(procs: &[CapturedMcpProcess]) -> usize {
    let mut signaled = 0usize;
    let kill_bin = if cfg!(unix) { "/bin/kill" } else { "kill" };
    for proc_info in procs {
        // Guard against PID reuse between pre-replacement capture and SIGTERM delivery using
        // both kernel executable path and exact native NUL-delimited argv comparison.
        if verified_process_exe(proc_info.pid).as_deref() != Some(proc_info.exe.as_path()) {
            continue;
        }
        if verified_process_argv(proc_info.pid).as_deref() != Some(proc_info.argv.as_slice()) {
            continue;
        }
        let status = Command::new(kill_bin)
            .args(["-TERM", &proc_info.pid.to_string()])
            .status();
        if status.is_ok_and(|s| s.success()) {
            signaled += 1;
        }
    }
    signaled
}
