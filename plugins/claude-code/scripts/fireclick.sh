#!/bin/sh
set -eu

is_truthy() {
  val="${1:-}"
  val="${val#"${val%%[![:space:]]*}"}"
  val="${val%"${val##*[![:space:]]}"}"
  case "$val" in
    1|[Tt][Rr][Uu][Ee]|[Yy][Ee][Ss]|[Oo][Nn]) return 0 ;;
    *) return 1 ;;
  esac
}

# Fast <2ms recursion guard for nested sidecar or Decision Engine subprocesses.
if [ "${1:-}" = "hook" ] && is_truthy "${FIRECLICK_SUBPROCESS:-}"; then
  exit 0
fi

# Ensure Homebrew, Cargo, and local user bins are visible even when launched from GUI apps.
PATH="/opt/homebrew/bin:/usr/local/bin:${HOME:-}/.cargo/bin:${HOME:-}/.local/bin:${PATH:-/usr/bin:/bin}"
export PATH

SCRIPT_DIR="$(CDPATH='' cd -- "$(dirname -- "$0")" && pwd -P)"
PLUGIN_DIR="$(CDPATH='' cd -- "${SCRIPT_DIR}/.." && pwd -P)"
export FIRECLICK_PLUGIN_ROOT="${FIRECLICK_PLUGIN_ROOT:-$PLUGIN_DIR}"
WORKSPACE_DIR="${CLAUDE_PROJECT_DIR:-${GROK_WORKSPACE_ROOT:-$PWD}}"
AS_HOME="${FIRECLICK_HOME:-${HOME:-}/.agents/fireclick}"

if [ "${1:-}" = "hook" ] && [ -n "${CLAUDE_PROJECT_DIR:-${GROK_WORKSPACE_ROOT:-}}" ] && [ -d "$WORKSPACE_DIR" ]; then
  cd -- "$WORKSPACE_DIR"
fi

# 1. Explicit binary override.
if [ -n "${FIRECLICK_BIN:-}" ] && [ -x "$FIRECLICK_BIN" ]; then
  exec "$FIRECLICK_BIN" "$@"
fi

