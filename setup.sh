#!/usr/bin/env bash
# sshkit installer: permanent HTTP control API + single-port router.
#
# Supported: Ubuntu / Debian with systemd, root.
# Usage:
#   sudo bash setup.sh --url https://app.example.net
#   sudo bash setup.sh --update
#   sudo bash setup.sh --status
#   sudo bash setup.sh --uninstall [--purge]
set -Eeuo pipefail
umask 027

VERSION="1.1.0"
REPO="JamalMellouki/setupssh"
REPO_URL="https://github.com/${REPO}"
RAW_URL="https://raw.githubusercontent.com/${REPO}/main"
RELEASE_URL="${REPO_URL}/releases/latest/download"
CONFIG_DIR="/etc/sshkit"
DATA_DIR="/var/lib/sshkit"
LOG_DIR="/var/log/sshkit"
CONFIG_FILE="${CONFIG_DIR}/config.conf"
ROUTES_FILE="${CONFIG_DIR}/routes.conf"
NODES_FILE="${CONFIG_DIR}/nodes.conf"
JOIN_TOKEN_FILE="${CONFIG_DIR}/join.token"
API_KEY_FILE="${CONFIG_DIR}/api.key"
INVITE_FILE="/root/sshkit-api.txt"
BIN="/usr/local/bin/sshkitd"
CLI_LINK="/usr/local/bin/sshkit"
ROUTER_UNIT="/etc/systemd/system/sshkit.service"
API_UNIT="/etc/systemd/system/sshkit-api.service"
SERVICE_USER="sshkit"
DEFAULT_PORT="18080"
DEFAULT_API_PORT="18081"
MIN_PORT="18080"
SERVICE_MIN_PORT="18082"
LEGACY_TOKEN_FILE="${CONFIG_DIR}/ws.token"
LEGACY_INVITE="/root/sshkit-invite.txt"
LEGACY_ACCESS="/root/sshkit-access"
LEGACY_SSHD_DROPIN="/etc/ssh/sshd_config.d/00-sshkit.conf"
LEGACY_SSHD_DROPIN_OLD="/etc/ssh/sshd_config.d/99-sshkit.conf"

PUBLIC_URL=""
PORT="${DEFAULT_PORT}"
PORT_SET=0
API_PORT="${DEFAULT_API_PORT}"
API_PORT_SET=0
AUTH_USER="admin"
AUTH_USER_SET=0
AUTH_PASS=""
AUTH_PASS_SET=0
DRY_RUN=0
ASSUME_YES=0
ACTION="install"
PURGE=0
FORCE=0
TMP_DIR=""
SCRIPT_DIR=""
C_JOIN_TOKEN=""

if [ -t 1 ]; then
    C_RESET=$'\033[0m'; C_BOLD=$'\033[1m'; C_DIM=$'\033[2m'
    C_RED=$'\033[31m'; C_GREEN=$'\033[32m'; C_YELLOW=$'\033[33m'; C_BLUE=$'\033[34m'
else
    C_RESET=""; C_BOLD=""; C_DIM=""; C_RED=""; C_GREEN=""; C_YELLOW=""; C_BLUE=""
fi

log()  { printf '%s==>%s %s\n' "$C_BLUE" "$C_RESET" "$*"; }
ok()   { printf '%s[ok]%s %s\n' "$C_GREEN" "$C_RESET" "$*"; }
warn() { printf '%s[warn]%s %s\n' "$C_YELLOW" "$C_RESET" "$*" >&2; }
die()  { printf '%s[error]%s %s\n' "$C_RED" "$C_RESET" "$*" >&2; exit 1; }

usage() {
    cat <<EOF
sshkit ${VERSION} installer

One public HTTPS port for a root HTTP control API and internal HTTP services.
There is no SSH bridge, no WebSocket endpoint and no web terminal. Port 22 is
never modified by this installer.

Usage:
  sudo bash setup.sh --url https://app.example.net [options]
  sudo bash setup.sh --update
  sudo bash setup.sh --status
  sudo bash setup.sh --probe
  sudo bash setup.sh --uninstall [--purge]

Options:
  --url URL               public HTTPS URL of this app (required on install)
  --port PORT             router port, ${MIN_PORT} or higher (default: ${DEFAULT_PORT})
  --api-port PORT         control API port, ${MIN_PORT} or higher (default: ${DEFAULT_API_PORT})
  --auth-user USER        Basic auth user for the portal and /r/ (default: admin)
  --auth-pass PASS        Basic auth password (default: keep existing, or generate)
  --dry-run               print the plan and exit without changes
  --yes, -y               assume yes for destructive actions
  --force                 allow an unsupported distro
  --uninstall             remove the services (keeps config unless --purge)
  --purge                 with --uninstall, remove config, API key and logs
  --update                replace the binary and restart, keeping config
  --status                show services, ports, health and routes
  --probe                 probe the local and public endpoints
  --version               print the installer version
  --help                  show this help

Ports:
  ${DEFAULT_PORT}  router, the only port the platform proxy should target
  ${DEFAULT_API_PORT}  control API, loopback only
  ${SERVICE_MIN_PORT}+  internal services added with: sshkit route add NAME PORT

Persistence:
  sshkit.service and sshkit-api.service are enabled at boot, use
  Restart=always, and keep the API key, config, uploads and audit log on disk.

Sub-nodes:
  The join token is stored in ${JOIN_TOKEN_FILE} (mode 600).
  Install a Docker host as a sub-node with:

    sudo URL='https://node.example.net' JOIN='<join token>' \\
      bash -c "\$(curl -fsSL ${RAW_URL}/nodes/setup.sh)"

  Then control it from this machine:

    sshkit node list --check
    sshkit node exec NAME -- docker ps
    sshkit node route NAME add app 18082

Example:
  curl -fsSL ${RAW_URL}/setup.sh | sudo bash -s -- \\
    --url 'https://app.example.net'
EOF
}

