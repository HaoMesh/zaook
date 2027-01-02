#!/usr/bin/env bash
set -euo pipefail

PREFIX_DEFAULT="/usr/local"
CONFIG_DIR="/etc/zaook"
CONFIG_FILE="/etc/zaook/config.toml"
DATA_DIR="/var/lib/zaook"
BACKUP_DIR_BASE="/var/lib/zaook/backups"
LOG_DIR="/var/log/zaook"
UNIT_DIR="/etc/systemd/system"
UNIT_FILE="/etc/systemd/system/zaook.service"

log() {
  printf '[zaook-install] %s\n' "$*"
}

warn() {
  printf '[zaook-install] 警告：%s\n' "$*" >&2
}

die() {
  printf '[zaook-install] 错误：%s\n' "$*" >&2
  exit 1
}

write_install_env() {
  local env_file="${CONFIG_DIR}/install.env"
  local tmp_file
  tmp_file="$(mktemp "${CONFIG_DIR}/.install.env.XXXXXX")" || die "创建安装信息临时文件失败"
  if ! {
    printf 'ZAOOK_PREFIX=%q\n' "$PREFIX"
    printf 'ZAOOK_BIN_PATH=%q\n' "$BIN_PATH"
    printf 'ZAOOK_CONFIG_FILE=%q\n' "$CONFIG_FILE"
    printf 'ZAOOK_UNIT_FILE=%q\n' "$UNIT_FILE"
  } > "$tmp_file"; then
    rm -f -- "$tmp_file"
    die "写入安装信息失败：${env_file}"
  fi
  if ! mv -f -- "$tmp_file" "$env_file"; then
    rm -f -- "$tmp_file"
    die "保存安装信息失败：${env_file}"
  fi
  log "已写入安装信息：$env_file"
}

usage() {
  cat <<'EOF'
用法: scripts/install.sh [选项]

选项:
  --version vX.Y.Z   指定要安装的版本（支持 v0.8.0 或 0.8.0）
  --package PATH     使用本地 .tar.gz 安装包
  --prefix PATH      二进制安装前缀（默认 /usr/local）
  --no-start         安装后不启动服务
  --force            兼容选项；不会覆盖现有配置
  -h, --help         显示此帮助信息
EOF
}

systemd_available() {
  command -v systemctl >/dev/null 2>&1 && [[ -d /run/systemd/system ]]
}

