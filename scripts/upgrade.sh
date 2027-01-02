#!/usr/bin/env bash
set -euo pipefail

BIN_PATH="/usr/local/bin/zaook-server"
UNIT_FILE="/etc/systemd/system/zaook.service"
CONFIG_FILE="/etc/zaook/config.toml"
DATA_DIR="/var/lib/zaook"
BACKUP_BASE="/var/lib/zaook/backups"
INSTALL_ENV_FILE="/etc/zaook/install.env"

WAS_ACTIVE=0
UNIT_BACKUP=""
BACKUP_DIR=""

log() {
  printf '[zaook-upgrade] %s\n' "$*"
}

warn() {
  printf '[zaook-upgrade] 警告：%s\n' "$*" >&2
}

die() {
  printf '[zaook-upgrade] 错误：%s\n' "$*" >&2
  exit 1
}

load_install_env() {
  local p
  [[ -r "$INSTALL_ENV_FILE" ]] || return 0
  # shellcheck disable=SC1090
  if ! source "$INSTALL_ENV_FILE"; then
    warn "读取安装信息失败：${INSTALL_ENV_FILE}，回退默认路径"
    return 0
  fi
  for p in "${ZAOOK_BIN_PATH:-}" "${ZAOOK_UNIT_FILE:-}" "${ZAOOK_CONFIG_FILE:-}"; do
    if [[ -n "$p" && "$p" != /* ]]; then
      warn "安装信息中的路径不是绝对路径：${p}，忽略并回退默认路径"
      return 0
    fi
  done
  [[ -n "${ZAOOK_BIN_PATH:-}" ]] && BIN_PATH="$ZAOOK_BIN_PATH"
  [[ -n "${ZAOOK_UNIT_FILE:-}" ]] && UNIT_FILE="$ZAOOK_UNIT_FILE"
  [[ -n "${ZAOOK_CONFIG_FILE:-}" ]] && CONFIG_FILE="$ZAOOK_CONFIG_FILE"
  log "已从 ${INSTALL_ENV_FILE} 读取安装路径：BIN_PATH=${BIN_PATH}、UNIT_FILE=${UNIT_FILE}、CONFIG_FILE=${CONFIG_FILE}"
}

normalize_version() {
  local ver
  ver="$(printf '%s\n' "$1" | sed -E 's/^zaook-server[[:space:]]+//; s/[[:space:]]+$//')"
  ver="${ver#v}"
  printf '%s\n' "$ver"
}

health_json_ok() {
  local json="$1" expected="$2"
  [[ -n "$json" && -n "$expected" ]] || return 1
  if command -v python3 >/dev/null 2>&1; then
    python3 -c '
import json, sys
try:
    data = json.loads(sys.argv[1]).get("data")
except Exception:
    sys.exit(1)
if not isinstance(data, dict):
    sys.exit(1)
sys.exit(0 if (data.get("status") == "ok" and data.get("database") == "ok"
               and data.get("version") == sys.argv[2]) else 1)
' "$json" "$expected" 2>/dev/null
    return
  fi
  if command -v jq >/dev/null 2>&1; then
    jq -e --arg v "$expected" '.data as $d | ($d.status == "ok") and ($d.database == "ok") and ($d.version == $v)' >/dev/null 2>&1 <<< "$json"
    return
  fi
  local status database version
  status="$(printf '%s\n' "$json" | sed -n 's/.*"status"[[:space:]]*:[[:space:]]*"\([^"]*\)".*/\1/p' | head -n1 || true)"
  database="$(printf '%s\n' "$json" | sed -n 's/.*"database"[[:space:]]*:[[:space:]]*"\([^"]*\)".*/\1/p' | head -n1 || true)"
  version="$(printf '%s\n' "$json" | sed -n 's/.*"version"[[:space:]]*:[[:space:]]*"\([^"]*\)".*/\1/p' | head -n1 || true)"
  [[ "$status" == "ok" && "$database" == "ok" && "$version" == "$expected" ]]
}

usage() {
  cat <<'EOF'
用法: scripts/upgrade.sh [选项]

选项:
  --version vX.Y.Z   指定要升级到的版本（支持 v0.8.0 或 0.8.0）
  --package PATH     使用本地 .tar.gz 安装包
  -h, --help         显示此帮助信息

说明:
  未指定 --version 或 --package 时，默认下载 GitHub 最新 Release。
  --version 与 --package 不能同时指定。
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

restart_old_service_if_needed() {
  if [[ "${WAS_ACTIVE:-0}" -eq 1 ]]; then
    log "准备重新启动升级前的旧服务 zaook.service..."
    if ! systemctl start zaook.service; then
      warn "重新启动旧服务失败，请手动检查 zaook.service 状态"
    fi
  else
    log "升级前 zaook.service 未运行，无需重新启动旧服务"
  fi
}

rollback_and_exit() {
  local reason="$1" status="${2:-1}"
  trap '' INT TERM HUP

  warn "升级失败：${reason}"
  warn "开始自动回滚到升级前版本..."

  log "准备停止新版本服务 zaook.service..."
  systemctl stop zaook.service >/dev/null 2>&1 || true

  if [[ -f "${BIN_PATH}.old" ]]; then
    log "准备恢复旧二进制：${BIN_PATH}.old -> ${BIN_PATH}"
    if ! install -m 0755 "${BIN_PATH}.old" "$BIN_PATH"; then
      warn "恢复旧二进制失败，请手动处理"
    fi
  else
    warn "未找到旧二进制备份：${BIN_PATH}.old，无法自动恢复二进制"
  fi

  if [[ -n "${UNIT_BACKUP:-}" && -f "${UNIT_BACKUP}" ]]; then
    log "准备恢复旧 systemd 单元：${UNIT_BACKUP} -> ${UNIT_FILE}"
    if ! install -m 0644 "$UNIT_BACKUP" "$UNIT_FILE"; then
      warn "恢复旧 systemd 单元失败，请手动处理"
    fi
  elif ! rm -f -- "$UNIT_FILE"; then
    warn "删除升级期间安装的 systemd 单元失败，请手动处理"
  fi

  log "准备重新加载 systemd 配置..."
  if ! systemctl daemon-reload; then
    warn "systemctl daemon-reload 失败"
  fi

  restart_old_service_if_needed

  echo "[zaook-upgrade] 升级前数据备份目录：${BACKUP_DIR:-未创建}"
  echo "[zaook-upgrade] 请使用以下命令查看最近日志进行排查："
  echo "  journalctl -u zaook -n 50 --no-pager"
  exit "$status"
}

TMP_DIR=""
NEEDS_RESTART=0
NEEDS_ROLLBACK=0
cleanup() {
  if [[ -n "${TMP_DIR:-}" && -d "${TMP_DIR:-}" ]]; then
    rm -rf -- "$TMP_DIR" 2>/dev/null || true
  fi
}
trap cleanup EXIT
handle_interrupt() {
  local status="$1"
  trap '' INT TERM HUP
  if (( NEEDS_ROLLBACK )); then
    rollback_and_exit "升级被中断" "$status"
  elif (( NEEDS_RESTART )); then
    restart_old_service_if_needed
  fi
  exit "$status"
}
trap 'handle_interrupt 130' INT
trap 'handle_interrupt 143' TERM
trap 'handle_interrupt 129' HUP

VERSION=""
PACKAGE=""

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

if [[ -n "$VERSION" && -n "$PACKAGE" ]]; then
  die "--version 与 --package 不能同时指定"
fi

if [[ ${EUID:-$(id -u)} -ne 0 ]]; then
  die "需要 root 权限运行，请使用 sudo 或 root 用户执行"
fi

load_install_env

if ! systemd_available; then
  die "未检测到可用的 systemd（容器或未启用 systemd 的环境）。请先手动停止 zaook 服务，再手工替换二进制。"
fi

if [[ ! -f "$BIN_PATH" ]]; then
  die "尚未安装 zaook-server（未找到 ${BIN_PATH}）。请先使用 install.sh 安装。"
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

TMP_DIR="$(mktemp -d -t zaook-upgrade.XXXXXX)" || die "创建临时目录失败"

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

OLD_VERSION=""
OLD_VERSION_RAW=""
if ! OLD_VERSION_RAW="$("$BIN_PATH" --version 2>/dev/null | head -n1)"; then
  warn "无法获取旧版本号（--version 执行失败），将继续升级"
  OLD_VERSION="未知"
else
  OLD_VERSION="$OLD_VERSION_RAW"
fi
log "当前旧版本：${OLD_VERSION}"

WAS_ACTIVE=0
if systemctl is-active --quiet zaook.service; then
  WAS_ACTIVE=1
  log "检测到 zaook.service 正在运行，准备停止服务..."
  NEEDS_RESTART=1
  if ! systemctl stop zaook.service; then
    restart_old_service_if_needed
    die "停止 zaook.service 失败，已中止升级"
  fi
  log "旧服务已停止"
else
  log "zaook.service 当前未运行，无需停止"
fi

log "准备创建升级前备份目录父目录：${BACKUP_BASE}"
if ! install -d -m 0700 "$BACKUP_BASE"; then
  restart_old_service_if_needed
  die "创建备份目录失败：$BACKUP_BASE"
fi

BACKUP_DIR="${BACKUP_BASE}/pre-upgrade-$(date +%s)"
log "准备执行升级前数据备份：${BIN_PATH} --config ${CONFIG_FILE} backup --output ${BACKUP_DIR}"
if ! "$BIN_PATH" --config "$CONFIG_FILE" backup --output "$BACKUP_DIR"; then
  warn "升级前数据备份失败：$BACKUP_DIR"
  restart_old_service_if_needed
  exit 1
fi

log "准备设置升级前备份目录权限为 0700：$BACKUP_DIR"
if ! chmod 0700 "$BACKUP_DIR"; then
  warn "设置升级前备份目录权限失败：$BACKUP_DIR"
  restart_old_service_if_needed
  exit 1
fi
log "升级前数据备份完成：$BACKUP_DIR"

log "准备备份当前 systemd 单元用于回滚..."
if [[ -f "$UNIT_FILE" ]]; then
  UNIT_BACKUP="${TMP_DIR}/zaook.service.old"
  if ! cp -a "$UNIT_FILE" "$UNIT_BACKUP"; then
    warn "备份当前 systemd 单元失败：$UNIT_FILE"
    restart_old_service_if_needed
    exit 1
  fi
else
  UNIT_BACKUP=""
  warn "未找到当前 systemd 单元：$UNIT_FILE，回滚时不会恢复旧 unit"
fi

BIN_TS="$(date +%s)"
BIN_BAK="${BIN_PATH}.bak-${BIN_TS}"

if [[ -e "${BIN_PATH}.old" ]]; then
  log "准备归档已有旧二进制：${BIN_PATH}.old -> ${BIN_BAK}"
  if ! cp -a "${BIN_PATH}.old" "$BIN_BAK"; then
    warn "归档已有旧二进制失败：${BIN_PATH}.old"
    restart_old_service_if_needed
    exit 1
  fi
fi

if ! compgen -G "${BIN_PATH}.bak-*" >/dev/null; then
  log "首次升级，准备额外保留当前二进制备份：${BIN_PATH} -> ${BIN_BAK}"
  if ! cp -a "$BIN_PATH" "$BIN_BAK"; then
    warn "备份当前二进制失败：${BIN_PATH}"
    restart_old_service_if_needed
    exit 1
  fi
fi

log "准备将当前二进制保留为：${BIN_PATH}.old"
if ! install -m 0755 "$BIN_PATH" "${BIN_PATH}.old"; then
  warn "保留旧二进制到 ${BIN_PATH}.old 失败"
  restart_old_service_if_needed
  exit 1
fi

NEEDS_ROLLBACK=1
log "准备安装新二进制：${PKG_DIR}/zaook-server -> ${BIN_PATH}"
if ! install -m 0755 "${PKG_DIR}/zaook-server" "$BIN_PATH"; then
  rollback_and_exit "安装新二进制失败"
fi

NEW_BIN_VERSION=""
NEW_BIN_VERSION_RAW=""
if ! NEW_BIN_VERSION_RAW="$("$BIN_PATH" --version 2>/dev/null | head -n1)"; then
  rollback_and_exit "新二进制无法执行 --version"
fi
NEW_BIN_VERSION="$NEW_BIN_VERSION_RAW"
log "新二进制版本：${NEW_BIN_VERSION:-未知}"

log "准备安装新 systemd 单元：${PKG_DIR}/zaook.service -> ${UNIT_FILE}"
if ! install -m 0644 "${PKG_DIR}/zaook.service" "$UNIT_FILE"; then
  rollback_and_exit "安装新 systemd 单元失败"
fi

if [[ "$BIN_PATH" != "/usr/local/bin/zaook-server" ]]; then
  UNIT_BIN="${BIN_PATH//\\/\\\\}"
  UNIT_BIN="${UNIT_BIN//\"/\\\"}"
  UNIT_BIN="${UNIT_BIN//$'\n'/\\n}"
  UNIT_BIN="${UNIT_BIN//%/%%}"
  ESCAPED_BIN="${UNIT_BIN//\\/\\\\}"
  ESCAPED_BIN="${ESCAPED_BIN//&/\\&}"
  ESCAPED_BIN="${ESCAPED_BIN//|/\\|}"
  if ! sed -i "s|^ExecStart=/usr/local/bin/zaook-server |ExecStart=\"${ESCAPED_BIN}\" |" "$UNIT_FILE"; then
    rollback_and_exit "更新 systemd 单元中的二进制路径失败"
  fi
fi

log "准备重新加载 systemd 配置..."
if ! systemctl daemon-reload; then
  rollback_and_exit "systemctl daemon-reload 失败"
fi

log "准备启动新版本服务 zaook.service..."
if ! systemctl start zaook.service; then
  rollback_and_exit "启动 zaook.service 失败"
fi

PORT="$(get_port)"
EXPECTED_HEALTH_VERSION="$(normalize_version "${NEW_BIN_VERSION:-}")"
if [[ -z "$EXPECTED_HEALTH_VERSION" ]]; then
  rollback_and_exit "无法从新二进制版本解析期望版本号：${NEW_BIN_VERSION:-未知}"
fi
log "准备轮询健康检查：http://127.0.0.1:${PORT}/api/v1/health（最多 20 秒，要求 status=ok、database=ok、version=${EXPECTED_HEALTH_VERSION}）"
HEALTH_OK=0
HEALTH_JSON=""
HEALTH_VERSION=""
for ((i=1; i<=20; i++)); do
  if HEALTH_JSON="$(curl -fsS --max-time 2 "http://127.0.0.1:${PORT}/api/v1/health" 2>/dev/null)"; then
    if health_json_ok "$HEALTH_JSON" "$EXPECTED_HEALTH_VERSION"; then
      HEALTH_OK=1
      HEALTH_VERSION="$EXPECTED_HEALTH_VERSION"
      break
    fi
    log "健康检查响应尚未满足期望（第 ${i}/20 次），继续等待..."
  fi
  if (( i < 20 )); then
    sleep 1
  fi
done

if [[ $HEALTH_OK -ne 1 ]]; then
  warn "最后一次健康检查响应：${HEALTH_JSON:-无响应}"
  rollback_and_exit "升级后 20 秒内健康检查未通过（要求 data.status=ok、data.database=ok、data.version=${EXPECTED_HEALTH_VERSION}）"
fi
NEEDS_ROLLBACK=0 NEEDS_RESTART=0
log "健康检查通过"

echo "[zaook-upgrade] 升级完成"
echo "  旧版本：${OLD_VERSION:-未知}"
echo "  新二进制版本（--version）：${NEW_BIN_VERSION:-未知}"
echo "  Health 接口返回 version：${HEALTH_VERSION:-未知}"
echo "  升级前数据备份目录：${BACKUP_DIR}"
echo "  旧二进制已保留为：${BIN_PATH}.old"

