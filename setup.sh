#!/usr/bin/env bash
# sshkit installer: persistent SSH access + single-port Rust router.
#
# Supported: Ubuntu / Debian with systemd, root.
# Usage:
#   sudo bash setup.sh --url https://app.example.net --pubkey 'ssh-ed25519 AAAA...'
#   sudo bash setup.sh --update
#   sudo bash setup.sh --status
#   sudo bash setup.sh --uninstall [--purge]
set -Eeuo pipefail
umask 027

VERSION="1.0.2"
REPO="JamalMellouki/setupssh"
REPO_URL="https://github.com/${REPO}"
RAW_URL="https://raw.githubusercontent.com/${REPO}/main"
RELEASE_URL="${REPO_URL}/releases/latest/download"
CONFIG_DIR="/etc/sshkit"
DATA_DIR="/var/lib/sshkit"
CONFIG_FILE="${CONFIG_DIR}/config.conf"
ROUTES_FILE="${CONFIG_DIR}/routes.conf"
TOKEN_FILE="${CONFIG_DIR}/ws.token"
BIN="/usr/local/bin/sshkitd"
CLI_LINK="/usr/local/bin/sshkit"
UNIT_FILE="/etc/systemd/system/sshkit.service"
SERVICE_USER="sshkit"
DEFAULT_PORT="18080"
SSHD_DROPIN="/etc/ssh/sshd_config.d/00-sshkit.conf"
SSHD_DROPIN_OLD="/etc/ssh/sshd_config.d/99-sshkit.conf"
ACCESS_DIR="/root/sshkit-access"
INVITE_FILE="/root/sshkit-invite.txt"

PUBLIC_URL=""
PUBKEY=""
PUBKEY_FILE=""
SSH_USER="root"
SSH_USER_SET=0
SSH_PORT="22"
SSH_PORT_SET=0
SSH_PUBLIC_PORT=""
SSH_PUBLIC_HOST=""
PORT="${DEFAULT_PORT}"
PORT_SET=0
TOKEN=""
ROTATE_TOKEN=0
NO_AUTH=0
AUTH_USER="admin"
AUTH_USER_SET=0
AUTH_PASS=""
GENERATE_KEY=0
NO_DIRECT=0
KEEP_PASSWORD_AUTH=0
DRY_RUN=0
ASSUME_YES=0
ACTION="install"
PURGE=0
FORCE=0
KEY_PATH=""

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

One public HTTPS port for SSH (fallback), HTTP services and a portal.
SSH itself is OpenSSH with key-only authentication; the link is ssh://.

Usage:
  sudo bash setup.sh --url https://app.example.net [options]
  sudo bash setup.sh --update
  sudo bash setup.sh --status
  sudo bash setup.sh --probe
  sudo bash setup.sh --uninstall [--purge]

Options:
  --url URL               public HTTPS URL of this app (required on install)
  --pubkey KEY            SSH public key to authorize (recommended)
  --pubkey-file PATH      read the public key from a file
  --generate-key          generate a new key pair and print an invite
  --ssh-user USER         SSH account (default: root)
  --ssh-port PORT         sshd port on the VM (default: 22)
  --ssh-public-port PORT  port used in the ssh:// link (default: --ssh-port)
  --ssh-public-host HOST  host used in the ssh:// link (default: public IP)
  --port PORT             router port (default: ${DEFAULT_PORT})
  --token TOKEN           fixed WebSocket token (default: random)
  --rotate-token          create a new WebSocket token
  --no-auth               disable Basic auth on the portal/routes
  --auth-user USER        portal user (default: admin)
  --auth-pass PASS        portal password (default: random)
  --keep-password-auth    do not disable sshd password authentication
  --no-direct             do not open/print a direct public SSH link
  --dry-run               print the plan and exit without changes
  --yes, -y               assume yes for destructive actions
  --force                 allow unsupported distro / replace files
  --uninstall             remove the service (keeps config unless --purge)
  --purge                 with --uninstall, remove config, keys and user
  --update                replace the binary and restart, keeping config
  --status                show service, health and access information
  --probe                 probe the running router and public URL
  --version               print the installer version
  --help                  show this help

Examples:
  curl -fsSL ${RAW_URL}/setup.sh | sudo bash -s -- \\
    --url 'https://app.example.net' --pubkey 'ssh-ed25519 AAAA...'

  ssh root@app.example.net
  sshkit route add files 8081
EOF
}

parse_args() {
    while [ $# -gt 0 ]; do
        case "$1" in
            --url) PUBLIC_URL="${2:-}"; shift 2 ;;
            --pubkey) PUBKEY="${2:-}"; shift 2 ;;
            --pubkey-file) PUBKEY_FILE="${2:-}"; shift 2 ;;
            --generate-key) GENERATE_KEY=1; shift ;;
            --ssh-user) SSH_USER="${2:-}"; SSH_USER_SET=1; shift 2 ;;
            --ssh-port) SSH_PORT="${2:-}"; SSH_PORT_SET=1; shift 2 ;;
            --ssh-public-port) SSH_PUBLIC_PORT="${2:-}"; shift 2 ;;
            --ssh-public-host) SSH_PUBLIC_HOST="${2:-}"; shift 2 ;;
            --port) PORT="${2:-}"; PORT_SET=1; shift 2 ;;
            --token) TOKEN="${2:-}"; shift 2 ;;
            --rotate-token) ROTATE_TOKEN=1; shift ;;
            --no-auth) NO_AUTH=1; shift ;;
            --auth-user) AUTH_USER="${2:-}"; AUTH_USER_SET=1; shift 2 ;;
            --auth-pass) AUTH_PASS="${2:-}"; shift 2 ;;
            --keep-password-auth) KEEP_PASSWORD_AUTH=1; shift ;;
            --no-direct) NO_DIRECT=1; shift ;;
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