get_port() {
  local cfg="$CONFIG_FILE"
  local port=""

  if [[ -n "${ZAOOK_PORT:-}" ]]; then
    port="${ZAOOK_PORT}"
  elif [[ -r "$cfg" ]]; then
    port="$(awk '
      BEGIN { in_server = 0 }
      /^[[:space:]]*#/ { next }
      /^[[:space:]]*\[server\][[:space:]]*(#.*)?$/ { in_server = 1; next }
      /^[[:space:]]*\[/ { in_server = 0; next }
      in_server && /^[[:space:]]*port[[:space:]]*=[[:space:]]*[0-9]/ {
        line = $0
        sub(/^[[:space:]]*port[[:space:]]*=[[:space:]]*/, "", line)
        sub(/[[:space:]]*#.*$/, "", line)
        gsub(/[[:space:]]/, "", line)
        if (line ~ /^[0-9]+$/) {
          print line
          exit
        }
      }
    ' "$cfg" 2>/dev/null || true)"
  fi

  if [[ ! "$port" =~ ^[0-9]+$ ]] || [[ ${#port} -gt 5 ]] || (( 10#$port < 1 || 10#$port > 65535 )); then
    port="8080"
  fi

  printf '%s\n' "$port"
}

TMP_DIR=""
cleanup() {
  if [[ -n "${TMP_DIR:-}" && -d "${TMP_DIR:-}" ]]; then
    rm -rf -- "$TMP_DIR" 2>/dev/null || true
  fi
}
trap cleanup EXIT

VERSION=""
PACKAGE=""
PREFIX="$PREFIX_DEFAULT"
NO_START=0
FORCE=0

while [[ $# -gt 0 ]]; do
  case "$1" in
    --version)
      [[ $# -ge 2 ]] || die "--version 需要参数"
      [[ -n "$2" ]] || die "--version 参数不能为空"
      VERSION="$2"
      shift 2
      ;;
    --version=*)
      VERSION="${1#*=}"
      [[ -n "$VERSION" ]] || die "--version 参数不能为空"
      shift
      ;;
    --package)
      [[ $# -ge 2 ]] || die "--package 需要参数"
      [[ -n "$2" ]] || die "--package 参数不能为空"
      PACKAGE="$2"
      shift 2
      ;;
    --package=*)
      PACKAGE="${1#*=}"
      [[ -n "$PACKAGE" ]] || die "--package 参数不能为空"
      shift
      ;;
    --prefix)
      [[ $# -ge 2 ]] || die "--prefix 需要参数"
      [[ -n "$2" ]] || die "--prefix 参数不能为空"
      PREFIX="$2"
      shift 2
      ;;
    --prefix=*)
      PREFIX="${1#*=}"
      [[ -n "$PREFIX" ]] || die "--prefix 参数不能为空"
      shift
      ;;
    --no-start)
      NO_START=1
      shift
      ;;
    --force)
      FORCE=1
      shift
      ;;
    -h|--help)
      usage
      exit 0
      ;;
    --)
      shift
      if [[ $# -gt 0 ]]; then
        die "不支持的位置参数：$1"
      fi
      break
      ;;
    *)
      die "未知参数：$1（使用 --help 查看用法）"
      ;;
  esac
done

if [[ ${EUID:-$(id -u)} -ne 0 ]]; then
  die "需要 root 权限运行，请使用 sudo 或 root 用户执行"
fi

ARCH_RAW="$(uname -m)" || die "无法检测系统架构"
case "$ARCH_RAW" in
  x86_64|aarch64)
    ARCH="$ARCH_RAW"
    ;;
  *)
    die "不支持的系统架构：${ARCH_RAW}（仅支持 x86_64 与 aarch64）"
    ;;
esac

if [[ "$PREFIX" != /* ]]; then
  die "--prefix 必须是绝对路径：$PREFIX"
fi
PREFIX="${PREFIX%/}"
[[ -n "$PREFIX" ]] || PREFIX="/"

BIN_DIR="${PREFIX%/}/bin"
BIN_PATH="${BIN_DIR}/zaook-server"

if [[ -n "$PACKAGE" && -n "$VERSION" ]]; then
  warn "同时指定了 --package 与 --version，将使用本地安装包"
fi

TMP_DIR="$(mktemp -d -t zaook-install.XXXXXX)" || die "创建临时目录失败"

if [[ -n "$PACKAGE" ]]; then
  if [[ ! -f "$PACKAGE" ]]; then
    die "本地安装包不存在：$PACKAGE"
  fi

  PKG_DIRNAME="$(dirname "$PACKAGE")"
  PKG_BASENAME="$(basename "$PACKAGE")"
  PKG_ABS_DIR="$(cd "$PKG_DIRNAME" && pwd)" || die "无法解析安装包目录：$PKG_DIRNAME"
  TARBALL="${PKG_ABS_DIR}/${PKG_BASENAME}"
  SHA_LOCAL="${TARBALL}.sha256"

  if [[ -f "$SHA_LOCAL" ]]; then
    log "检测到本地校验文件，准备校验 SHA256：$SHA_LOCAL"
    if ! ( cd "$PKG_ABS_DIR" && sha256sum -c "${PKG_BASENAME}.sha256" >/dev/null 2>&1 ); then
      die "本地安装包 SHA256 校验失败：$TARBALL"
    fi
    log "本地安装包 SHA256 校验通过"
  else
    log "未找到本地 .sha256 校验文件，跳过下载包校验"
  fi
else
  if [[ -n "$VERSION" ]]; then
    if [[ "$VERSION" == v* ]]; then
      TAG="$VERSION"
      VER="${VERSION#v}"
    else
      VER="$VERSION"
      TAG="v${VER}"
    fi
  else
    log "未指定版本，正在查询 GitHub 最新 Release..."
    API_JSON="$(curl -fsSL -H "Accept: application/vnd.github+json" "https://api.github.com/repos/HaoMesh/zaook/releases/latest" 2>/dev/null)" || die "尚无发布版本，可用 --package 指定本地构建包（获取 GitHub Release 信息失败）"
    TAG="$(printf '%s\n' "$API_JSON" | grep -m1 '"tag_name"' | sed -E 's/.*"tag_name"[[:space:]]*:[[:space:]]*"([^"]+)".*/\1/' || true)"
    if [[ -z "$TAG" ]]; then
      die "尚无发布版本，可用 --package 指定本地构建包"
    fi
    VER="${TAG#v}"
  fi

  [[ -n "$VER" ]] || die "无法确定安装版本号"
  [[ "$VER" =~ ^[0-9A-Za-z._-]+$ ]] || die "版本号格式无效：$VER"

  FILENAME="zaook-${VER}-linux-${ARCH}.tar.gz"
  DOWNLOAD_URL="https://github.com/HaoMesh/zaook/releases/download/${TAG}/${FILENAME}"
  TARBALL="${TMP_DIR}/${FILENAME}"

  log "准备下载安装包：$DOWNLOAD_URL"
  if ! curl -fsSL --retry 3 --connect-timeout 10 -o "$TARBALL" "$DOWNLOAD_URL"; then
    die "下载安装包失败：$DOWNLOAD_URL"
  fi

  SHA_URL="${DOWNLOAD_URL}.sha256"
  SHA_DST="${TARBALL}.sha256"
  if curl -fsSL --connect-timeout 10 -o "$SHA_DST" "$SHA_URL" 2>/dev/null; then
    log "检测到远程 .sha256 校验文件，正在校验..."
    if ! ( cd "$TMP_DIR" && sha256sum -c "${FILENAME}.sha256" >/dev/null 2>&1 ); then
      die "远程安装包 SHA256 校验失败：$FILENAME"
    fi
    log "远程安装包 SHA256 校验通过"
  else
    rm -f "$SHA_DST"
    log "未找到远程 .sha256 校验文件，跳过下载包校验"
  fi
fi

UNPACK_DIR="${TMP_DIR}/unpack"
if ! mkdir -p "$UNPACK_DIR"; then
  die "创建解压目录失败：$UNPACK_DIR"
fi

log "准备解压安装包：$TARBALL"
if ! tar -xzf "$TARBALL" -C "$UNPACK_DIR"; then
  die "解压安装包失败：$TARBALL"
fi

PKG_DIR="$(find "$UNPACK_DIR" -mindepth 1 -maxdepth 1 -type d -name "zaook-*-linux-${ARCH}" | sort | head -n1 || true)"
if [[ -z "$PKG_DIR" || ! -d "$PKG_DIR" ]]; then
  die "安装包结构不符合预期：未找到 zaook-*-linux-${ARCH}/ 目录"
fi

for REQUIRED_FILE in zaook-server zaook.service config.example.toml; do
  if [[ ! -f "$PKG_DIR/$REQUIRED_FILE" ]]; then
    die "安装包缺少必需文件：${REQUIRED_FILE}"
  fi
done

SUMS_DIR=""
if [[ -f "$PKG_DIR/SHA256SUMS" ]]; then
  SUMS_DIR="$PKG_DIR"
elif [[ -f "$UNPACK_DIR/SHA256SUMS" ]]; then
  SUMS_DIR="$UNPACK_DIR"
fi

if [[ -n "$SUMS_DIR" ]]; then
  log "检测到 SHA256SUMS，准备校验安装包内容..."
  if ! ( cd "$SUMS_DIR" && sha256sum -c SHA256SUMS >/dev/null 2>&1 ); then
    die "安装包内容 SHA256SUMS 校验失败"
  fi
  log "SHA256SUMS 校验通过"
fi

log "准备创建 FHS 运行目录..."
if ! install -d -m 0750 "$CONFIG_DIR" "$LOG_DIR"; then
  die "创建配置或日志目录失败"
fi
if ! install -d -m 0700 "$DATA_DIR"; then
  die "创建数据目录失败：$DATA_DIR"
fi
if ! install -d -m 0700 "$BACKUP_DIR_BASE"; then
  die "创建备份目录失败：$BACKUP_DIR_BASE"
fi
if ! install -d -m 0755 "$BIN_DIR"; then
  die "创建二进制目录失败：$BIN_DIR"
fi

if [[ -e "$CONFIG_FILE" ]]; then
  log "保留现有配置：$CONFIG_FILE"
  if [[ "$FORCE" -eq 1 ]]; then
    log "已指定 --force，但仍不覆盖现有配置"
  fi
else
  log "准备安装默认配置：$CONFIG_FILE"
  if ! install -m 0600 "$PKG_DIR/config.example.toml" "$CONFIG_FILE"; then
    die "安装配置文件失败：$CONFIG_FILE"
  fi
  log "默认配置已安装并设置权限 0600：$CONFIG_FILE"
fi

SYSTEMD_AVAILABLE=0
if systemd_available; then
  SYSTEMD_AVAILABLE=1
else
  log "未检测到可用的 systemd（容器或未启用 systemd 的环境），将跳过 systemctl 操作与启动后健康检查。"
fi

if [[ $SYSTEMD_AVAILABLE -eq 1 ]]; then
  if systemctl is-active --quiet zaook.service; then
    log "检测到 zaook.service 正在运行，准备停止旧服务..."
    if ! systemctl stop zaook.service; then
      die "停止旧服务 zaook.service 失败"
    fi
  else
    log "zaook.service 当前未运行，无需停止"
  fi
fi

if [[ -e "$BIN_PATH" ]]; then
  BACKUP_BIN="${BIN_PATH}.bak-$(date +%s)"
  log "检测到已有二进制，准备备份：$BIN_PATH -> $BACKUP_BIN"
  if ! cp -a "$BIN_PATH" "$BACKUP_BIN"; then
    die "备份旧二进制失败：$BACKUP_BIN"
  fi
else
  log "未检测到已有二进制：$BIN_PATH，无需备份"
fi

log "准备安装新二进制：$PKG_DIR/zaook-server -> $BIN_PATH"
if ! install -m 0755 "$PKG_DIR/zaook-server" "$BIN_PATH"; then
  die "安装二进制失败：$BIN_PATH"
fi

BIN_VERSION=""
if ! BIN_VERSION_RAW="$("$BIN_PATH" --version 2>/dev/null | head -n1)"; then
  die "新安装的二进制无法执行 --version，请检查安装包是否与系统架构匹配"
fi
BIN_VERSION="$BIN_VERSION_RAW"
log "已安装二进制版本：${BIN_VERSION:-未知}"

log "准备安装 systemd 单元：$UNIT_FILE"
if [[ ! -d "$UNIT_DIR" ]]; then
  log "创建 systemd 单元目录：$UNIT_DIR"
  if ! install -d -m 0755 "$UNIT_DIR"; then
    die "创建 systemd 单元目录失败：$UNIT_DIR"
  fi
fi

if ! install -m 0644 "$PKG_DIR/zaook.service" "$UNIT_FILE"; then
  die "安装 systemd 单元失败：$UNIT_FILE"
fi

if [[ "$PREFIX" != "/usr/local" ]]; then
  log "更新 systemd 单元中的二进制路径为：$BIN_PATH"
  UNIT_BIN="${BIN_PATH//\\/\\\\}"
  UNIT_BIN="${UNIT_BIN//\"/\\\"}"
  UNIT_BIN="${UNIT_BIN//$'\n'/\\n}"
  UNIT_BIN="${UNIT_BIN//%/%%}"
  ESCAPED_BIN="${UNIT_BIN//\\/\\\\}"
  ESCAPED_BIN="${ESCAPED_BIN//&/\\&}"
  ESCAPED_BIN="${ESCAPED_BIN//|/\\|}"
  if ! sed -i "s|^ExecStart=/usr/local/bin/zaook-server |ExecStart=\"${ESCAPED_BIN}\" |" "$UNIT_FILE"; then
    die "更新 systemd 单元中的二进制路径失败：$UNIT_FILE"
  fi
fi

# Record the installed paths before activating the service.
write_install_env

if [[ $SYSTEMD_AVAILABLE -eq 1 ]]; then
  log "准备重新加载 systemd 配置并启用 zaook.service..."
  if ! systemctl daemon-reload; then
    die "systemctl daemon-reload 失败"
  fi
  if ! systemctl enable zaook.service; then
    die "systemctl enable zaook.service 失败"
  fi

  if [[ $NO_START -eq 0 ]]; then
    log "准备启动/重启 zaook.service..."
    if ! systemctl restart zaook.service; then
      warn "启动 zaook.service 失败，准备输出最近状态与日志"
      systemctl status zaook.service --no-pager || true
      journalctl -u zaook -n 30 --no-pager || true
      die "启动 zaook.service 失败，请根据以上状态和日志排查"
    fi
  else
    log "已指定 --no-start，跳过启动 zaook.service"
  fi
else
  log "systemd 不可用，已跳过 daemon-reload、enable 与启动服务；systemd 单元已安装到 $UNIT_FILE。"
fi

PORT="$(get_port)"

if [[ $SYSTEMD_AVAILABLE -eq 1 && $NO_START -eq 0 ]]; then
  log "准备进行启动后健康检查：http://127.0.0.1:${PORT}/api/v1/health（最多 15 秒）"
  HEALTH_OK=0
  for ((i=1; i<=15; i++)); do
    if curl -fsS --max-time 2 "http://127.0.0.1:${PORT}/api/v1/health" >/dev/null 2>&1; then
      HEALTH_OK=1
      break
    fi
    if (( i < 15 )); then
      sleep 1
    fi
  done

  if [[ $HEALTH_OK -ne 1 ]]; then
    warn "服务启动后 15 秒内健康检查未通过"
    echo "[zaook-install] 最近服务状态："
    systemctl status zaook.service --no-pager || true
    echo "[zaook-install] 最近日志："
    journalctl -u zaook -n 30 --no-pager || true
    die "健康检查失败：http://127.0.0.1:${PORT}/api/v1/health"
  fi
  log "健康检查通过"
else
  if [[ $SYSTEMD_AVAILABLE -eq 0 ]]; then
    log "systemd 不可用，跳过启动后健康检查"
  elif [[ $NO_START -eq 1 ]]; then
    log "已指定 --no-start，跳过启动后健康检查"
  fi
fi

HEALTH_VERSION=""
if [[ $SYSTEMD_AVAILABLE -eq 1 && $NO_START -eq 0 ]]; then
  HEALTH_JSON="$(curl -fsS --max-time 2 "http://127.0.0.1:${PORT}/api/v1/health" 2>/dev/null || true)"
  HEALTH_VERSION="$(printf '%s\n' "$HEALTH_JSON" | sed -n 's/.*"version"[[:space:]]*:[[:space:]]*"\([^"]*\)".*/\1/p' | head -n1 || true)"
fi

DISPLAY_VERSION="${HEALTH_VERSION:-${BIN_VERSION:-未知}}"
IP="$(hostname -I 2>/dev/null | awk '{print $1}' || true)"
[[ -n "$IP" ]] || IP="127.0.0.1"

echo "[zaook-install] 安装完成"
echo "  版本：${DISPLAY_VERSION}"
echo "  二进制安装路径：${BIN_PATH}"
echo "  配置文件：${CONFIG_FILE}"
echo "  数据目录：${DATA_DIR}"
echo "  日志目录：${LOG_DIR}"
echo "  访问地址：http://${IP}:${PORT}"

if [[ $SYSTEMD_AVAILABLE -eq 0 ]]; then
  echo "  服务状态提示：当前环境未启用 systemd，服务未自动启动。"
elif [[ $NO_START -eq 1 ]]; then
  echo "  服务状态提示：已指定 --no-start，服务未启动。"
else
  echo "  服务状态：zaook.service 已启动并通过健康检查。"
fi

echo "下一步："
echo "  1. 在浏览器打开 http://${IP}:${PORT} 完成管理员初始化。"
echo "  2. 运行 ${BIN_PATH} --config ${CONFIG_FILE} check 进行自检。"
if [[ $SYSTEMD_AVAILABLE -eq 1 ]]; then
  echo "  3. 运行 journalctl -u zaook -f 查看实时日志。"
else
  echo "  3. 启用 systemd 后可运行 journalctl -u zaook -f 查看日志。"
fi