parse_args() {
    while [ $# -gt 0 ]; do
        case "$1" in
            --url) PUBLIC_URL="${2:-}"; shift 2 ;;
            --port) PORT="${2:-}"; PORT_SET=1; shift 2 ;;
            --api-port) API_PORT="${2:-}"; API_PORT_SET=1; shift 2 ;;
            --auth-user) AUTH_USER="${2:-}"; AUTH_USER_SET=1; shift 2 ;;
            --auth-pass) AUTH_PASS="${2:-}"; AUTH_PASS_SET=1; shift 2 ;;
            --dry-run) DRY_RUN=1; shift ;;
            --yes|-y) ASSUME_YES=1; shift ;;
            --force) FORCE=1; shift ;;
            --uninstall) ACTION="uninstall"; shift ;;
            --purge) PURGE=1; shift ;;
            --update) ACTION="update"; shift ;;
            --status) ACTION="status"; shift ;;
            --probe) ACTION="probe"; shift ;;
            --version) printf 'sshkit installer %s\n' "$VERSION"; exit 0 ;;
            --help|-h) usage; exit 0 ;;
            *) die "unknown option: $1 (try --help)" ;;
        esac
    done
}

is_number() { case "$1" in ''|*[!0-9]*) return 1 ;; *) return 0 ;; esac; }

validate_port() {
    is_number "$1" || die "invalid port: $1"
    [ "$1" -ge 1 ] && [ "$1" -le 65535 ] || die "port out of range: $1"
}

validate_app_port() {
    validate_port "$1"
    [ "$1" -ge "$MIN_PORT" ] || die "port must be ${MIN_PORT} or higher: $1"
}

require_root() {
    [ "$(id -u)" -eq 0 ] || die "run as root (sudo bash setup.sh ...)"
}

command_exists() { command -v "$1" >/dev/null 2>&1; }

rand_hex() {
    local bytes="${1:-32}"
    od -An -N"$bytes" -tx1 /dev/urandom | tr -d ' \n'
}

normalize_url() {
    local url="$1"
    url="${url%/}"
    printf '%s\n' "$url"
}

check_platform() {
    [ -r /etc/os-release ] || die "/etc/os-release not found; Ubuntu or Debian is required"
    # shellcheck disable=SC1091
    . /etc/os-release
    case "${ID:-}" in
        ubuntu|debian) ;;
        *)
            case " ${ID_LIKE:-} " in
                *debian*|*ubuntu*) ;;
                *) die "unsupported distribution '${ID:-unknown}'; Ubuntu or Debian is required (use --force to override)" ;;
            esac
            ;;
    esac
    [ -d /run/systemd/system ] || die "systemd is not running; persistent services require systemd"
    command_exists systemctl || die "systemctl not found"
    if [ "$FORCE" != 1 ]; then
        case "$(uname -m)" in
            x86_64|amd64|aarch64|arm64) ;;
            *) die "unsupported CPU architecture: $(uname -m) (use --force to try the source build)" ;;
        esac
    fi
}

arch_name() {
    case "$(uname -m)" in
        x86_64|amd64) printf 'x86_64\n' ;;
        aarch64|arm64) printf 'aarch64\n' ;;
        *) printf '%s\n' "$(uname -m)" ;;
    esac
}

apt_update_once() {
    if [ "${APT_UPDATED:-0}" = 0 ]; then
        log "updating apt package lists"
        DEBIAN_FRONTEND=noninteractive apt-get update -qq
        APT_UPDATED=1
    fi
}

apt_install() {
    apt_update_once
    DEBIAN_FRONTEND=noninteractive apt-get install -y -qq --no-install-recommends "$@"
}

install_base_packages() {
    log "installing base packages"
    apt_install ca-certificates curl tar
}

port_in_use() {
    local port="$1"
    command_exists ss || return 1
    ss -ltn 2>/dev/null | awk -v suffix=":${port}" '
        NR > 1 && substr($4, length($4) - length(suffix) + 1) == suffix { found = 1 }
        END { exit(found ? 0 : 1) }
    '
}

service_active() {
    systemctl is-active --quiet "$1" 2>/dev/null
}

wait_for_port() {
    local port="$1" tries="${2:-30}"
    for _ in $(seq 1 "$tries"); do
        if (exec 3<>"/dev/tcp/127.0.0.1/${port}") 2>/dev/null; then
            exec 3>&- 2>/dev/null || true
            return 0
        fi
        sleep 0.5
    done
    return 1
}