is_private_ipv4() {
    case "$1" in
        10.*|127.*|169.254.*|192.168.*|0.*) return 0 ;;
        172.1[6-9].*|172.2[0-9].*|172.3[01].*) return 0 ;;
    esac
    return 1
}

public_ip() {
    local value url
    # A globally routed address configured on the VM is the best candidate:
    # it is the address the platform is actually attached to.
    if command_exists ip; then
        while IFS= read -r value; do
            [ -n "$value" ] || continue
            is_private_ipv4 "$value" && continue
            printf '%s\n' "$value"
            return 0
        done < <(ip -4 -o addr show scope global 2>/dev/null | awk '{split($4,a,"/"); print a[1]}')
    fi
    for url in "https://api.ipify.org" "https://ifconfig.me/ip" "https://icanhazip.com"; do
        if value=$(curl -4 -fsS --max-time 6 "$url" 2>/dev/null); then
            value=$(printf '%s' "$value" | tr -d '[:space:]')
            if [ -n "$value" ] && ! is_private_ipv4 "$value"; then
                printf '%s\n' "$value"
                return 0
            fi
        fi
    done
    # IPv6 is a valid fallback when the VM has no public IPv4.
    if command_exists ip; then
        value=$(ip -6 -o addr show scope global 2>/dev/null | awk '{split($4,a,"/"); print a[1]; exit}')
        case "$value" in
            2*|3*) printf '%s\n' "$value"; return 0 ;;
        esac
    fi
    for url in "https://api64.ipify.org" "https://ifconfig.co/ip"; do
        if value=$(curl -6 -fsS --max-time 6 "$url" 2>/dev/null); then
            value=$(printf '%s' "$value" | tr -d '[:space:]')
            case "$value" in
                *:*) printf '%s\n' "$value"; return 0 ;;
            esac
        fi
    done
    return 1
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
    apt_install openssh-server openssh-client ca-certificates curl tar
    if ! command_exists ssh-keygen; then
        apt_install openssh-client
    fi
}

detect_ssh_service() {
    if systemctl list-unit-files --type=service --no-legend 2>/dev/null | awk '{print $1}' | grep -qx 'ssh.service'; then
        printf 'ssh\n'
    elif systemctl list-unit-files --type=service --no-legend 2>/dev/null | awk '{print $1}' | grep -qx 'sshd.service'; then
        printf 'sshd\n'
    else
        printf 'ssh\n'
    fi
}

detect_ssh_port() {
    local port=""
    if command_exists sshd; then
        port=$(sshd -T 2>/dev/null | awk '$1 == "port" {print $2; exit}')
    fi
    case "$port" in
        ''|*[!0-9]*) port=22 ;;
    esac
    printf '%s\n' "$port"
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

