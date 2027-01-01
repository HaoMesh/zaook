#!/usr/bin/env bash
# zaook 发布包构建脚本（在开发机 / WSL 上运行，无需 root）
# 用法: scripts/build-release.sh [--skip-frontend] [--portable] [--help]
set -euo pipefail

readonly LOG_PREFIX="[zaook-build]"

SKIP_FRONTEND=0
PORTABLE=0

log()  { printf '%s %s\n' "$LOG_PREFIX" "$*"; }
warn() { printf '%s [警告] %s\n' "$LOG_PREFIX" "$*" >&2; }
err()  { printf '%s [错误] %s\n' "$LOG_PREFIX" "$*" >&2; }
die()  { err "$*"; exit 1; }

usage() {
  cat <<'EOF'
用法: scripts/build-release.sh [选项]

构建 zaook 发布包：构建前端（wasm）与后端（Rust），并打包为 tar.gz 及 sha256 校验文件。

选项:
  --skip-frontend   跳过前端构建，直接使用已有的 crates/zaook-server/dist/index.html
  --portable        使用 Docker 镜像 zaook-builder:debian12 在 Debian 12 基线环境编译后端（glibc ≥ 2.36 可运行）
  -h, --help        显示本帮助信息并退出

依赖工具:
  cargo                        Rust 构建工具链
  nsh (0.12.0)                 前端打包工具（未使用 --skip-frontend 时必需）
  wasm-bindgen (0.2.131)       wasm 绑定生成工具（未使用 --skip-frontend 时必需）

产物位置:
  dist-release/zaook-<版本>-linux-<架构>/
  dist-release/zaook-<版本>-linux-<架构>.tar.gz
  dist-release/zaook-<版本>-linux-<架构>.tar.gz.sha256
EOF
}

# ---------- 参数解析 ----------
while [[ $# -gt 0 ]]; do
  case "$1" in
    --skip-frontend)
      SKIP_FRONTEND=1
      ;;
    --portable)
      PORTABLE=1
      ;;
    -h|--help)
      usage
      exit 0
      ;;
    *)
      err "未知参数: $1"
      usage >&2
      exit 1
      ;;
  esac
  shift
done

# ---------- 切换到项目根目录 ----------
ROOT_DIR="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT_DIR"
log "项目根目录: ${ROOT_DIR}"

# ---------- 工具函数 ----------
require_tool() {
  local cmd="$1"
  local hint="$2"

  if ! command -v "$cmd" >/dev/null 2>&1; then
    err "未找到必需工具: ${cmd}"
    printf '%s 安装提示: %s\n' "$LOG_PREFIX" "$hint" >&2
    exit 1
  fi

  local ver=""
  if ! ver="$("$cmd" --version 2>&1 | head -n 1)"; then
    err "工具 ${cmd} 无法正常运行（${cmd} --version 执行失败）"
    printf '%s 安装提示: %s\n' "$LOG_PREFIX" "$hint" >&2
    exit 1
  fi
  if [[ -z "$ver" ]]; then
    ver="(版本未知)"
  fi

  log "工具就绪: ${cmd} -> ${ver}"
}

# ---------- 前置工具检查 ----------
require_tool "cargo" "请先安装 Rust 工具链，推荐使用 rustup：curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh"

if (( SKIP_FRONTEND == 0 )); then
  require_tool "nsh" "请参考 README 安装 nsh 0.12.0，例如：cargo install nsh --version 0.12.0 --locked"
  require_tool "wasm-bindgen" "请参考 README 安装 wasm-bindgen-cli 0.2.131，例如：cargo install wasm-bindgen-cli --version 0.2.131 --locked"
else
  log "已指定 --skip-frontend，跳过 nsh / wasm-bindgen 检查"
  if [[ ! -f "crates/zaook-server/dist/index.html" ]]; then
    die "缺少前端产物 crates/zaook-server/dist/index.html，请先构建前端，或去掉 --skip-frontend 参数后重新运行本脚本"
  fi
  log "前端产物检查通过: crates/zaook-server/dist/index.html"
fi

