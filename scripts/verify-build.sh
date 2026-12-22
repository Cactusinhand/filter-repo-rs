#!/usr/bin/env bash

# Verify cross-built artifacts under target/releases

set -euo pipefail

RELEASE_DIR="target/releases"
FAILED_COUNT=0
TOTAL_COUNT=0

RED='\033[0;31m'
GREEN='\033[0;32m'
YELLOW='\033[1;33m'
BLUE='\033[0;34m'
NC='\033[0m'

log_info() { echo -e "${GREEN}[INFO]${NC} $1"; }
log_warn() { echo -e "${YELLOW}[WARN]${NC} $1"; }
log_error(){ echo -e "${RED}[ERROR]${NC} $1"; }
log_section(){ echo -e "${BLUE}[SECTION]${NC} $1"; }

run_with_timeout() {
  # run_with_timeout <seconds> <cmd>...
  local secs=$1; shift
  if command -v timeout >/dev/null 2>&1; then
    timeout "${secs}" "$@"
  else
    "$@"
  fi
}

verify_binary() {
  local binary_path=$1
  local target=$2

  echo "  Checking: $(basename "${binary_path}")"

  if [[ ! -f "${binary_path}" || ! -s "${binary_path}" ]]; then
    log_error "  Binary missing or empty"
    return 1
  fi

  # File size (Linux/macOS)
  local size
  size=$(stat -c%s "${binary_path}" 2>/dev/null || stat -f%z "${binary_path}" 2>/dev/null || echo "0")
  if [[ "${size}" -lt 1000000 ]]; then
    log_warn "  Small file size: ${size} bytes"
  else
    echo "  Size: ${size} bytes"
  fi

  # Executable bit for non-Windows
  if [[ "${target}" != *windows* ]]; then
    if [[ -x "${binary_path}" ]]; then
      echo "  Executable bit present"
    else
      log_error "  Missing executable bit"
      return 1
    fi
  fi

  # Try --help on current platform targets
  local current_arch current_os can_run=false
  current_arch=$(uname -m)
  current_os=$(uname -s | tr '[:upper:]' '[:lower:]')
  if [[ ${current_arch} == arm64 ]]; then current_arch=aarch64; fi
  case "${current_os}:${target}" in
    linux:"${current_arch}"-unknown-linux-*|darwin:"${current_arch}"-apple-darwin)
      can_run=true ;;
  esac

  if ${can_run}; then
    echo "  Smoke test --help..."
    if run_with_timeout 10 "${binary_path}" --help >/dev/null 2>&1; then
      echo "  Smoke test passed"
    else
      log_error "  Smoke test failed"
      return 1
    fi
  else
    echo "  Skip run (different platform)"
  fi

  return 0
}

main() {
  log_section "Verify cross-built artifacts"
  if [[ ! -d "${RELEASE_DIR}" ]]; then
    log_error "Release dir not found: ${RELEASE_DIR}"
    log_info "Run: ./scripts/build-cross.sh"
    exit 1
  fi

  log_info "Release dir: ${RELEASE_DIR}"
  local binary filename target
  while IFS= read -r -d '' binary; do
    filename=${binary##*/}
    case "${filename}" in
      filter-repo-rs.exe-*) target=${filename#filter-repo-rs.exe-} ;;
      filter-repo-rs-*) target=${filename#filter-repo-rs-}; target=${target%.exe} ;;
      *) continue ;;
    esac
    case "${target}" in
      *-unknown-linux-gnu|*-unknown-linux-musl|*-apple-darwin|*-pc-windows-gnu|*-pc-windows-msvc) ;;
      *) continue ;;
    esac
    ((++TOTAL_COUNT))
    echo
    log_section "Target: ${target}"
    if verify_binary "${binary}" "${target}"; then
      log_info "${target} OK"
    else
      log_error "${target} FAILED"
      ((++FAILED_COUNT))
    fi
  done < <(find "${RELEASE_DIR}" -maxdepth 1 -type f -print0)

  echo
  log_section "Summary"
  local success_count=$((TOTAL_COUNT - FAILED_COUNT))
  echo "Total: ${TOTAL_COUNT}"
  echo "Success: ${success_count}"
  echo "Failed: ${FAILED_COUNT}"
  if [[ ${TOTAL_COUNT} -eq 0 ]]; then
    log_error "No cross-built binaries found"
    exit 1
  elif [[ ${FAILED_COUNT} -eq 0 ]]; then
    log_info "All binaries verified"
    exit 0
  else
    log_error "${FAILED_COUNT} binaries failed"
    exit 1
  fi
}

if [[ "${1-}" == "--help" || "${1-}" == "-h" ]]; then
  echo "Verify build artifacts"
  echo
  echo "Usage: $0"
  echo "- check existence and size"
  echo "- ensure executable bit (non-Windows)"
  echo "- run --help smoke test when possible"
  echo
  echo "Run build first: ./scripts/build-cross.sh"
  exit 0
fi

main "$@"