ensure_dirs() {
    install -d -m 755 /usr/local/bin
    install -d -m 750 -o root -g "$SERVICE_USER" "$CONFIG_DIR"
    install -d -m 750 -o "$SERVICE_USER" -g "$SERVICE_USER" "$DATA_DIR"
    install -d -m 700 /root/.ssh
    install -d -m 700 -o root -g root "$ACCESS_DIR"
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

validate_pubkey() {
    local key="$1"
    [ -n "$key" ] || die "public key is empty"
    printf '%s\n' "$key" | grep -Eq '^(ssh-ed25519|ssh-rsa|ssh-dss|ecdsa-sha2-[^ ]+|sk-ssh-ed25519@openssh.com|sk-ecdsa-sha2-nistp256@openssh.com)[[:space:]]+[A-Za-z0-9+/=]+' \
        || die "invalid SSH public key (expected 'ssh-ed25519 AAAA... comment')"
    if printf '%s\n' "$key" | grep -q '[[:cntrl:]]'; then
        die "invalid control character in public key"
    fi
}

prepare_key() {
    if [ -n "$PUBKEY_FILE" ]; then
        [ -r "$PUBKEY_FILE" ] || die "cannot read public key file: $PUBKEY_FILE"
        PUBKEY=$(tr -d '\r' < "$PUBKEY_FILE" | head -n 1)
    fi
    if [ -n "$PUBKEY" ]; then
        validate_pubkey "$PUBKEY"
        return 0
    fi

    # No key supplied: reuse an earlier sshkit-generated key or make one.
    if [ -f "${ACCESS_DIR}/id_ed25519" ] && [ -f "${ACCESS_DIR}/id_ed25519.pub" ] && [ "$GENERATE_KEY" != 1 ]; then
        KEY_PATH="${ACCESS_DIR}/id_ed25519"
        PUBKEY=$(cat "${ACCESS_DIR}/id_ed25519.pub")
        validate_pubkey "$PUBKEY"
        ok "reusing access key ${KEY_PATH}"
        return 0
    fi

    log "generating a new ed25519 access key"
    if [ -f "${ACCESS_DIR}/id_ed25519" ]; then
        mv "${ACCESS_DIR}/id_ed25519" "${ACCESS_DIR}/id_ed25519.bak.$(date +%s)"
        mv "${ACCESS_DIR}/id_ed25519.pub" "${ACCESS_DIR}/id_ed25519.pub.bak.$(date +%s)"
    fi
    ssh-keygen -q -t ed25519 -N '' -C "sshkit ${SSH_USER}@$(hostname)" -f "${ACCESS_DIR}/id_ed25519"
    chmod 600 "${ACCESS_DIR}/id_ed25519"
    chmod 644 "${ACCESS_DIR}/id_ed25519.pub"
    KEY_PATH="${ACCESS_DIR}/id_ed25519"
    PUBKEY=$(cat "${ACCESS_DIR}/id_ed25519.pub")
    validate_pubkey "$PUBKEY"
}

ssh_home() {
    local home
    home=$(getent passwd "$SSH_USER" | cut -d: -f6)
    [ -n "$home" ] || die "SSH user '${SSH_USER}' does not exist"
    printf '%s\n' "$home"
}

ssh_group() {
    id -gn "$SSH_USER"
}

install_authorized_key() {
    local home group key_words line auth
    id -u "$SSH_USER" >/dev/null 2>&1 || die "SSH user '${SSH_USER}' does not exist"
    home=$(ssh_home)
    group=$(ssh_group)
    install -d -m 700 -o "$SSH_USER" -g "$group" "${home}/.ssh"
    auth="${home}/.ssh/authorized_keys"
    touch "$auth"
    chown "$SSH_USER:$group" "$auth"
    chmod 600 "$auth"
    key_words=$(printf '%s\n' "$PUBKEY" | awk '{print $1" "$2}')
    line="${key_words} sshkit-managed"
    if awk '{print $1" "$2}' "$auth" | grep -Fxq "$key_words"; then
        ok "public key already authorized for ${SSH_USER}"
    else
        printf '%s\n' "$line" >> "$auth"
        ok "public key authorized for ${SSH_USER}"
    fi
    # Deduplicate only sshkit-managed lines; leave every other key untouched.
    awk '{
        key=$1" "$2
        if ($3 == "sshkit-managed" && seen[key]++) next
        print
    }' "$auth" > "${auth}.sshkit.tmp"
    mv "${auth}.sshkit.tmp" "$auth"
    chown "$SSH_USER:$group" "$auth"
    chmod 600 "$auth"
}

backup_sshd_config() {
    install -d -m 700 "${CONFIG_DIR}/backup"
    if [ -f /etc/ssh/sshd_config ] && [ ! -f "${CONFIG_DIR}/backup/sshd_config.orig" ]; then
        cp -a /etc/ssh/sshd_config "${CONFIG_DIR}/backup/sshd_config.orig"
    fi
}

ensure_sshd_include() {
    local main=/etc/ssh/sshd_config
    [ -f "$main" ] || die "$main is missing"
    if ! grep -Eq '^[[:space:]]*Include[[:space:]]+/etc/ssh/sshd_config\.d/\*\.conf' "$main"; then
        backup_sshd_config
        {
            printf '# Added by sshkit setup: load /etc/ssh/sshd_config.d/*.conf first.\n'
            printf 'Include /etc/ssh/sshd_config.d/*.conf\n'
            cat "$main"
        } > "${main}.sshkit.tmp"
        mv "${main}.sshkit.tmp" "$main"
        chmod 644 "$main"
    fi
}

configure_sshd() {
    log "configuring OpenSSH (key authentication)"
    ensure_sshd_include
    install -d -m 755 /etc/ssh/sshd_config.d
    rm -f "$SSHD_DROPIN_OLD"
    backup_sshd_config
    ssh-keygen -A >/dev/null 2>&1 || true

    {
        echo "# Managed by sshkit setup.sh. Do not edit by hand."
        echo "PubkeyAuthentication yes"
        echo "AuthorizedKeysFile .ssh/authorized_keys"
        echo "PermitEmptyPasswords no"
        if [ "$KEEP_PASSWORD_AUTH" = 1 ]; then
            echo "PasswordAuthentication yes"
        else
            echo "PasswordAuthentication no"
            echo "KbdInteractiveAuthentication no"
        fi
        if [ "$SSH_USER" = "root" ]; then
            echo "PermitRootLogin prohibit-password"
        else
            echo "PermitRootLogin no"
        fi
        echo "AllowTcpForwarding yes"
        echo "GatewayPorts no"
        echo "X11Forwarding no"
        echo "ClientAliveInterval 30"
        echo "ClientAliveCountMax 3"
        echo "MaxAuthTries 4"
        echo "UseDNS no"
        echo "Port ${SSH_PORT}"
    } > "$SSHD_DROPIN"
    chmod 644 "$SSHD_DROPIN"

    if ! sshd -t 2>"${CONFIG_DIR}/sshd-test.err"; then
        rm -f "$SSHD_DROPIN"
        cat "${CONFIG_DIR}/sshd-test.err" >&2 || true
        die "sshd configuration test failed; drop-in removed"
    fi
    if ! sshd -T 2>/dev/null | grep -qx "port ${SSH_PORT}"; then
        warn "sshd does not report port ${SSH_PORT}; another config may override the drop-in"
    fi
    ok "sshd configuration valid"

    if ! systemctl restart "$SSH_SERVICE"; then
        rm -f "$SSHD_DROPIN"
        systemctl restart "$SSH_SERVICE" || true
        die "could not restart ${SSH_SERVICE}; drop-in removed. Check: journalctl -u ${SSH_SERVICE}"
    fi
    systemctl enable "$SSH_SERVICE" >/dev/null 2>&1 || true
    if ! wait_for_port "$SSH_PORT" 20; then
        die "sshd is not listening on port ${SSH_PORT}"
    fi
    ok "sshd active on port ${SSH_PORT} (${SSH_SERVICE})"
}