wait_for_health() {
    local port="$1" tries="${2:-30}"
    for _ in $(seq 1 "$tries"); do
        if curl -fsS --max-time 2 "http://127.0.0.1:${port}/healthz" >/dev/null 2>&1; then
            return 0
        fi
        sleep 0.5
    done
    return 1
}

read_config_value() {
    local key="$1" file="${2:-$CONFIG_FILE}"
    [ -r "$file" ] || return 0
    awk -F= -v k="$key" '
        /^[[:space:]]*#/ { next }
        {
            name=$1; gsub(/^[[:space:]]+|[[:space:]]+$/, "", name)
            if (name == k) {
                value=substr($0, index($0,"=")+1)
                gsub(/^[[:space:]]+|[[:space:]]+$/, "", value)
                print value; exit
            }
        }' "$file"
}

ensure_service_user() {
    if ! getent group "$SERVICE_USER" >/dev/null 2>&1; then
        groupadd --system "$SERVICE_USER"
    fi
    if ! id -u "$SERVICE_USER" >/dev/null 2>&1; then
        log "creating system user ${SERVICE_USER}"
        useradd --system --gid "$SERVICE_USER" --home-dir "$DATA_DIR" --shell /usr/sbin/nologin --no-create-home "$SERVICE_USER"
    fi
}

ensure_dirs() {
    install -d -m 755 /usr/local/bin
    install -d -m 750 -o root -g "$SERVICE_USER" "$CONFIG_DIR"
    install -d -m 750 -o "$SERVICE_USER" -g "$SERVICE_USER" "$DATA_DIR"
    install -d -m 700 -o root -g root "$DATA_DIR/tmp"
    install -d -m 700 -o root -g root "$LOG_DIR"
}

fetch_binary() {
    local out="$1" arch url src tmp_repo
    arch=$(arch_name)
    url="${RELEASE_URL}/sshkitd-${arch}"
    log "looking for a prebuilt binary (${arch})" >&2
    if curl -fsSL --retry 2 --max-time 40 "$url" -o "$out" 2>/dev/null; then
        if [ "$(head -c 4 "$out" | od -An -tx1 | tr -d ' \n')" = "7f454c46" ]; then
            chmod 755 "$out"
            local actual
            actual=$("$out" --version 2>/dev/null || true)
            if [ "$actual" = "sshkitd ${VERSION}" ]; then
                ok "downloaded ${url} (${actual})" >&2
                printf '%s\n' "$out"
                return 0
            fi
            warn "prebuilt binary is '${actual:-unknown}', expected 'sshkitd ${VERSION}'" >&2
        fi
    fi

    warn "prebuilt binary unavailable or outdated; building ${VERSION} from source (one-time)"
    if ! command_exists rustc; then
        log "installing rustc"
        apt_install rustc
    fi
    tmp_repo="${TMP_DIR}/source"
    if [ -f "${SCRIPT_DIR}/server/src/main.rs" ]; then
        src="${SCRIPT_DIR}/server/src"
    else
        mkdir -p "$tmp_repo"
        log "downloading source" >&2
        curl -fsSL --retry 2 --max-time 60 "${REPO_URL}/archive/refs/heads/main.tar.gz" -o "${tmp_repo}/repo.tar.gz"
        tar -xzf "${tmp_repo}/repo.tar.gz" -C "$tmp_repo"
        src="${tmp_repo}/setupssh-main/server/src"
    fi
    [ -f "${src}/main.rs" ] || die "source not found: ${src}/main.rs"
    rustc --edition 2021 -O "${src}/main.rs" -o "$out"
    strip "$out" 2>/dev/null || true
    chmod 755 "$out"
    "$out" selftest >/dev/null || die "built binary failed its self-test"
    ok "built sshkitd from source" >&2
    printf '%s\n' "$out"
}

install_binary() {
    local tmp_bin
    tmp_bin=$(mktemp "${TMP_DIR}/sshkitd.XXXXXX")
    fetch_binary "$tmp_bin" >/dev/null
    install -m 755 -o root -g root "$tmp_bin" "$BIN"
    ln -sf "$BIN" "$CLI_LINK"
    "$BIN" selftest >/dev/null
    ok "installed ${BIN}"
}

write_api_key() {
    local key="" size
    if [ -f "$API_KEY_FILE" ]; then
        key=$(tr -d '[:space:]' < "$API_KEY_FILE" || true)
        [ -n "$key" ] || die "API key file is empty: $API_KEY_FILE"
    else
        log "generating a 256-character API key"
        key=$(rand_hex 128)
        printf '%s\n' "$key" > "$API_KEY_FILE"
    fi
    chown root:root "$API_KEY_FILE"
    chmod 600 "$API_KEY_FILE"
    size=$(printf '%s' "$key" | wc -c | tr -d ' ')
    [ "$size" -eq 256 ] || die "API key must be exactly 256 characters (found ${size}): $API_KEY_FILE"
    case "$key" in
        *[!A-Za-z0-9._~-]*) die "API key contains invalid characters: $API_KEY_FILE" ;;
    esac
    C_API_KEY="$key"
    ok "API key ready (256 characters, mode 600)"
}

