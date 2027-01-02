#!/usr/bin/env bash
# 同步 WSL 主仓库源码到 Windows 侧镜像目录（严格单向：WSL -> Windows）。
# 主仓库只在 WSL（git repo，/root/zaook）；Windows 侧（/mnt/e/ROOT/zaook）
# 只是镜像/参考目录，禁止用旧快照反向覆盖 WSL 仓库，且绝不删除 Windows 侧参考文档与 .workbuddy/。
#
# 用法（WSL 内）：bash /root/zaook/scripts/wsl-sync.sh [--dry-run|-n] [SRC] [DST]
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
DRY_RUN=0
POSITIONAL=()

usage() {
  cat <<'EOF'
Usage: wsl-sync.sh [--dry-run|-n] [SRC] [DST]

Options:
  -n, --dry-run   仅演练输出拟同步变更，不实际写入或删除文件
  -h, --help      显示帮助并退出

Defaults:
  SRC  脚本所在仓库根目录（必须为 WSL 内真实的 zaook git 仓库）
  DST  /mnt/e/ROOT/zaook（不得包含 .git，不得与 SRC 重叠）
EOF
}

while [ "$#" -gt 0 ]; do
  case "$1" in
    -n|--dry-run)
      DRY_RUN=1
      shift
      ;;
    -h|--help)
      usage
      exit 0
      ;;
    --)
      shift
      while [ "$#" -gt 0 ]; do
        POSITIONAL+=("$1")
        shift
      done
      ;;
    -*)
      echo "wsl-sync: unknown option: $1" >&2
      usage >&2
      exit 2
      ;;
    *)
      POSITIONAL+=("$1")
      shift
      ;;
  esac
done

if [ "${#POSITIONAL[@]}" -gt 2 ]; then
  echo "wsl-sync: too many arguments (expected at most SRC and DST)" >&2
  usage >&2
  exit 2
fi

if ! command -v rsync >/dev/null 2>&1; then
  echo "wsl-sync: rsync is required but not installed" >&2
  exit 1
fi

SRC="${POSITIONAL[0]:-$(cd "$SCRIPT_DIR/.." && pwd)}"
DST="${POSITIONAL[1]:-/mnt/e/ROOT/zaook}"

case "$SRC" in
  /mnt/*)
    echo "wsl-sync: refusing to sync from Windows path $SRC (WSL repo is the source)" >&2
    exit 1
    ;;
esac

if [ ! -d "$SRC" ]; then
  echo "wsl-sync: SRC directory does not exist: $SRC" >&2
  exit 1
fi

SRC_REAL="$(cd "$SRC" && pwd -P)"
case "$SRC_REAL" in
  /mnt/*)
    echo "wsl-sync: refusing to sync from resolved Windows path $SRC_REAL (WSL repo is the source)" >&2
    exit 1
    ;;
esac

if [ ! -d "$SRC_REAL/.git" ] || [ ! -f "$SRC_REAL/Cargo.toml" ] || ! grep -q 'zaook-server' "$SRC_REAL/Cargo.toml"; then
  echo "wsl-sync: SRC must be the real zaook git repo: $SRC_REAL" >&2
  exit 1
fi

# 创建或解析 DST 前先拦截明显危险目标
DST_NORM="${DST%/}"
case "$DST_NORM" in
  ''|/|/root|/root/zaook|/mnt|/mnt/?)
    echo "wsl-sync: refusing unsafe DST path: $DST" >&2
    exit 1
    ;;
esac

if [ "$DRY_RUN" -eq 1 ]; then
  if [ -d "$DST" ]; then
    DST_REAL="$(cd "$DST" && pwd -P)"
  else
    DST_REAL="$(realpath -m "$DST" 2>/dev/null || printf '%s' "$DST_NORM")"
  fi
else
  mkdir -p "$DST"
  DST_REAL="$(cd "$DST" && pwd -P)"
fi

case "$DST_REAL" in
  ''|/|/root|/root/zaook|/mnt|/mnt/?)
    echo "wsl-sync: refusing unsafe resolved DST path: $DST_REAL" >&2
    exit 1
    ;;
esac

if [ "$DST_REAL" = "$SRC_REAL" ]; then
  echo "wsl-sync: SRC and DST are the same directory: $SRC_REAL" >&2
  exit 1
fi

case "$DST_REAL" in
  "$SRC_REAL"/*)
    echo "wsl-sync: refusing DST inside SRC: $DST_REAL" >&2
    exit 1
    ;;
esac

case "$SRC_REAL" in
  "$DST_REAL"/*)
    echo "wsl-sync: refusing DST that is a parent of SRC: $DST_REAL" >&2
    exit 1
    ;;
esac

if [ -e "$DST_REAL/.git" ] || [ -L "$DST_REAL/.git" ]; then
  echo "wsl-sync: refusing to overwrite a git repository at DST: $DST_REAL" >&2
  exit 1
fi

# DrvFS（/mnt/e）不支持 Linux 属主/权限语义且存在时间戳粒度差异，
# 使用 -rlt + --no-perms/owner/group + --modify-window=2 + --omit-dir-times 确保幂等。
# 严禁传 --delete-excluded；显式使用 Protect 规则保护 Windows 侧参考文档与 .workbuddy/。
RSYNC_ARGS=(
  -rlt
  --no-perms
  --no-owner
  --no-group
  --modify-window=2
  --omit-dir-times
  --delete
)

if [ "$DRY_RUN" -eq 1 ]; then
  RSYNC_ARGS+=(--dry-run --itemize-changes)
fi

RSYNC_ARGS+=(
  --filter='P /.workbuddy/'
  --filter='P /zaook-*.md'
  --filter='P /dev-*.png'
  --exclude='.git'
  --exclude='target/'
  --exclude='.nsh/'
  --exclude='.zaook-dev/'
  --exclude='.workbuddy/'
  --include='/crates/zaook-server/dist/.gitkeep'
  --exclude='/crates/zaook-server/dist/*'
  --exclude='dist-release/'
  --exclude='zaook-*.md'
  --exclude='*.swp'
  --exclude='*.swo'
  --exclude='*~'
  --exclude='*.tmp'
  --exclude='*.bak'
  --exclude='*.orig'
  --exclude='*.log'
  --exclude='.DS_Store'
  --exclude='Thumbs.db'
  --exclude='.idea/'
  --exclude='.vscode/'
  --exclude='__pycache__/'
  --exclude='*.pyc'
  --exclude='.pytest_cache/'
)

rsync "${RSYNC_ARGS[@]}" "$SRC_REAL"/ "$DST_REAL"/

if [ "$DRY_RUN" -eq 1 ]; then
  echo "dry-run $SRC_REAL -> $DST_REAL"
else
  echo "synced $SRC_REAL -> $DST_REAL"
fi