configure_firewall() {
    if command_exists ufw && ufw status 2>/dev/null | grep -q 'Status: active'; then
        log "opening firewall ports with ufw"
        ufw allow "${SSH_PORT}/tcp" >/dev/null 2>&1 || true
        ufw allow "${PORT}/tcp" >/dev/null 2>&1 || true
    fi
    if command_exists firewall-cmd && systemctl is-active --quiet firewalld 2>/dev/null; then
        log "opening firewall ports with firewalld"
        firewall-cmd --permanent --add-port="${SSH_PORT}/tcp" >/dev/null 2>&1 || true
        firewall-cmd --permanent --add-port="${PORT}/tcp" >/dev/null 2>&1 || true
        firewall-cmd --reload >/dev/null 2>&1 || true
    fi
}

fetch_binary() {
    local out="$1" arch url src tmp_repo
    arch=$(arch_name)
    url="${RELEASE_URL}/sshkitd-${arch}"
    log "looking for a prebuilt binary (${arch})" >&2
    if curl -fsSL --retry 2 --max-time 40 "$url" -o "$out" 2>/dev/null; then
        if [ "$(head -c 4 "$out" | od -An -tx1 | tr -d ' \n')" = "7f454c46" ]; then
            chmod 755 "$out"
            if "$out" --version >/dev/null 2>&1; then
                ok "downloaded ${url}" >&2
                printf '%s\n' "$out"
                return 0
            fi
        fi
    fi

    warn "prebuilt binary unavailable; building from source (one-time)"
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
    if [ -x "$BIN" ]; then
        cp -a "$BIN" "${BIN}.bak"
    fi
    install -m 755 -o root -g root "$tmp_bin" "$BIN"
    ln -sf "$BIN" "$CLI_LINK"
    "$BIN" selftest >/dev/null
    ok "installed ${BIN}"
}

write_token() {
    local current=""
    if [ -r "$TOKEN_FILE" ]; then
        current=$(tr -d '[:space:]' < "$TOKEN_FILE" || true)
    fi
    if [ -n "$TOKEN" ]; then
        c_token="$TOKEN"
    elif [ "$ROTATE_TOKEN" = 1 ] || [ -z "$current" ]; then
        c_token=$(rand_hex 32)
    else
        c_token="$current"
    fi
    printf '%s' "$c_token" | grep -Eq '^[A-Za-z0-9._~-]{16,}$' \
        || die "WebSocket token must be at least 16 characters (letters, digits, . _ ~ -)"
    local tmp
    tmp=$(mktemp "${CONFIG_DIR}/.ws.token.XXXXXX")
    printf '%s\n' "$c_token" > "$tmp"
    chown root:"$SERVICE_USER" "$tmp"
    chmod 640 "$tmp"
    mv "$tmp" "$TOKEN_FILE"
}

write_config() {
    local auth_pass="$AUTH_PASS" public="${PUBLIC_URL}" ssh_public_host="$SSH_PUBLIC_HOST"
    local ssh_public_port="${SSH_PUBLIC_PORT:-$SSH_PORT}"
    if [ -z "$public" ] && [ -r "$CONFIG_FILE" ]; then
        public=$(read_config_value public_url)
    fi
    [ -n "$public" ] || die "--url is required (e.g. --url https://app.example.net)"
    public=$(normalize_url "$public")
    case "$public" in
        https://*|http://*) ;;
        *) die "public URL must start with https:// or http://" ;;
    esac
    if [ -z "$ssh_public_host" ] && [ -r "$CONFIG_FILE" ]; then
        ssh_public_host=$(read_config_value ssh_public_host)
    fi
    if [ -z "$SSH_PUBLIC_PORT" ] && [ -r "$CONFIG_FILE" ]; then
        local saved_port
        saved_port=$(read_config_value ssh_public_port)
        [ -n "$saved_port" ] && ssh_public_port="$saved_port"
    fi
    if [ -z "$AUTH_PASS" ] && [ "$AUTH_USER_SET" != 1 ] && [ -r "$CONFIG_FILE" ]; then
        local saved_user
        saved_user=$(read_config_value auth_user)
        [ -n "$saved_user" ] && AUTH_USER="$saved_user"
    fi
    if [ "$NO_DIRECT" != 1 ] && [ -z "$ssh_public_host" ]; then
        ssh_public_host=$(public_ip || true)
    fi
    if [ "$NO_AUTH" = 1 ]; then
        auth_pass=""
    elif [ -z "$auth_pass" ] && [ -r "$CONFIG_FILE" ]; then
        auth_pass=$(read_config_value auth_pass)
    fi
    if [ "$NO_AUTH" != 1 ] && [ -z "$auth_pass" ]; then
        auth_pass=$(rand_hex 12)
    fi

    write_token

    {
        echo "# sshkit configuration. Managed by setup.sh; safe to edit by hand."
        echo "listen = 0.0.0.0:${PORT}"
        echo "public_url = ${public}"
        echo "token_file = ${TOKEN_FILE}"
        echo "routes_file = ${ROUTES_FILE}"
        echo "portal_title = sshkit"
        echo "auth_user = ${AUTH_USER}"
        echo "auth_pass = ${auth_pass}"
        echo "ssh_path = /ssh"
        echo "ssh_target = 127.0.0.1:${SSH_PORT}"
        echo "ssh_user = ${SSH_USER}"
        echo "ssh_public_host = ${ssh_public_host}"
        echo "ssh_public_port = ${ssh_public_port}"
        echo "max_conns = 128"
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
    C_AUTH_USER="$AUTH_USER"
    C_AUTH_PASS="$auth_pass"
    C_SSH_PUBLIC_HOST="$ssh_public_host"
    C_SSH_PUBLIC_PORT="$ssh_public_port"
    ok "configuration written to ${CONFIG_FILE}"
}