write_join_token() {
    local token=""
    if [ -f "$JOIN_TOKEN_FILE" ]; then
        token=$(tr -d '[:space:]' < "$JOIN_TOKEN_FILE" || true)
    fi
    case "$token" in
        *[!A-Za-z0-9._~-]*|'') token="" ;;
    esac
    if [ "${#token}" -lt 32 ] || [ "${#token}" -gt 256 ]; then
        token=""
    fi
    if [ -z "$token" ]; then
        log "generating a sub-node join token"
        token=$(rand_hex 32)
        printf '%s\n' "$token" > "$JOIN_TOKEN_FILE"
    fi
    chown root:root "$JOIN_TOKEN_FILE"
    chmod 600 "$JOIN_TOKEN_FILE"
    C_JOIN_TOKEN="$token"
    ok "sub-node join token ready (mode 600)"
}

write_nodes_registry() {
    if [ ! -f "$NODES_FILE" ]; then
        printf '# sshkit nodes: name<TAB>url<TAB>key<TAB>added\n' > "$NODES_FILE"
    fi
    chown root:root "$NODES_FILE"
    chmod 600 "$NODES_FILE"
    ok "sub-node registry ready: ${NODES_FILE}"
}

write_config() {
    local public="${PUBLIC_URL}" auth_user="${AUTH_USER}" auth_pass="${AUTH_PASS}"
    local saved_public saved_user saved_pass saved_listen saved_api

    saved_public=$(read_config_value public_url)
    saved_user=$(read_config_value auth_user)
    saved_pass=$(read_config_value auth_pass)
    saved_listen=$(read_config_value listen)
    saved_api=$(read_config_value api_port)

    if [ -z "$public" ]; then public="$saved_public"; fi
    [ -n "$public" ] || die "--url is required (e.g. --url https://app.example.net)"
    public=$(normalize_url "$public")
    case "$public" in
        https://*|http://*) ;;
        *) die "public URL must start with https:// or http://" ;;
    esac

    if [ "$AUTH_USER_SET" != 1 ] && [ -n "$saved_user" ]; then auth_user="$saved_user"; fi
    [ -n "$auth_user" ] || auth_user="admin"
    case "$auth_user" in
        *:*|*[[:cntrl:]]*) die "auth user must not contain ':' or control characters" ;;
    esac

    if [ "$AUTH_PASS_SET" != 1 ] && [ -n "$saved_pass" ]; then auth_pass="$saved_pass"; fi
    if [ -z "$auth_pass" ]; then
        auth_pass=$(rand_hex 16)
    fi
    case "$auth_pass" in
        *[[:cntrl:]]*) die "auth password must not contain control characters" ;;
    esac

    if [ "$PORT_SET" != 1 ] && [ -n "$saved_listen" ]; then
        PORT="${saved_listen##*:}"
    fi
    if [ "$API_PORT_SET" != 1 ] && [ -n "$saved_api" ]; then
        API_PORT="$saved_api"
    fi
    validate_app_port "$PORT"
    validate_app_port "$API_PORT"
    [ "$PORT" != "$API_PORT" ] || die "router port and API port must differ"

    {
        echo "# sshkit configuration. Managed by setup.sh; safe to edit by hand."
        echo "listen = 0.0.0.0:${PORT}"
        echo "public_url = ${public}"
        echo "routes_file = ${ROUTES_FILE}"
        echo "portal_title = sshkit"
        echo "auth_user = ${auth_user}"
        echo "auth_pass = ${auth_pass}"
        echo "api_port = ${API_PORT}"
        echo "verbose = false"
    } > "${CONFIG_FILE}.tmp"
    chown root:"$SERVICE_USER" "${CONFIG_FILE}.tmp"
    chmod 640 "${CONFIG_FILE}.tmp"
    mv "${CONFIG_FILE}.tmp" "$CONFIG_FILE"

    if [ ! -f "$ROUTES_FILE" ]; then
        printf '# sshkit routes: name port path ws strip\n' > "$ROUTES_FILE"
    fi
    chown root:"$SERVICE_USER" "$ROUTES_FILE" 2>/dev/null || true
    chmod 644 "$ROUTES_FILE"

    C_PUBLIC_URL="$public"
    C_AUTH_USER="$auth_user"
    C_AUTH_PASS="$auth_pass"
    ok "configuration written to ${CONFIG_FILE}"
}