# ---------- 版本号解析 ----------
if [[ ! -f "Cargo.toml" ]]; then
  die "未找到 Cargo.toml，请确认在 zaook 项目根目录中运行本脚本"
fi

VERSION="$(awk -F'"' '/^version = /{print $2; exit}' Cargo.toml)"
if [[ -z "$VERSION" ]]; then
  die "无法从 Cargo.toml 解析版本号（未找到 version = \"...\" 行）"
fi
log "版本号: ${VERSION}"

# ---------- 架构检查 ----------
ARCH="$(uname -m)"
case "$ARCH" in
  x86_64|aarch64)
    log "目标架构: ${ARCH}"
    ;;
  *)
    die "不支持的架构: ${ARCH}，仅支持 x86_64 与 aarch64"
    ;;
esac

# ---------- 构建 ----------
export CARGO_FORK_AUTO_UPDATE=0

if (( SKIP_FRONTEND == 0 )); then
  if [[ ! -f "crates/zaook-web/Cargo.toml" ]]; then
    die "未找到前端工程 crates/zaook-web/Cargo.toml，无法构建前端"
  fi

  log "开始构建前端: nsh package crates/zaook-web --target web"
  if ! nsh package crates/zaook-web --target web; then
    die "前端构建失败（nsh package crates/zaook-web --target web）"
  fi

  log "清空 crates/zaook-server/dist/（保留 .gitkeep）"
  mkdir -p crates/zaook-server/dist
  find crates/zaook-server/dist -mindepth 1 ! -name '.gitkeep' -delete

  if [[ ! -d ".nsh/out/zaook" ]]; then
    die "前端产物目录不存在: .nsh/out/zaook，前端构建可能未成功"
  fi

  if [[ -z "$(find .nsh/out/zaook -mindepth 1 -maxdepth 1 -print -quit)" ]]; then
    die "前端产物目录为空: .nsh/out/zaook，前端构建可能未成功"
  fi

  log "拷贝前端产物: .nsh/out/zaook/* -> crates/zaook-server/dist/"
  cp -R .nsh/out/zaook/. crates/zaook-server/dist/

  log "删除 crates/zaook-server/dist/ 中的 .br 与 .gz 预压缩文件"
  find crates/zaook-server/dist -type f \( -name '*.br' -o -name '*.gz' \) -delete

  log "前端构建完成"
else
  log "已指定 --skip-frontend，跳过前端构建"
fi

SERVER_BIN="target/release/zaook-server"
if (( PORTABLE == 1 )); then
  require_tool "docker" "请安装 Docker 以使用 --portable 构建模式"
  PORTABLE_IMAGE="${ZAOOK_BUILD_IMAGE:-zaook-builder:debian12}"
  if ! docker image inspect "$PORTABLE_IMAGE" >/dev/null 2>&1; then
    [[ -z "${ZAOOK_BUILD_IMAGE:-}" ]] || die "指定的构建镜像不存在：${PORTABLE_IMAGE}"
    docker build -t "$PORTABLE_IMAGE" - <<'DOCKERFILE'