write_unit() {
    cat > "$UNIT_FILE" <<'EOF'
[Unit]
Description=sshkit single-port router and SSH WebSocket bridge
Documentation=https://github.com/JamalMellouki/setupssh
After=network-online.target ssh.service sshd.service
Wants=network-online.target
StartLimitIntervalSec=0

[Service]
Type=simple
User=sshkit
Group=sshkit
ExecStart=/usr/local/bin/sshkitd serve --config /etc/sshkit/config.conf
ExecReload=/bin/kill -HUP $MAINPID
Restart=always
RestartSec=2
TimeoutStopSec=10
SyslogIdentifier=sshkitd
StandardOutput=journal
StandardError=journal

# Low-resource, low-privilege service.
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
LimitNOFILE=8192
MemoryMax=64M
CPUQuota=50%
ReadWritePaths=/var/lib/sshkit

[Install]
WantedBy=multi-user.target
EOF
    chmod 644 "$UNIT_FILE"
    systemctl daemon-reload
    systemctl enable sshkit >/dev/null 2>&1
    ok "systemd unit installed and enabled"
}

start_service() {
    log "starting sshkit"
    if ! systemctl restart sshkit; then
        warn "could not restart sshkit; last journal lines:"
        journalctl -u sshkit -n 40 --no-pager >&2 || true
        die "sshkit failed to start"
    fi
    if ! wait_for_health "$PORT" 30; then
        warn "service did not become healthy; last journal lines:"
        journalctl -u sshkit -n 40 --no-pager >&2 || true
        systemctl stop sshkit >/dev/null 2>&1 || true
        if [ -x "${BIN}.bak" ]; then
            cp -a "${BIN}.bak" "$BIN"
            systemctl start sshkit >/dev/null 2>&1 || true
            if wait_for_health "$PORT" 10; then
                warn "rolled back to the previous binary"
            fi
        fi
        die "sshkit failed to start"
    fi
    ok "sshkit is healthy on 127.0.0.1:${PORT}"
}

