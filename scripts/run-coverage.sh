#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
COV_DIR="${ROOT_DIR}/target/coverage"
MIN_LINES="${1:-85}"

SYSROOT="$(rustc --print sysroot)"
HOST="$(rustc -vV | awk '/^host:/ {print $2}')"
LLVM_BIN="${SYSROOT}/lib/rustlib/${HOST}/bin"

if [[ ! -x "${LLVM_BIN}/llvm-cov" || ! -x "${LLVM_BIN}/llvm-profdata" ]]; then
    echo "error: rustup llvm-tools component not found at ${LLVM_BIN}" >&2
    echo "install with: rustup component add llvm-tools" >&2
    exit 1
fi

rm -rf "${COV_DIR}/profraw" "${COV_DIR}/bdm.profdata"
rm -f "${COV_DIR}/target/debug/deps/"bdm_core-* \
      "${COV_DIR}/target/debug/deps/"bdm_greeter-* \
      "${COV_DIR}/target/debug/deps/"bdmd-*
mkdir -p "${COV_DIR}/profraw"

TEST_CMD=(cargo test --workspace -- --test-threads=1)
if [[ -z "${WAYLAND_DISPLAY:-}" && -z "${DISPLAY:-}" ]] && command -v xvfb-run >/dev/null 2>&1; then
    TEST_CMD=(xvfb-run -a "${TEST_CMD[@]}")
fi

CARGO_TARGET_DIR="${COV_DIR}/target" \
RUSTFLAGS="-C instrument-coverage" \
LLVM_PROFILE_FILE="${COV_DIR}/profraw/bdm-%p-%m.profraw" \
    "${TEST_CMD[@]}"

"${LLVM_BIN}/llvm-profdata" merge -sparse "${COV_DIR}"/profraw/*.profraw -o "${COV_DIR}/bdm.profdata"

OBJECTS=()
while IFS= read -r bin; do
    OBJECTS+=(-object "${bin}")
done < <(find "${COV_DIR}/target/debug/deps" -maxdepth 1 -type f -executable \
    \( -name 'bdm_core-*' -o -name 'bdm_greeter-*' -o -name 'bdmd-*' \) ! -name '*.so')

REPORT="$("${LLVM_BIN}/llvm-cov" report \
    --ignore-filename-regex='/.cargo/|/rustc/|/.rustup/' \
    --instr-profile="${COV_DIR}/bdm.profdata" \
    "${OBJECTS[@]}")"

echo "${REPORT}"

TOTAL_LINE_COV="$(echo "${REPORT}" | awk '/^TOTAL/ { gsub(/%/, "", $10); print $10 }')"
echo ""
echo "Total line coverage: ${TOTAL_LINE_COV}% (minimum required: ${MIN_LINES}%)"

awk -v got="${TOTAL_LINE_COV}" -v min="${MIN_LINES}" 'BEGIN { exit (got + 0 >= min + 0 ? 0 : 1) }'