write_units() {
    cat > "$ROUTER_UNIT" <<EOF
[Unit]
Description=sshkit single-port HTTP router
Documentation=${REPO_URL}
After=network-online.target
Wants=network-online.target
StartLimitIntervalSec=0

[Service]
Type=simple
User=${SERVICE_USER}
Group=${SERVICE_USER}
ExecStart=${BIN} serve --config ${CONFIG_FILE}
ExecReload=/bin/kill -HUP \$MAINPID
Restart=always
RestartSec=2
TimeoutStopSec=10
SyslogIdentifier=sshkitd
StandardOutput=journal
StandardError=journal
NoNewPrivileges=true
PrivateTmp=true
ProtectSystem=strict
ProtectHome=true
ProtectKernelTunables=true
ProtectKernelModules=true
ProtectKernelLogs=true
ProtectControlGroups=true
ProtectClock=true
ProtectHostname=true
PrivateDevices=true
RestrictRealtime=true
RestrictSUIDSGID=true
LockPersonality=true
RestrictAddressFamilies=AF_INET AF_INET6 AF_UNIX
CapabilityBoundingSet=
AmbientCapabilities=
UMask=0077
LimitNOFILE=infinity
TasksMax=infinity
ReadWritePaths=${DATA_DIR}

[Install]
WantedBy=multi-user.target
EOF

    cat > "$API_UNIT" <<EOF
[Unit]
Description=sshkit root HTTP control API
Documentation=${REPO_URL}
After=network-online.target
Wants=network-online.target
StartLimitIntervalSec=0

[Service]
Type=simple
User=root
Group=root
ExecStart=${BIN} api --config ${CONFIG_FILE} --bind 127.0.0.1:${API_PORT} --key-file ${API_KEY_FILE} --data-dir ${DATA_DIR} --log-file ${LOG_DIR}/api.log
Restart=always
RestartSec=1
TimeoutStopSec=10
KillMode=process
SyslogIdentifier=sshkit-api
StandardOutput=journal
StandardError=journal
UMask=0077
LimitNOFILE=infinity
TasksMax=infinity

[Install]
WantedBy=multi-user.target
EOF

    chmod 644 "$ROUTER_UNIT" "$API_UNIT"
    systemctl daemon-reload || die "systemctl daemon-reload failed"
    systemctl enable sshkit sshkit-api >/dev/null || die "could not enable services at boot"
    ok "systemd units installed and enabled at boot"
}

start_services() {
    log "starting services"
    if ! systemctl restart sshkit; then
        warn "could not restart sshkit; last journal lines:"
        journalctl -u sshkit -n 40 --no-pager >&2 || true
        die "sshkit failed to start"
    fi
    if ! wait_for_health "$PORT" 40; then
        warn "router did not become healthy; last journal lines:"
        journalctl -u sshkit -n 40 --no-pager >&2 || true
        die "sshkit failed to start"
    fi
    if ! systemctl restart sshkit-api; then
        warn "could not restart sshkit-api; last journal lines:"
        journalctl -u sshkit-api -n 40 --no-pager >&2 || true
        die "sshkit-api failed to start"
    fi
    if ! wait_for_port "$API_PORT" 60; then
        warn "API port did not open; last journal lines:"
        journalctl -u sshkit-api -n 40 --no-pager >&2 || true
        die "sshkit-api failed to start"
    fi
    if ! curl -fsS --max-time 8 -H "Authorization: Bearer ${C_API_KEY}" \
        "http://127.0.0.1:${API_PORT}/api/help" >/dev/null 2>&1; then
        warn "API rejected the configured key; last journal lines:"
        journalctl -u sshkit-api -n 40 --no-pager >&2 || true
        die "sshkit-api authentication test failed"
    fi
    local noauth
    noauth=$(curl -s -o /dev/null -w '%{http_code}' --max-time 8 \
        "http://127.0.0.1:${API_PORT}/api/help" 2>/dev/null || true)
    [ "$noauth" = "401" ] || die "API must reject requests without a Bearer key (got ${noauth})"
    ok "router healthy on 127.0.0.1:${PORT}; API healthy on 127.0.0.1:${API_PORT}"
}

cleanup_legacy() {
    local removed=0 auth="/root/.ssh/authorized_keys"
    if [ -f "$LEGACY_TOKEN_FILE" ]; then
        rm -f "$LEGACY_TOKEN_FILE"
        removed=1
    fi
    if [ -f "$LEGACY_INVITE" ]; then
        rm -f "$LEGACY_INVITE"
        removed=1
    fi
    if [ -d "$LEGACY_ACCESS" ]; then
        rm -rf "$LEGACY_ACCESS"
        removed=1
    fi
    for dropin in "$LEGACY_SSHD_DROPIN" "$LEGACY_SSHD_DROPIN_OLD"; do
        if [ -f "$dropin" ]; then
            rm -f "$dropin"
            removed=1
        fi
    done
    if [ -d "${CONFIG_DIR}/backup" ]; then
        rm -rf "${CONFIG_DIR}/backup"
        removed=1
    fi
    if [ -f "$auth" ] && grep -q 'sshkit-managed' "$auth"; then
        awk '$3 != "sshkit-managed"' "$auth" > "${auth}.sshkit.tmp"
        mv "${auth}.sshkit.tmp" "$auth"
        chmod 600 "$auth"
        removed=1
    fi
    if [ "$removed" = 1 ]; then
        warn "removed legacy WebSocket token, invite files, sshkit sshd drop-in and sshkit-managed SSH key"
    fi
    ok "port 22 and sshd were not modified"
}

