#!/usr/bin/env bash
# 在 WSL 内把 Windows 工作区源码同步到 WSL 的 Linux 文件系统（ext4），
# 排除编译产物与本地数据，避免 9p 文件系统上编译缓慢。
#
# 用法（WSL 内）：bash /mnt/e/ROOT/zaook/scripts/wsl-sync.sh
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
SRC="${1:-$(cd "$SCRIPT_DIR/.." && pwd)}"
DST="${2:-${ZAOOK_WSL_DIR:-$HOME/zaook}}"

mkdir -p "$DST"
rsync -a --delete \
  --exclude 'target/' \
  --exclude '.nsh/' \
  --exclude '.zaook-dev/' \
  --exclude 'dist/' \
  --exclude '.git/' \
  --exclude '.workbuddy/' \
  "$SRC"/ "$DST"/

echo "synced $SRC -> $DST"
