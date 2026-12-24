#!/usr/bin/env bash
# Reproducible two-stage LLVM PGO release build for AudioShare Ultra (E-05).
#
# Verified E-05 impact (docs/exp-audio-peak-experiments.md):
#   - 18 protocol microbenches: 9.39 s -> 6.80 s (-27.6% CPU)
#   - Bit-exact sim_probe CSV parity across all scenarios
#   - Smaller release binaries (-3.2% sim_probe, -10.6% protocol tests)
#
# Usage:
#   scripts/build_pgo_release.sh                 # Build PGO-optimized sim_probe + default package
#   scripts/build_pgo_release.sh -p audioshare-desktop
#   PGO_DIR=/tmp/as-pgo scripts/build_pgo_release.sh --bin audioshare-ultra
#
# Environment variables:
#   CARGO_TARGET_DIR   Cargo target directory (default: ./target)
#   PGO_DIR            Directory for raw/merged profile data (default: mktemp -d)
#   PGO_KEEP_DATA      If set to 1, preserve PGO_DIR after completion
#   PGO_SCENARIOS      Space-separated sim_probe --scenario presets for training
#   PGO_EXTRA_FLAGS    Additional RUSTFLAGS appended to both stages
#   LLVM_PROFDATA      Explicit path to llvm-profdata binary
#
# This script never modifies git state.

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "${SCRIPT_DIR}/.." && pwd)"

