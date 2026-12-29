#!/usr/bin/env bash
# zaook 统一校验门禁：格式、前后端单测、wasm 编译与两端 clippy。
# 用法（WSL 内）：bash /root/zaook/scripts/check.sh
# 从 Windows 调（避免 $PATH 被外层展开）：
#   wsl -u root -- bash /root/zaook/scripts/check.sh
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT"
export PATH="$HOME/.cargo/bin:$HOME/.local/bin:$PATH"
export LANG="${LANG:-C.UTF-8}"

echo "[check] cargo fmt --all -- --check"
cargo fmt --all -- --check

echo "[check] cargo test --locked -p zaook-web --lib"
cargo test --locked -p zaook-web --lib

echo "[check] cargo test --locked -p zaook-server --lib"
cargo test --locked -p zaook-server --lib

echo "[check] cargo check --locked -p zaook-web --lib --target wasm32-unknown-unknown"
cargo check --locked -p zaook-web --lib --target wasm32-unknown-unknown

echo "[check] cargo clippy --locked -p zaook-web --lib --target wasm32-unknown-unknown -- -D warnings"
cargo clippy --locked -p zaook-web --lib --target wasm32-unknown-unknown -- -D warnings

echo "[check] cargo clippy --locked -p zaook-server --all-targets -- -D warnings"
cargo clippy --locked -p zaook-server --all-targets -- -D warnings

echo "[check] all passed"
