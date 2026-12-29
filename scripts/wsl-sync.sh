#!/usr/bin/env bash
# 同步 WSL 主仓库源码到 Windows 侧镜像目录（单向：WSL -> Windows）。
# 主仓库只在 WSL（git repo，/root/zaook）；Windows 侧（/mnt/e/ROOT/zaook）
# 只是镜像/参考目录，禁止用旧快照反向覆盖 WSL 仓库。
#
# 用法（WSL 内）：bash /root/zaook/scripts/wsl-sync.sh [SRC] [DST]
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
SRC="${1:-$(cd "$SCRIPT_DIR/.." && pwd)}"
DST="${2:-/mnt/e/ROOT/zaook}"

if [ ! -d "$SRC/.git" ] || [ ! -f "$SRC/Cargo.toml" ]; then
  echo "wsl-sync: SRC must be the zaook git repo: $SRC" >&2
  exit 1
fi
case "$SRC" in
  /mnt/*)
    echo "wsl-sync: refusing to sync from Windows path $SRC (WSL repo is the source)" >&2
    exit 1
    ;;
esac

mkdir -p "$DST"
SRC_REAL="$(cd "$SRC" && pwd -P)"
DST_REAL="$(cd "$DST" && pwd -P)"
if [ "$SRC_REAL" = "$DST_REAL" ]; then
  echo "wsl-sync: SRC and DST are the same directory: $SRC" >&2
  exit 1
fi

rsync -a --delete \
  --exclude 'target/' \
  --exclude '.nsh/' \
  --exclude '.zaook-dev/' \
  --exclude '.git/' \
  --exclude '.workbuddy/' \
  --exclude 'dist/' \
  --exclude 'zaook-*.md' \
  "$SRC"/ "$DST"/

echo "synced $SRC -> $DST"