configure_firewall() {
    if command_exists ufw && ufw status 2>/dev/null | grep -q 'Status: active'; then
        log "allowing router port ${PORT}/tcp with ufw"
        ufw allow "${PORT}/tcp" >/dev/null 2>&1 || true
    fi
    if command_exists firewall-cmd && systemctl is-active --quiet firewalld 2>/dev/null; then
        log "allowing router port ${PORT}/tcp with firewalld"
        firewall-cmd --permanent --add-port="${PORT}/tcp" >/dev/null 2>&1 || true
        firewall-cmd --reload >/dev/null 2>&1 || true
    fi
}

public_health() {
    local url="${C_PUBLIC_URL:-$PUBLIC_URL}"
    [ -n "$url" ] || return 0
    for _ in 1 2 3; do
        if curl -fsS --max-time 8 "${url}/healthz" >/dev/null 2>&1; then
            ok "public health check passed: ${url}/healthz"
            return 0
        fi
        sleep 2
    done
    warn "public health check did not pass yet: ${url}/healthz"
    warn "check the platform route to port ${PORT}, then: sshkit doctor"
    return 1
}

write_invite() {
    local public="${C_PUBLIC_URL:-$PUBLIC_URL}"
    [ -n "$public" ] || die "cannot write invite without a public URL"
    {
        echo "sshkit API access"
        echo "================="
        echo
        echo "Public URL:  ${public}"
        echo "Control API: ${public}/api/help"
        echo "API key:     ${C_API_KEY}"
        echo "Key file:    ${API_KEY_FILE} (mode 600, root)"
        echo "Portal user: ${C_AUTH_USER:-admin}"
        echo "Portal pass: ${C_AUTH_PASS:-<see config>}"
        echo
        echo "Authentication: Authorization: Bearer <key>"
        echo "Ports: router ${PORT}, API ${API_PORT} (loopback), services ${SERVICE_MIN_PORT}+"
        echo "Persistence: sshkit + sshkit-api are enabled at boot and restart automatically."
        echo
        echo "Run a command:"
        echo "  curl -sS -H 'Authorization: Bearer ${C_API_KEY}' \\"
        echo "    --data-urlencode 'cmd=hostname; uptime' ${public}/api/exec"
        echo
        echo "Longer timeout (up to 600 seconds):"
        echo "  curl -sS -H 'Authorization: Bearer ${C_API_KEY}' \\"
        echo "    --data-urlencode 'cmd=systemctl restart nginx' \\"
        echo "    --data-urlencode 'timeout=600' ${public}/api/exec"
        echo
        echo "Dangerous actions need Confirm: yes, for example:"
        echo "  curl -sS -H 'Authorization: Bearer ${C_API_KEY}' -H 'Confirm: yes' \\"
        echo "    --data-urlencode 'unit=nginx.service' --data-urlencode 'action=stop' \\"
        echo "    ${public}/api/service"
        echo
        echo "Upload and download (max 1 GiB):"
        echo "  curl -sS -H 'Authorization: Bearer ${C_API_KEY}' \\"
        echo "    --data-binary @backup.tar '${public}/api/upload?path=/root/backup.tar&overwrite=1'"
        echo "  curl -sS -H 'Authorization: Bearer ${C_API_KEY}' \\"
        echo "    '${public}/api/download?path=/root/backup.tar' -o backup.tar"
        echo
        echo "Sub-nodes (Docker hosts):"
        echo "  join token: ${C_JOIN_TOKEN}"
        echo "  add a node:"
        echo "    sudo URL='https://node.example.net' JOIN='${C_JOIN_TOKEN}' \\"
        echo "      bash -c \"\$(curl -fsSL ${RAW_URL}/nodes/setup.sh)\""
        echo "  list nodes: sshkit node list --check"
        echo "  control:    sshkit node exec NAME -- docker ps"
        echo
        echo "All endpoints: ${public}/api/help"
        echo "Audit log: /var/log/sshkit/api.log (24-hour retention, mode 600)"
        echo
        echo "Keep this file private: it contains the root execution key."
    } > "$INVITE_FILE"
    chmod 600 "$INVITE_FILE"
    chown root:root "$INVITE_FILE"
    ok "API invite written to ${INVITE_FILE}"
}

print_summary() {
    local public="${C_PUBLIC_URL:-$PUBLIC_URL}"
    printf '\n%s============================================================%s\n' "$C_BOLD" "$C_RESET"
    printf '%s sshkit installed%s\n' "$C_BOLD$C_GREEN" "$C_RESET"
    printf '%s============================================================%s\n' "$C_BOLD" "$C_RESET"
    printf 'Public URL:   %s/\n' "$public"
    printf 'Control API:  %s/api/help\n' "$public"
    printf 'API key:      %s\n' "$C_API_KEY"
    printf 'Key file:     %s (mode 600)\n' "$API_KEY_FILE"
    printf 'Invite file:  %s\n' "$INVITE_FILE"
    printf 'Join token:   %s\n' "${C_JOIN_TOKEN:-<see ${JOIN_TOKEN_FILE}>}"
    printf 'Nodes file:   %s (mode 600)\n' "$NODES_FILE"
    printf 'Router:       0.0.0.0:%s\n' "$PORT"
    printf 'API:          127.0.0.1:%s\n' "$API_PORT"
    printf 'Services:     systemctl status sshkit sshkit-api\n'
    printf 'Persistence:  enabled at boot; Restart=always\n'
    printf 'Port 22:      untouched (sshd was not modified)\n'
    printf '%s------------------------------------------------------------%s\n' "$C_DIM" "$C_RESET"
    printf 'Test from any terminal:\n'
    printf "  curl -sS -H 'Authorization: Bearer %s' \\\\\n" "$C_API_KEY"
    printf "    --data-urlencode 'cmd=hostname; uptime' %s/api/exec\n" "$public"
    printf '%s============================================================%s\n\n' "$C_BOLD" "$C_RESET"
}

