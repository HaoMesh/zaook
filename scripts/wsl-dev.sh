#!/usr/bin/env bash
# 在 WSL（Ubuntu）内启动 zaook Linux 开发环境：
#   1. 同步 Windows 工作区源码到 ~/zaook
#   2. 后端 zaook-server 监听 0.0.0.0:8080（数据目录 ~/zaook/.zaook-dev，Linux 数据）
#   3. NSH Web 热更新监听 0.0.0.0:8790
#
# 用法（WSL 内）：bash /mnt/e/ROOT/zaook/scripts/wsl-dev.sh
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
SRC="$(cd "$SCRIPT_DIR/.." && pwd)"
DST="${ZAOOK_WSL_DIR:-$HOME/zaook}"

bash "$SCRIPT_DIR/wsl-sync.sh" "$SRC" "$DST"

export PATH="$HOME/.cargo/bin:$HOME/.local/bin:$PATH"
export CARGO_FORK_AUTO_UPDATE=0
cd "$DST"

mkdir -p "$DST/.zaook-dev"
mkdir -p "$DST/crates/zaook-server/dist"

# 首次启动或 dist 为空时，先打包一次前端供 rust-embed 内嵌（cargo 编译要求 dist 非空）
if [ ! -f "$DST/crates/zaook-server/dist/index.html" ]; then
  echo "[wsl-dev] packaging web assets for rust-embed..."
  nsh package "$DST/crates/zaook-web" --target web
  cp -r "$DST/.nsh/out/zaook"/* "$DST/crates/zaook-server/dist/"
  find "$DST/crates/zaook-server/dist" -type f \( -name '*.br' -o -name '*.gz' \) -delete
fi

# 后端：debug 构建，默认读取/生成 $DST/.zaook-dev
cargo run -p zaook-server -- --host 0.0.0.0 --port 8080 --data-dir "$DST/.zaook-dev" &
BACK=$!
trap 'kill "$BACK" 2>/dev/null || true' EXIT

# 前端：NSH 开发服务器 + 自动重载（修改 crates/zaook-web 下 Rust 代码自动重建）
nsh run --target web --port 8790 --auto-reload "$DST/crates/zaook-web"