main_worktree_root() {
  dir="$1"
  command -v git >/dev/null 2>&1 || return 1
  [ -d "$dir" ] || return 1
  common="$(git -C "$dir" rev-parse --git-common-dir 2>/dev/null || true)"
  [ -n "$common" ] || return 1
  case "$common" in
    /*) ;;
    *) common="${dir}/${common}" ;;
  esac
  parent="$(CDPATH='' cd -- "${common}/.." 2>/dev/null && pwd -P || true)"
  [ -n "$parent" ] || return 1
  printf '%s\n' "$parent"
}

is_fireclick_checkout() {
  dir="$1"
  [ -n "$dir" ] && [ -d "$dir" ] || return 1
  abs="$(CDPATH='' cd -- "$dir" 2>/dev/null && pwd -P || true)"
  [ -n "$abs" ] || return 1
  [ -f "${abs}/Cargo.toml" ] && [ -f "${abs}/crates/fireclick-cli/Cargo.toml" ]
}

plugin_in_local_checkout() {
  is_fireclick_checkout "${PLUGIN_DIR}/../.." && return 0
  is_fireclick_checkout "${PLUGIN_DIR}/../../.." && return 0
  return 1
}

find_in_ancestors() {
  rel_bin="$1"
  for candidate in \
    "${PLUGIN_DIR}/../.." \
    "${PLUGIN_DIR}/../../.." \
    "${FIRECLICK_ROOT:-}"
  do
    [ -n "$candidate" ] || continue
    if [ -d "$candidate" ]; then
      abs="$(CDPATH='' cd -- "$candidate" 2>/dev/null && pwd -P || true)"
      if [ -n "$abs" ] && [ -x "${abs}/${rel_bin}" ]; then
        printf '%s\n' "${abs}/${rel_bin}"
        return 0
      fi
    fi
  done

  for probe in "${PLUGIN_DIR}/../.." "${PLUGIN_DIR}/../../.." "${FIRECLICK_ROOT:-}"; do
    [ -n "$probe" ] || continue
    main_root="$(main_worktree_root "$probe" || true)"
    if [ -n "$main_root" ] && [ -x "${main_root}/${rel_bin}" ]; then
      printf '%s\n' "${main_root}/${rel_bin}"
      return 0
    fi
  done

  return 1
}

# 2. Local dev binary ONLY when the plugin lives inside a FireClick source checkout
#    or FIRECLICK_ROOT is explicitly configured. Globally staged plugins never execute
#    binaries or build.rs from an untrusted opened workspace.
if plugin_in_local_checkout || [ -n "${FIRECLICK_ROOT:-}" ]; then
  if BIN_PATH="$(find_in_ancestors "target/release/fireclick")"; then
    exec "$BIN_PATH" "$@"
  fi
  if BIN_PATH="$(find_in_ancestors "target/debug/fireclick")"; then
    exec "$BIN_PATH" "$@"
  fi
fi

# 3. Installed binary under ${FIRECLICK_HOME:-$HOME/.agents/fireclick}/bin/fireclick.
if [ -n "$AS_HOME" ] && [ -x "${AS_HOME}/bin/fireclick" ]; then
  exec "${AS_HOME}/bin/fireclick" "$@"
fi

# 4. Global binary on PATH.
if command -v fireclick >/dev/null 2>&1; then
  exec fireclick "$@"
fi

find_source_checkout() {
  for candidate in \
    "${PLUGIN_DIR}/../.." \
    "${PLUGIN_DIR}/../../.." \
    "${FIRECLICK_ROOT:-}"
  do
    [ -n "$candidate" ] || continue
    if is_fireclick_checkout "$candidate"; then
      abs="$(CDPATH='' cd -- "$candidate" 2>/dev/null && pwd -P || true)"
      if [ -n "$abs" ]; then
        printf '%s\n' "$abs"
        return 0
      fi
    fi
  done

  for probe in "${PLUGIN_DIR}/../.." "${PLUGIN_DIR}/../../.." "${FIRECLICK_ROOT:-}"; do
    [ -n "$probe" ] || continue
    main_root="$(main_worktree_root "$probe" || true)"
    if is_fireclick_checkout "$main_root"; then
      printf '%s\n' "$main_root"
      return 0
    fi
  done

  return 1
}

verify_sha256() {
  archive_path="$1"
  expected_hex="$2"
  if command -v shasum >/dev/null 2>&1; then
    actual_hex="$(shasum -a 256 "$archive_path" | awk '{print $1}')"
  elif command -v sha256sum >/dev/null 2>&1; then
    actual_hex="$(sha256sum "$archive_path" | awk '{print $1}')"
  elif command -v openssl >/dev/null 2>&1; then
    actual_hex="$(openssl dgst -sha256 "$archive_path" | awk '{print $NF}')"
  else
    return 1
  fi
  [ "$actual_hex" = "$expected_hex" ]
}

validate_release_archive() {
  archive_path="$1"
  asset_name="$2"

  if ! listing="$(tar -tzf "$archive_path" 2>/dev/null)" || [ -z "$listing" ]; then
    printf '%s\n' "fireclick: invalid release archive ${asset_name}; refusing to extract." >&2
    return 1
  fi
  if ! verbose_listing="$(tar -tvzf "$archive_path" 2>/dev/null)" || [ -z "$verbose_listing" ]; then
    printf '%s\n' "fireclick: could not inspect release archive ${asset_name}; refusing to extract." >&2
    return 1
  fi

  invalid_entry=0
  entry_count=0
  while IFS= read -r entry; do
    [ -n "$entry" ] || continue
    entry_count=$((entry_count + 1))
    case "$entry" in
      /*|*../*|*/..|..) invalid_entry=1 ;;
      fireclick|./fireclick) ;;
      *) invalid_entry=1 ;;
    esac
  done <<EOF
$listing
EOF

  while IFS= read -r vline; do
    [ -n "$vline" ] || continue
    case "$vline" in
      l*|h*) invalid_entry=1 ;;
      -*) ;;
      *) invalid_entry=1 ;;
    esac
  done <<EOF
$verbose_listing
EOF

  if [ "$invalid_entry" -ne 0 ] || [ "$entry_count" -ne 1 ]; then
    printf '%s\n' "fireclick: unsafe archive entry in ${asset_name}; refusing to extract." >&2
    return 1
  fi
  return 0
}