print_status() {
    local public port api key_size
    port=$(read_config_value listen)
    port="${port##*:}"
    port="${port:-$PORT}"
    api=$(read_config_value api_port)
    api="${api:-$API_PORT}"
    public=$(read_config_value public_url)
    printf 'service router: '
    systemctl is-active sshkit 2>/dev/null || true
    printf 'service api:    '
    systemctl is-active sshkit-api 2>/dev/null || true
    printf 'enabled router: '
    systemctl is-enabled sshkit 2>/dev/null || true
    printf 'enabled api:    '
    systemctl is-enabled sshkit-api 2>/dev/null || true
    printf 'config:         %s\n' "$CONFIG_FILE"
    printf 'listen:         %s\n' "$(read_config_value listen)"
    printf 'api:            127.0.0.1:%s\n' "$api"
    printf 'public:         %s\n' "$public"
    if [ -f "$API_KEY_FILE" ]; then
        printf 'api key:        %s\n' "$(stat -c '%a %U:%G' "$API_KEY_FILE" 2>/dev/null || true)"
        key_size=$(tr -d '[:space:]' < "$API_KEY_FILE" | wc -c | tr -d ' ')
        printf 'key length:     %s characters\n' "$key_size"
    else
        printf 'api key:        missing\n'
    fi
    if [ -f "$JOIN_TOKEN_FILE" ]; then
        printf 'join token:     %s (%s chars)\n' \
            "$(stat -c '%a %U:%G' "$JOIN_TOKEN_FILE" 2>/dev/null || true)" \
            "$(tr -d '[:space:]' < "$JOIN_TOKEN_FILE" | wc -c | tr -d ' ')"
    else
        printf 'join token:     missing (run --update)\n'
    fi
    if [ -f "$NODES_FILE" ]; then
        printf 'nodes:          %s registered\n' \
            "$(awk 'BEGIN { FS = "\t" } NF == 4 && $0 !~ /^#/ { count++ } END { print count + 0 }' "$NODES_FILE")"
    else
        printf 'nodes:          0 registered\n'
    fi
    if wait_for_health "$port" 2; then
        ok "router health on 127.0.0.1:${port}/healthz"
    else
        warn "router health check failed on port ${port}"
    fi
    if wait_for_port "$api" 2; then
        ok "API port open on 127.0.0.1:${api}"
    else
        warn "API port closed on 127.0.0.1:${api}"
    fi
    printf 'routes:\n'
    "$BIN" route list --config "$CONFIG_FILE" 2>/dev/null || true
    printf 'nodes:\n'
    "$BIN" node list 2>/dev/null || true
}

do_probe() {
    local public key auth_user auth_pass
    public=$(read_config_value public_url)
    key=$(tr -d '[:space:]' < "$API_KEY_FILE" 2>/dev/null || true)
    auth_user=$(read_config_value auth_user)
    auth_pass=$(read_config_value auth_pass)
    [ -n "$key" ] || die "API key file is missing: $API_KEY_FILE"
    log "probing local router"
    curl -fsS --max-time 5 "http://127.0.0.1:${PORT}/healthz" && printf '\n' || warn "local router health failed"
    log "probing local API with and without the key"
    curl -fsS --max-time 8 -H "Authorization: Bearer ${key}" \
        "http://127.0.0.1:${API_PORT}/api/help" | head -n 3 || warn "local API auth failed"
    local noauth
    noauth=$(curl -s -o /dev/null -w '%{http_code}' --max-time 5 \
        "http://127.0.0.1:${API_PORT}/api/help" 2>/dev/null || true)
    [ "$noauth" = "401" ] && ok "API rejects requests without a key" || warn "API returned ${noauth} without a key"
    if [ -n "$public" ]; then
        log "probing public URL"
        curl -fsS --max-time 10 "${public}/healthz" && printf '\n' || warn "public health failed"
    fi
    "$BIN" doctor --config "$CONFIG_FILE" || true
}