FROM debian:12
RUN apt-get update && apt-get install -y --no-install-recommends gcc libc6-dev binutils && rm -rf /var/lib/apt/lists/*
DOCKERFILE
  fi
  log "开始在 ${PORTABLE_IMAGE} 中编译后端（Debian 12 基线）"
  # Pre-fetch on the host. Never reuse host-linked objects for portable artifacts.
  cargo fetch --locked --target "$(rustc --print host-tuple)"
  # huacnlee/cargo ignores --target-dir. A nested bind keeps both Cargo variants isolated.
  mkdir -p "$ROOT_DIR/target/portable"
  docker run --rm --network=none --user "$(id -u):$(id -g)" \
    -e HOME=/tmp -e CARGO_HOME=/cargo -e RUSTUP_HOME=/toolchains -e CARGO_FORK_AUTO_UPDATE=0 \
    -e CARGO_BUILD_JOBS="${CARGO_BUILD_JOBS:-$(nproc)}" \
    -v "$ROOT_DIR":/src:ro -v "$ROOT_DIR/target/portable":/src/target \
    -v "${CARGO_HOME:-$HOME/.cargo}":/cargo -v "${RUSTUP_HOME:-$HOME/.rustup}":/toolchains:ro \
    -w /src "$PORTABLE_IMAGE" \
    bash -ec 'export PATH=/cargo/bin:$PATH; test "$(getconf GNU_LIBC_VERSION)" = "glibc 2.36"; cargo build --offline --release --locked -p zaook-server'
  SERVER_BIN="target/portable/release/zaook-server"
else
  log "开始编译后端: cargo build --release --locked -p zaook-server"
  cargo build --release --locked -p zaook-server
fi
log "后端编译完成"

# ---------- 打包 ----------
PKG_NAME="zaook-${VERSION}-linux-${ARCH}"
RELEASE_DIR="dist-release"
STAGE_DIR="${RELEASE_DIR}/${PKG_NAME}"
TARBALL="${RELEASE_DIR}/${PKG_NAME}.tar.gz"
SHA_FILE="${TARBALL}.sha256"

# 打包前校验必需文件
REQUIRED_FILES=(
  "$SERVER_BIN"
  "packaging/zaook.service"
  "packaging/config.example.toml"
  "README.md"
  "scripts/install.sh"
  "scripts/upgrade.sh"
  "scripts/uninstall.sh"
)

missing=0
for f in "${REQUIRED_FILES[@]}"; do
  if [[ ! -f "$f" ]]; then
    err "缺少必需文件: ${f}"
    missing=1
  fi
done
if (( missing != 0 )); then
  die "打包前检查失败：请补齐上述缺失文件后重新运行本脚本"
fi
log "打包前文件检查通过（共 ${#REQUIRED_FILES[@]} 个文件）"

# 清理同名旧目录与旧压缩包
if [[ -e "$STAGE_DIR" ]]; then
  log "将删除已存在的旧发布目录: ${STAGE_DIR}"
  rm -rf -- "${STAGE_DIR}"
fi
if [[ -e "$TARBALL" ]]; then
  log "将删除已存在的旧压缩包: ${TARBALL}"
  rm -f -- "${TARBALL}"
fi
if [[ -e "$SHA_FILE" ]]; then
  log "将删除已存在的旧校验文件: ${SHA_FILE}"
  rm -f -- "${SHA_FILE}"
fi

log "创建发布目录: ${STAGE_DIR}"
mkdir -p "${STAGE_DIR}"

log "复制发布文件到 ${STAGE_DIR}"
install -m 0755 "$SERVER_BIN"                      "${STAGE_DIR}/zaook-server"
install -m 0644 "packaging/zaook.service"          "${STAGE_DIR}/zaook.service"
install -m 0644 "packaging/config.example.toml"    "${STAGE_DIR}/config.example.toml"
install -m 0644 "README.md"                        "${STAGE_DIR}/README.md"
install -m 0755 "scripts/install.sh"               "${STAGE_DIR}/install.sh"
install -m 0755 "scripts/upgrade.sh"               "${STAGE_DIR}/upgrade.sh"
install -m 0755 "scripts/uninstall.sh"             "${STAGE_DIR}/uninstall.sh"

log "生成二进制校验文件: ${STAGE_DIR}/SHA256SUMS"
( cd "${STAGE_DIR}" && sha256sum zaook-server > SHA256SUMS )

log "生成压缩包: ${TARBALL}"
tar -czf "${TARBALL}" -C "${RELEASE_DIR}" "${PKG_NAME}"

log "生成压缩包校验文件: ${SHA_FILE}"
( cd "${RELEASE_DIR}" && sha256sum "${PKG_NAME}.tar.gz" > "${PKG_NAME}.tar.gz.sha256" )

TARBALL_SIZE="$(du -h "${TARBALL}" | cut -f1)"
SHA_CONTENT="$(cat "${SHA_FILE}")"

log "构建完成，产物如下："
printf '  - 发布目录:   %s\n' "${STAGE_DIR}"
printf '  - 压缩包:     %s （大小: %s）\n' "${TARBALL}" "${TARBALL_SIZE}"
printf '  - 校验文件:   %s\n' "${SHA_FILE}"
printf '  - 校验内容:   %s\n' "${SHA_CONTENT}"