test_ssh_login() {
    local target
    [ -n "$KEY_PATH" ] || return 0
    [ -f "$KEY_PATH" ] || return 0
    target="${SSH_USER}@127.0.0.1"
    if ssh -p "$SSH_PORT" -i "$KEY_PATH" \
        -o BatchMode=yes -o IdentitiesOnly=yes -o StrictHostKeyChecking=no -o UserKnownHostsFile=/dev/null \
        -o ConnectTimeout=8 -o LogLevel=ERROR "$target" true >/dev/null 2>"${TMP_DIR}/ssh-test.err"; then
        ok "local SSH key login works"
    else
        cat "${TMP_DIR}/ssh-test.err" >&2 || true
        warn "local SSH key login failed; direct SSH may not work until sshd accepts the key"
        warn "check: sshd -T | grep -E '^(port|permitrootlogin|passwordauthentication|pubkeyauthentication)'"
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
    local public="${C_PUBLIC_URL:-$PUBLIC_URL}" ssh_host="${C_SSH_PUBLIC_HOST:-$SSH_PUBLIC_HOST}"
    local ssh_port="${C_SSH_PUBLIC_PORT:-${SSH_PUBLIC_PORT:-$SSH_PORT}}"
    local ws_url="" ws_auth_url="" host_display="" host_key_fp="" key_text="" token="" host_key="" client_invite=""
    if [ -n "$public" ]; then
        case "$public" in
            https://*) ws_url="wss://${public#https://}/ssh" ;;
            http://*) ws_url="ws://${public#http://}/ssh" ;;
        esac
    fi
    if [ -n "$ssh_host" ]; then
        host_display="$ssh_host"
        case "$host_display" in
            *:*) host_display="[$host_display]" ;;
        esac
    fi
    if [ -f /etc/ssh/ssh_host_ed25519_key.pub ]; then
        host_key_fp=$(ssh-keygen -lf /etc/ssh/ssh_host_ed25519_key.pub 2>/dev/null | awk '{print $2}' || true)
        host_key=$(cat /etc/ssh/ssh_host_ed25519_key.pub)
    fi
    if [ -n "$KEY_PATH" ] && [ -f "$KEY_PATH" ]; then
        key_text=$(cat "$KEY_PATH")
    fi
    token=$(cat "$TOKEN_FILE" 2>/dev/null || true)
    if [ -n "$token" ] && [ -n "$ws_url" ]; then
        ws_auth_url="${ws_url}/${token}"
        local client_host="${ssh_host:-127.0.0.1}" json
        json=$(printf '{"v":1,"name":"lab","transport":"wss","ssh_host":"%s","ssh_user":"%s","ssh_port":%s,"ws_url":"%s","token":"%s","host_key":"%s","identity_file":"keys/lab_ed25519"}' \
            "$client_host" "$SSH_USER" "$ssh_port" "$ws_auth_url" "$token" "$host_key")
        client_invite=$(printf '%s' "$json" | base64 | tr -d '\n' | tr '+/' '-_' | tr -d '=')
    fi

    {
        echo "sshkit access"
        echo "============="
        echo
        echo "Direct SSH:"
        if [ -n "$host_display" ]; then
            echo "  ssh://${SSH_USER}@${host_display}:${ssh_port}"
            echo
            echo "  ssh -i ./id_ed25519 -p ${ssh_port} ${SSH_USER}@${host_display}"
        else
            echo "  not configured (no public host detected)"
        fi
        echo
        if [ -n "$key_text" ]; then
            echo "Private key (save as id_ed25519, chmod 600):"
            echo "------------------------------------------------------------"
            printf '%s\n' "$key_text"
            echo "------------------------------------------------------------"
        else
            echo "Private key: use the private key that matches the public key you supplied."
        fi
        echo
        if [ -n "$host_key_fp" ]; then
            echo "SSH host key fingerprint (verify on first connect): ${host_key_fp}"
            echo
        fi
        echo "WebSocket fallback:"
        echo "  URL:   ${ws_url:-not configured}"
        echo "  Token: ${token:-not configured}"
        if [ -n "$ws_auth_url" ]; then
            echo "  Path:  ${ws_auth_url}  (works when a proxy strips headers)"
        fi
        if [ -n "$client_invite" ]; then
            echo
            echo "Client invite (sshkit.py):"
            echo "  ${client_invite}"
            echo
            echo "  On a laptop with Python 3 and OpenSSH:"
            echo "    curl -fsSL https://raw.githubusercontent.com/JamalMellouki/setupssh/main/sshkit.py -o sshkit.py"
            echo "    python3 sshkit.py keygen --name lab"
            echo "    # append the printed public key to /root/.ssh/authorized_keys"
            echo "    python3 sshkit.py import --invite '<client invite>'"
            echo "    python3 sshkit.py connect lab"
            echo "  Or save the private key above as keys/lab_ed25519 instead of keygen."
        fi
        echo
        echo "Portal:"
        echo "  URL:  ${public}/"
        if [ -n "${C_AUTH_PASS:-}" ]; then
            echo "  User: ${C_AUTH_USER:-$AUTH_USER}"
            echo "  Pass: ${C_AUTH_PASS}"
        else
            echo "  no Basic auth"
        fi
        echo
        echo "Router:"
        echo "  sshkit route add NAME PORT [--path /r/NAME/] [--no-ws] [--keep-prefix]"
        echo "  sshkit route list"
        echo "  sshkit status"
        echo "  sshkit doctor"
        echo
        echo "The direct SSH link only works if the VM has a public TCP port."
        echo "If it times out, use the WebSocket fallback or the browser terminal."
    } > "$INVITE_FILE"
    chmod 600 "$INVITE_FILE"
    chown root:root "$INVITE_FILE"
    ok "invite written to ${INVITE_FILE}"
}

print_summary() {
    local public="${C_PUBLIC_URL:-$PUBLIC_URL}"
    local ssh_host="${C_SSH_PUBLIC_HOST:-$SSH_PUBLIC_HOST}"
    local ssh_port="${C_SSH_PUBLIC_PORT:-${SSH_PUBLIC_PORT:-$SSH_PORT}}"
    local host_display="$ssh_host"
    [ -n "$host_display" ] || host_display="<public-host>"
    case "$host_display" in *:*) host_display="[$host_display]" ;; esac
    printf '\n%s============================================================%s\n' "$C_BOLD" "$C_RESET"
    printf '%s sshkit installed%s\n' "$C_BOLD$C_GREEN" "$C_RESET"
    printf '%s============================================================%s\n' "$C_BOLD" "$C_RESET"
    printf 'Direct SSH:   ssh://%s@%s:%s\n' "$SSH_USER" "$host_display" "$ssh_port"
    printf 'Invite file:  %s\n' "$INVITE_FILE"
    printf 'App URL:      %s/\n' "$public"
    printf 'Portal user:  %s\n' "${C_AUTH_USER:-$AUTH_USER}"
    if [ -n "${C_AUTH_PASS:-}" ]; then
        printf 'Portal pass:  %s\n' "$C_AUTH_PASS"
    else
        printf 'Portal auth:  disabled\n'
    fi
    printf 'Service:      systemctl status sshkit\n'
    printf 'Routes:       sshkit route add NAME PORT\n'
    printf 'Persistence:  enabled (sshkit + %s)\n' "$SSH_SERVICE"
    printf '%s------------------------------------------------------------%s\n' "$C_DIM" "$C_RESET"
    printf 'Copy the key and link from:\n  cat %s\n' "$INVITE_FILE"
    printf 'Then test from your phone or laptop:\n'
    printf '  ssh -i ./id_ed25519 -p %s %s@%s\n' "$ssh_port" "$SSH_USER" "$host_display"
    printf '%s------------------------------------------------------------%s\n' "$C_DIM" "$C_RESET"
    printf 'If direct SSH times out, the VM has no public TCP port.\n'
    printf 'Use the WebSocket fallback or the platform browser terminal.\n'
    printf '%s============================================================%s\n\n' "$C_BOLD" "$C_RESET"
}