print_plan() {
    printf 'sshkit dry-run\n'
    printf '  action:        %s\n' "$ACTION"
    printf '  public URL:    %s\n' "${PUBLIC_URL:-<existing or required>}"
    printf '  router port:   %s\n' "$PORT"
    printf '  API port:      %s\n' "$API_PORT"
    printf '  portal auth:   user %s\n' "$AUTH_USER"
    printf '  install:       %s\n' "$BIN"
    printf '  services:      %s\n' "$ROUTER_UNIT"
    printf '                 %s\n' "$API_UNIT"
    printf '  config:        %s\n' "$CONFIG_FILE"
    printf '  API key:       %s\n' "$API_KEY_FILE"
    printf '  join token:    %s\n' "$JOIN_TOKEN_FILE"
    printf '  nodes file:    %s\n' "$NODES_FILE"
    printf '  invite:        %s\n' "$INVITE_FILE"
    printf '  packages:      ca-certificates curl tar\n'
    printf '  build:         prebuilt if available, otherwise rustc\n'
    printf '  SSH/WS bridge: none (port 22 untouched)\n'
}

do_update() {
    [ -f "$CONFIG_FILE" ] || die "no existing config; run the installer first"
    ensure_service_user
    ensure_dirs
    log "updating sshkitd"
    write_api_key
    write_join_token
    write_nodes_registry
    install_binary
    write_config
    write_units
    start_services
    cleanup_legacy
    write_invite
    public_health || true
    ok "update complete"
    printf '\nAPI key (also saved in %s):\n%s\n\n' "$INVITE_FILE" "$C_API_KEY"
}

install_all() {
    log "sshkit installer ${VERSION}"
    check_platform
    install_base_packages
    ensure_service_user
    ensure_dirs
    write_api_key
    write_join_token
    write_nodes_registry
    write_config
    configure_firewall
    install_binary
    write_units
    start_services
    cleanup_legacy
    write_invite
    public_health || true
    print_summary
}

uninstall_sshkit() {
    [ "$ASSUME_YES" = 1 ] || {
        printf 'Remove sshkit services and binary? Config is kept unless --purge. [y/N] '
        read -r answer
        case "$answer" in y|Y|yes|YES) ;; *) die "cancelled" ;; esac
    }
    log "stopping and disabling services"
    systemctl disable --now sshkit sshkit-api >/dev/null 2>&1 || true
    rm -f "$ROUTER_UNIT" "$API_UNIT"
    systemctl daemon-reload || true
    if command_exists ufw && ufw status 2>/dev/null | grep -q 'Status: active'; then
        ufw delete allow "${PORT}/tcp" >/dev/null 2>&1 || true
    fi
    if command_exists firewall-cmd && systemctl is-active --quiet firewalld 2>/dev/null; then
        firewall-cmd --permanent --remove-port="${PORT}/tcp" >/dev/null 2>&1 || true
        firewall-cmd --reload >/dev/null 2>&1 || true
    fi
    rm -f "$BIN" "$CLI_LINK"
    if [ "$PURGE" = 1 ]; then
        log "purging configuration, API key, join token, nodes registry and logs"
        rm -rf "$CONFIG_DIR" "$DATA_DIR" "$LOG_DIR" "$INVITE_FILE"
        if id -u "$SERVICE_USER" >/dev/null 2>&1; then
            userdel "$SERVICE_USER" >/dev/null 2>&1 || true
        fi
        if getent group "$SERVICE_USER" >/dev/null 2>&1; then
            groupdel "$SERVICE_USER" >/dev/null 2>&1 || true
        fi
    fi
    ok "sshkit removed; port 22 and sshd were not modified"
}

main() {
    parse_args "$@"
    case "$ACTION" in
        install)
            if [ "$DRY_RUN" = 1 ]; then print_plan; exit 0; fi
            require_root
            [ -n "$PUBLIC_URL" ] || die "--url is required (try --help)"
            validate_app_port "$PORT"
            validate_app_port "$API_PORT"
            [ "$PORT" != "$API_PORT" ] || die "router port and API port must differ"
            TMP_DIR=$(mktemp -d /tmp/sshkit-setup.XXXXXX)
            trap 'rm -rf "${TMP_DIR:-}"' EXIT
            SCRIPT_DIR=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" >/dev/null 2>&1 && pwd || printf '%s' "$PWD")
            install_all
            ;;
        update)
            if [ "$DRY_RUN" = 1 ]; then print_plan; exit 0; fi
            require_root
            check_platform
            TMP_DIR=$(mktemp -d /tmp/sshkit-update.XXXXXX)
            trap 'rm -rf "${TMP_DIR:-}"' EXIT
            SCRIPT_DIR=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" >/dev/null 2>&1 && pwd || printf '%s' "$PWD")
            do_update
            ;;
        status)
            require_root
            print_status
            ;;
        probe)
            require_root
            PORT=$(read_config_value listen)
            PORT="${PORT##*:}"
            PORT="${PORT:-$DEFAULT_PORT}"
            API_PORT=$(read_config_value api_port)
            API_PORT="${API_PORT:-$DEFAULT_API_PORT}"
            do_probe
            ;;
        uninstall)
            require_root
            PORT=$(read_config_value listen)
            PORT="${PORT##*:}"
            PORT="${PORT:-$DEFAULT_PORT}"
            API_PORT=$(read_config_value api_port)
            API_PORT="${API_PORT:-$DEFAULT_API_PORT}"
            uninstall_sshkit
            ;;
        *)
            die "unknown action: $ACTION"
            ;;
    esac
}

main "$@"