CARGO_ARGS=("$@")
if [[ ${#CARGO_ARGS[@]} -eq 0 ]]; then
  CARGO_ARGS=(-p audioshare-sim-tests --bin sim_probe)
fi

DEFAULT_SCENARIOS=(
  wifi_harsh
  wifi_clean_high_melody
  wifi_bt_a2dp_44k1_coex
  wifi_loss_30pct
  smart_auto_marginal_pingpong
)
if [[ -n "${PGO_SCENARIOS:-}" ]]; then
  read -r -a TRAINING_SCENARIOS <<< "${PGO_SCENARIOS}"
else
  TRAINING_SCENARIOS=("${DEFAULT_SCENARIOS[@]}")
fi

TARGET_DIR="${CARGO_TARGET_DIR:-${REPO_ROOT}/target}"
export CARGO_TARGET_DIR="${TARGET_DIR}"

find_llvm_profdata() {
  if [[ -n "${LLVM_PROFDATA:-}" ]]; then
    if [[ -x "${LLVM_PROFDATA}" ]]; then
      printf '%s\n' "${LLVM_PROFDATA}"
      return 0
    fi
    echo "error: LLVM_PROFDATA='${LLVM_PROFDATA}' is not executable" >&2
    return 1
  fi

  if command -v llvm-profdata >/dev/null 2>&1; then
    command -v llvm-profdata
    return 0
  fi

  if command -v rustc >/dev/null 2>&1; then
    local sysroot host candidate
    sysroot="$(rustc --print sysroot)"
    host="$(rustc -vV | sed -n 's/^host: //p')"
    candidate="${sysroot}/lib/rustlib/${host}/bin/llvm-profdata"
    if [[ -x "${candidate}" ]]; then
      printf '%s\n' "${candidate}"
      return 0
    fi
  fi

  return 1
}

if ! command -v cargo >/dev/null 2>&1 || ! command -v rustc >/dev/null 2>&1; then
  echo "error: cargo and rustc must be installed and on PATH" >&2
  exit 1
fi

if ! PROFDATA_BIN="$(find_llvm_profdata)"; then
  cat >&2 <<'EOF'
error: llvm-profdata was not found on PATH or in the active rustc sysroot.
Install it with:
  rustup component add llvm-tools-preview
or set LLVM_PROFDATA=/path/to/llvm-profdata and re-run.
EOF
  exit 1
fi

if [[ -n "${PGO_DIR:-}" ]]; then
  WORK_PGO_DIR="${PGO_DIR}"
  mkdir -p "${WORK_PGO_DIR}"
  CREATED_TEMP_DIR=0
else
  WORK_PGO_DIR="$(mktemp -d "${TMPDIR:-/tmp}/audioshare-pgo.XXXXXX")"
  CREATED_TEMP_DIR=1
fi

RAW_DIR="${WORK_PGO_DIR}/raw"
MERGED_PROFDATA="${WORK_PGO_DIR}/merged.profdata"
mkdir -p "${RAW_DIR}"

cleanup() {
  if [[ "${CREATED_TEMP_DIR}" -eq 1 && "${PGO_KEEP_DATA:-0}" != "1" ]]; then
    rm -rf "${WORK_PGO_DIR}"
  fi
}
trap cleanup EXIT

encode_rustflags() {
  local sep=$'\x1f'
  local out=""
  local flag
  for flag in "$@"; do
    [[ -z "$flag" ]] && continue
    if [[ -z "$out" ]]; then
      out="$flag"
    else
      out="${out}${sep}${flag}"
    fi
  done
  printf '%s' "$out"
}

BASE_FLAG_ARRAY=()
if [[ -n "${CARGO_ENCODED_RUSTFLAGS:-}" ]]; then
  IFS=$'\x1f' read -r -a BASE_FLAG_ARRAY <<< "${CARGO_ENCODED_RUSTFLAGS}"
elif [[ -n "${RUSTFLAGS:-}" ]]; then
  read -r -a BASE_FLAG_ARRAY <<< "${RUSTFLAGS}"
fi
if [[ -n "${PGO_EXTRA_FLAGS:-}" ]]; then
  read -r -a EXTRA_FLAG_ARRAY <<< "${PGO_EXTRA_FLAGS}"
  BASE_FLAG_ARRAY+=("${EXTRA_FLAG_ARRAY[@]}")
fi

echo "==> Using llvm-profdata: ${PROFDATA_BIN}"
echo "==> PGO workspace:       ${WORK_PGO_DIR}"
echo "==> Cargo target dir:    ${CARGO_TARGET_DIR}"

# ---------------------------------------------------------------------------
# Stage 1: Instrumented release build (-Cprofile-generate)
# ---------------------------------------------------------------------------
echo "==> Stage 1/3: Building instrumented sim_probe (-Cprofile-generate)"
rm -f "${RAW_DIR}"/*.profraw
STAGE1_FLAGS="$(encode_rustflags ${BASE_FLAG_ARRAY[@]+"${BASE_FLAG_ARRAY[@]}"} "-Cprofile-generate=${RAW_DIR}")"
CARGO_ENCODED_RUSTFLAGS="${STAGE1_FLAGS}" \
  cargo build --release --manifest-path "${REPO_ROOT}/Cargo.toml" \
    -p audioshare-sim-tests --bin sim_probe

SIM_PROBE_BIN="${CARGO_TARGET_DIR}/release/sim_probe"
if [[ ! -x "${SIM_PROBE_BIN}" ]]; then
  echo "error: expected instrumented binary at ${SIM_PROBE_BIN}" >&2
  exit 1
fi

# ---------------------------------------------------------------------------
# Stage 2: Train on representative sim_probe scenarios & merge profile data
# ---------------------------------------------------------------------------
echo "==> Stage 2/3: Collecting profiles across ${#TRAINING_SCENARIOS[@]} sim_probe scenarios"
for scenario in "${TRAINING_SCENARIOS[@]}"; do
  echo "    - training scenario: ${scenario}"
  LLVM_PROFILE_FILE="${RAW_DIR}/sim_probe_${scenario}_%p.profraw" \
    "${SIM_PROBE_BIN}" --scenario "${scenario}" >/dev/null
done

shopt -s nullglob
PROFRAW_FILES=("${RAW_DIR}"/*.profraw)
shopt -u nullglob
if [[ ${#PROFRAW_FILES[@]} -eq 0 ]]; then
  echo "error: no .profraw files were generated in ${RAW_DIR}" >&2
  exit 1
fi

echo "==> Merging ${#PROFRAW_FILES[@]} raw profiles into ${MERGED_PROFDATA}"
"${PROFDATA_BIN}" merge -o "${MERGED_PROFDATA}" "${PROFRAW_FILES[@]}"

# ---------------------------------------------------------------------------
# Stage 3: Final PGO-optimized release build (-Cprofile-use)
# ---------------------------------------------------------------------------
echo "==> Stage 3/3: Building PGO-optimized release target(s): cargo build --release ${CARGO_ARGS[*]}"
STAGE3_FLAGS="$(encode_rustflags ${BASE_FLAG_ARRAY[@]+"${BASE_FLAG_ARRAY[@]}"} "-Cprofile-use=${MERGED_PROFDATA}" "-Cllvm-args=-pgo-warn-missing-function")"
CARGO_ENCODED_RUSTFLAGS="${STAGE3_FLAGS}" \
  cargo build --release --manifest-path "${REPO_ROOT}/Cargo.toml" "${CARGO_ARGS[@]}"

echo "==> PGO release build complete."