print_status() {
    local port public ssh_url
    port=$(read_config_value listen | sed 's/.*://')
    port="${port:-$PORT}"
    public=$(read_config_value public_url)
    ssh_url=""
    if [ -x "$BIN" ]; then
        ssh_url=$("$BIN" invite 2>/dev/null | awk '/^  ssh:\/\// {print $1; exit}' || true)
    fi
    printf 'service:     '
    systemctl is-active sshkit 2>/dev/null || true
    printf 'enabled:     '
    systemctl is-enabled sshkit 2>/dev/null || true
    printf 'config:      %s\n' "$CONFIG_FILE"
    printf 'listen:      %s\n' "$(read_config_value listen)"
    printf 'public:      %s\n' "$public"
    if [ -n "$ssh_url" ]; then printf '%s\n' "$ssh_url"; fi
    if wait_for_health "$port" 2; then
        ok "health on 127.0.0.1:${port}/healthz"
    else
        warn "health check failed on port ${port}"
    fi
    if [ -f "$INVITE_FILE" ]; then
        printf 'invite:      %s\n' "$INVITE_FILE"
    fi
    printf 'routes:\n'
    "$BIN" route list --config "$CONFIG_FILE" 2>/dev/null || true
}

uninstall_sshkit() {
    [ "$ASSUME_YES" = 1 ] || {
        printf 'Remove sshkit service and binary? Config is kept unless --purge. [y/N] '
        read -r answer
        case "$answer" in y|Y|yes|YES) ;; *) die "cancelled" ;; esac
    }
    log "stopping sshkit"
    systemctl disable --now sshkit >/dev/null 2>&1 || true
    rm -f "$UNIT_FILE"
    systemctl daemon-reload || true

    if [ -f "$SSHD_DROPIN" ] || [ -f "$SSHD_DROPIN_OLD" ]; then
        log "removing sshkit sshd drop-in"
        rm -f "$SSHD_DROPIN" "$SSHD_DROPIN_OLD"
        if sshd -t 2>/dev/null; then
            systemctl restart "$SSH_SERVICE" >/dev/null 2>&1 || true
        else
            warn "sshd config test failed after removing the drop-in; leaving sshd untouched"
        fi
    fi

    if [ -n "$SSH_USER" ] && id -u "$SSH_USER" >/dev/null 2>&1; then
        local home auth
        home=$(ssh_home)
        auth="${home}/.ssh/authorized_keys"
        if [ -f "$auth" ]; then
            awk '$3 != "sshkit-managed"' "$auth" > "${auth}.sshkit.tmp"
            mv "${auth}.sshkit.tmp" "$auth"
            chown "$SSH_USER:$(ssh_group)" "$auth" 2>/dev/null || true
            chmod 600 "$auth"
        fi
    fi

    if command_exists ufw && ufw status 2>/dev/null | grep -q 'Status: active'; then
        ufw delete allow "${PORT}/tcp" >/dev/null 2>&1 || true
    fi

    rm -f "$BIN" "$CLI_LINK" "${BIN}.bak"
    if [ "$PURGE" = 1 ]; then
        log "purging configuration, keys and access files"
        rm -rf "$CONFIG_DIR" "$DATA_DIR" "$ACCESS_DIR" "$INVITE_FILE"
        if id -u "$SERVICE_USER" >/dev/null 2>&1; then
            userdel "$SERVICE_USER" >/dev/null 2>&1 || true
        fi
        if getent group "$SERVICE_USER" >/dev/null 2>&1; then
            groupdel "$SERVICE_USER" >/dev/null 2>&1 || true
        fi
    fi
    ok "sshkit removed"
}

do_update() {
    [ -f "$CONFIG_FILE" ] || die "no existing config; run the installer first"
    if [ "$PORT_SET" != 1 ]; then
        PORT=$(read_config_value listen | sed 's/.*://')
        PORT="${PORT:-$DEFAULT_PORT}"
    fi
    if [ "$SSH_USER_SET" != 1 ]; then
        SSH_USER=$(read_config_value ssh_user)
        SSH_USER="${SSH_USER:-root}"
    fi
    if [ "$SSH_PORT_SET" != 1 ]; then
        SSH_PORT=$(read_config_value ssh_target | sed 's/.*://')
        SSH_PORT="${SSH_PORT:-22}"
    fi
    if [ -z "$PUBLIC_URL" ]; then
        PUBLIC_URL=$(read_config_value public_url)
    fi
    [ -n "$PUBLIC_URL" ] || die "cannot read public_url from ${CONFIG_FILE}; pass --url"
    if [ -f "${ACCESS_DIR}/id_ed25519" ]; then
        KEY_PATH="${ACCESS_DIR}/id_ed25519"
    fi
    log "updating sshkitd"
    install_binary
    write_config
    configure_firewall
    write_unit
    start_service
    public_health || true
    write_invite
    ok "update complete"
}