bootstrap_release_download() {
  ! is_truthy "${FIRECLICK_OFFLINE:-0}" || return 1
  [ -n "$AS_HOME" ] || return 1
  command -v curl >/dev/null 2>&1 || return 1
  command -v tar >/dev/null 2>&1 || return 1

  uname_s="$(uname -s 2>/dev/null || true)"
  uname_m="$(uname -m 2>/dev/null || true)"
  case "$uname_s" in
    Darwin) os="darwin" ;;
    Linux) os="linux" ;;
    *) return 1 ;;
  esac
  case "$uname_m" in
    arm64|aarch64) arch="aarch64" ;;
    x86_64|amd64) arch="x86_64" ;;
    *) return 1 ;;
  esac

  tag="${FIRECLICK_RELEASE_TAG:-v0.13.0}"
  asset="fireclick-${os}-${arch}.tar.gz"
  base_url="${FIRECLICK_RELEASE_BASE_URL:-https://github.com/mikestopcontinues/fireclick/releases/download/${tag}}"

  stage_dir="$(mktemp -d "${TMPDIR:-/tmp}/fireclick-bootstrap.XXXXXX" 2>/dev/null || true)"
  [ -n "$stage_dir" ] && [ -d "$stage_dir" ] || return 1

  archive="${stage_dir}/${asset}"
  checksum_file="${stage_dir}/${asset}.sha256"

  if ! curl -fsSL --connect-timeout 5 --max-time 30 "${base_url}/${asset}" -o "$archive" 2>/dev/null; then
    rm -rf "$stage_dir"
    return 1
  fi
  if ! curl -fsSL --connect-timeout 5 --max-time 15 "${base_url}/${asset}.sha256" -o "$checksum_file" 2>/dev/null; then
    rm -rf "$stage_dir"
    return 1
  fi

  expected="$(awk '{print $1}' "$checksum_file" | head -n 1)"
  if [ -z "$expected" ] || ! verify_sha256 "$archive" "$expected"; then
    printf '%s\n' "fireclick: SHA-256 verification failed for ${asset}; refusing to install." >&2
    rm -rf "$stage_dir"
    return 1
  fi

  if ! validate_release_archive "$archive" "$asset"; then
    rm -rf "$stage_dir"
    return 1
  fi

  if ! tar -xzf "$archive" -C "$stage_dir" 2>/dev/null || [ ! -f "${stage_dir}/fireclick" ]; then
    rm -rf "$stage_dir"
    return 1
  fi

  mkdir -p "${AS_HOME}/bin"
  tmp_bin="$(mktemp "${AS_HOME}/bin/.fireclick.XXXXXX" 2>/dev/null || true)"
  if [ -z "$tmp_bin" ]; then
    rm -rf "$stage_dir"
    return 1
  fi
  if ! cp "${stage_dir}/fireclick" "$tmp_bin" || ! chmod 755 "$tmp_bin" || ! mv -f "$tmp_bin" "${AS_HOME}/bin/fireclick"; then
    rm -f "$tmp_bin"
    rm -rf "$stage_dir"
    return 1
  fi
  rm -rf "$stage_dir"
  return 0
}

# 5. Auto-bootstrapper (local checkout cargo build first, then SHA-256-verified GitHub Release download).
if ! is_truthy "${FIRECLICK_NO_BOOTSTRAP:-0}"; then
  if SRC_ROOT="$(find_source_checkout)" && command -v cargo >/dev/null 2>&1; then
    if cargo build --release --quiet --manifest-path "${SRC_ROOT}/Cargo.toml" -p fireclick-cli >&2; then
      if [ -x "${SRC_ROOT}/target/release/fireclick" ]; then
        exec "${SRC_ROOT}/target/release/fireclick" "$@"
      fi
    fi
  elif bootstrap_release_download; then
    if [ -x "${AS_HOME}/bin/fireclick" ]; then
      exec "${AS_HOME}/bin/fireclick" "$@"
    fi
  fi
fi

# Hooks always fail open so agent sessions never error when unbuilt or offline.
if [ "${1:-}" = "hook" ]; then
  exit 0
fi

printf '%s\n' "fireclick: binary unavailable. Build locally with 'cargo build --release', install to ~/.agents/fireclick/bin/fireclick, or set FIRECLICK_BIN." >&2
exit 1
