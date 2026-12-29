#!/usr/bin/env bash
# zaook 统一校验门禁：格式、前后端单测、wasm 编译与两端 clippy。
# 全部 6 项门禁均保持严格等价，不削弱任何检查；默认复用现有 target/ 以避免不必要全量重建。
#
# 用法（WSL 内）：bash /root/zaook/scripts/check.sh
# 从 Windows 调用（避免 $PATH 被外层展开）：
#   wsl -u root -- bash /root/zaook/scripts/check.sh
#
# 退出码说明：
#   0   全部 6 项门禁通过
#   2   环境前置检查失败（未找到 cargo）
#   11  [1/6] fmt 失败
#   12  [2/6] test-web 失败
#   13  [3/6] test-server 失败
#   14  [4/6] check-web-wasm 失败
#   15  [5/6] clippy-web-wasm 失败
#   16  [6/6] clippy-server 失败
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT"
export PATH="$HOME/.cargo/bin:$HOME/.local/bin:$PATH"
export LANG="${LANG:-C.UTF-8}"
export CARGO_FORK_AUTO_UPDATE="${CARGO_FORK_AUTO_UPDATE:-0}"

if ! command -v cargo >/dev/null 2>&1; then
  echo "[check] ERROR: cargo not found in PATH ($PATH)" >&2
  exit 2
fi

TOTAL_STAGES=6
TOTAL_START="$SECONDS"

run_stage() {
  local idx="$1"
  local total="$2"
  local name="$3"
  local stage_exit="$4"
  shift 4
  if [ "${1:-}" = "--" ]; then
    shift
  fi

  local stage_start="$SECONDS"
  echo "[check ${idx}/${total} ${name}] $*"

  local rc=0
  if "$@"; then
    local elapsed=$((SECONDS - stage_start))
    echo "[check ${idx}/${total} ${name}] OK (${elapsed}s)"
  else
    rc=$?
    local elapsed=$((SECONDS - stage_start))
    echo "[check ${idx}/${total} ${name}] FAILED (cmd_exit=${rc}, stage_exit=${stage_exit}, elapsed=${elapsed}s): $*" >&2
    exit "$stage_exit"
  fi
}

run_stage 1 "$TOTAL_STAGES" "fmt" 11 -- \
  cargo fmt --all -- --check

run_stage 2 "$TOTAL_STAGES" "test-web" 12 -- \
  cargo test --locked -p zaook-web --lib

run_stage 3 "$TOTAL_STAGES" "test-server" 13 -- \
  cargo test --locked -p zaook-server --lib

# wasm check 与 wasm clippy 连续执行，复用同一份 wasm32 依赖缓存。
run_stage 4 "$TOTAL_STAGES" "check-web-wasm" 14 -- \
  cargo check --locked -p zaook-web --lib --target wasm32-unknown-unknown

run_stage 5 "$TOTAL_STAGES" "clippy-web-wasm" 15 -- \
  cargo clippy --locked -p zaook-web --lib --target wasm32-unknown-unknown -- -D warnings

run_stage 6 "$TOTAL_STAGES" "clippy-server" 16 -- \
  cargo clippy --locked -p zaook-server --all-targets -- -D warnings

TOTAL_ELAPSED=$((SECONDS - TOTAL_START))
echo "[check] all ${TOTAL_STAGES} gates passed (${TOTAL_ELAPSED}s)"