install_all() {
    log "sshkit installer ${VERSION}"
    [ "$FORCE" = 1 ] || check_platform
    install_base_packages
    if [ "$SSH_USER_SET" != 1 ] && [ -r "$CONFIG_FILE" ]; then
        SSH_USER=$(read_config_value ssh_user)
        SSH_USER="${SSH_USER:-root}"
    fi
    if [ "$SSH_PORT_SET" != 1 ]; then
        SSH_PORT=$(detect_ssh_port)
    fi
    SSH_SERVICE=$(detect_ssh_service)
    ensure_service_user
    ensure_dirs
    if ! systemctl is-active --quiet sshkit 2>/dev/null && port_in_use "$PORT"; then
        die "port ${PORT} is already in use. Stop that process, or choose a free --port and point the platform proxy at it. If it is your app, move it to another local port and add: sshkit route add app <port>"
    fi
    prepare_key
    install_authorized_key
    configure_sshd
    configure_firewall
    install_binary
    write_config
    write_unit
    start_service
    write_invite
    test_ssh_login
    public_health || true
    print_summary
}

do_probe() {
    PORT=$(read_config_value listen | sed 's/.*://')
    PORT="${PORT:-$DEFAULT_PORT}"
    [ -x "$BIN" ] || die "sshkitd is not installed"
    log "probing local router"
    "$BIN" probe --config "$CONFIG_FILE" --port "$PORT" || warn "local WebSocket probe failed"
    local public
    public=$(read_config_value public_url)
    if [ -n "$public" ]; then
        log "probing public URL"
        curl -fsS --max-time 10 "${public}/healthz" && printf '\n' || warn "public health failed"
    fi
    "$BIN" doctor --config "$CONFIG_FILE" || true
}

print_plan() {
    printf 'sshkit dry-run\n'
    printf '  action:        %s\n' "$ACTION"
    printf '  public URL:    %s\n' "${PUBLIC_URL:-<required>}"
    printf '  router port:   %s\n' "$PORT"
    printf '  SSH user:      %s\n' "$SSH_USER"
    printf '  sshd port:     %s\n' "$SSH_PORT"
    printf '  direct link:   %s\n' "$([ "$NO_DIRECT" = 1 ] && echo disabled || echo "ssh://${SSH_USER}@${SSH_PUBLIC_HOST:-<public-ip>}:${SSH_PUBLIC_PORT:-$SSH_PORT}")"
    printf '  portal auth:   %s\n' "$([ "$NO_AUTH" = 1 ] && echo disabled || echo "user ${AUTH_USER}")"
    printf '  install:       %s\n' "$BIN"
    printf '  service:       %s\n' "$UNIT_FILE"
    printf '  config:        %s\n' "$CONFIG_FILE"
    printf '  invite:        %s\n' "$INVITE_FILE"
    printf '  packages:      openssh-server ca-certificates curl\n'
    printf '  build:         prebuilt if available, otherwise rustc\n'
}

main() {
    parse_args "$@"
    case "$ACTION" in
        install)
            if [ "$DRY_RUN" = 1 ]; then print_plan; exit 0; fi
            require_root
            [ -n "$PUBLIC_URL" ] || die "--url is required (try --help)"
            validate_port "$PORT"
            validate_port "$SSH_PORT"
            [ -n "$SSH_PUBLIC_PORT" ] && validate_port "$SSH_PUBLIC_PORT"
            [ "$FORCE" = 1 ] || check_platform
            TMP_DIR=$(mktemp -d /tmp/sshkit-setup.XXXXXX)
            trap 'rm -rf "${TMP_DIR:-}"' EXIT
            SCRIPT_DIR=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" >/dev/null 2>&1 && pwd || printf '%s' "$PWD")
            install_all
            ;;
        update)
            if [ "$DRY_RUN" = 1 ]; then print_plan; exit 0; fi
            require_root
            [ "$FORCE" = 1 ] || check_platform
            TMP_DIR=$(mktemp -d /tmp/sshkit-update.XXXXXX)
            trap 'rm -rf "${TMP_DIR:-}"' EXIT
            SCRIPT_DIR=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" >/dev/null 2>&1 && pwd || printf '%s' "$PWD")
            SSH_SERVICE=$(detect_ssh_service)
            do_update
            ;;
        status)
            require_root
            print_status
            ;;
        probe)
            require_root
            do_probe
            ;;
        uninstall)
            require_root
            SSH_SERVICE=$(detect_ssh_service)
            PORT=$(read_config_value listen | sed 's/.*://')
            PORT="${PORT:-$DEFAULT_PORT}"
            SSH_USER=$(read_config_value ssh_user)
            SSH_USER="${SSH_USER:-root}"
            uninstall_sshkit
            ;;
        *)
            die "unknown action: $ACTION"
            ;;
    esac
}

main "$@"
