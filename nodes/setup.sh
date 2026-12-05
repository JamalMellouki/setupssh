#!/usr/bin/env bash
# sshkit sub-node installer: Docker host joined to a main sshkit node.
#
# One command on a fresh Ubuntu/Debian VM:
#
#   sudo URL='https://node.example.net' JOIN='<join-token>' \
#     bash -c "$(curl -fsSL https://raw.githubusercontent.com/JamalMellouki/setupssh/main/nodes/setup.sh)"
#
# URL  = this node's public HTTPS URL (the platform route to port 18080)
# JOIN = the token printed by: sshkit node token   (on the main node)
# MAIN = main node URL (defaults to the ArtificialLabs main node)
#
# The script grows the root filesystem, adds swap + zram, trims services that
# are not needed on a Docker host, installs Docker with isolation defaults,
# installs the normal sshkit router/API, and registers this node with MAIN.
set -Eeuo pipefail
umask 027

VERSION="1.1.0"
REPO="JamalMellouki/setupssh"
RAW_BASE="${SSHKIT_RAW_BASE:-https://raw.githubusercontent.com/${REPO}/main}"
SETUP_URL="${SETUP_URL:-${RAW_BASE}/setup.sh}"
USER_HELPER_URL="${USER_HELPER_URL:-${RAW_BASE}/nodes/sshkit-user.sh}"
DEFAULT_MAIN="https://app-hz1fumrdpg.ca-central-2.artificiallabs.net"
CONFIG_DIR="/etc/sshkit"
CONFIG_FILE="${CONFIG_DIR}/config.conf"
NODE_CONF="${CONFIG_DIR}/node.conf"
INVITE_FILE="/root/sshkit-node.txt"
BIN="/usr/local/bin/sshkitd"
USER_HELPER="/usr/local/bin/sshkit-user"
DOCKER_NET="sshkit-net"
DOCKER_BRIDGE="sshkit0"
DOCKER_GUARD="/usr/local/sbin/sshkit-docker-guard"
DOCKER_GUARD_UNIT="/etc/systemd/system/sshkit-docker-guard.service"
JOURNALD_DROPIN="/etc/systemd/journald.conf.d/99-sshkit.conf"
SYSCTL_FILE="/etc/sysctl.d/99-sshkit-node.conf"
LIMITS_FILE="/etc/systemd/system.conf.d/99-sshkit-node.conf"

URL="${URL:-}"
JOIN="${JOIN:-}"
MAIN="${MAIN:-$DEFAULT_MAIN}"
NAME="${NAME:-}"
AUTH_USER="${AUTH_USER:-admin}"
AUTH_PASS="${AUTH_PASS:-}"
DOCKER_ROOT="${DOCKER_ROOT:-/var/lib/docker}"
SWAP_SIZE="${SWAP_SIZE:-auto}"
ACTION="install"
DRY_RUN=0
NO_JOIN=0
NO_DOCKER=0
NO_GROW=0
NO_CLEANUP=0
TMP_DIR=""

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
sshkit sub-node installer ${VERSION}

Usage:
  sudo URL='https://node.example.net' JOIN='<token>' bash setup.sh
  sudo bash setup.sh --update [--url URL] [--join TOKEN]
  sudo bash setup.sh --status
  sudo bash setup.sh --dry-run --url https://node.example.net

Options:
  --url URL          public HTTPS URL of this node (env: URL)
  --join TOKEN       main-node join token (env: JOIN)
  --main URL         main-node public URL (env: MAIN)
  --name NAME        node name in the main registry (env: NAME)
  --auth-user USER   portal Basic-auth user (default: admin)
  --auth-pass PASS   portal Basic-auth password (default: keep or generate)
  --docker-root DIR  Docker data root (default: ${DOCKER_ROOT})
  --swap-size SIZE   swap file size, auto, 4G, 4096M or 0 (default: auto)
  --no-join          install without registering with the main node
  --no-docker        skip Docker installation
  --no-grow          do not try to grow the root filesystem
  --no-cleanup       keep optional Ubuntu services
  --update           re-run the installer, keeping existing secrets
  --status           show node, sshkit, Docker, swap and disk state
  --dry-run          print the plan and exit
  --version          print the installer version
  --help             show this help

The node keeps port 22 and sshd untouched. Only ports 18080 (router) and 22
(SSH) are opened; the API stays on loopback 18081.
EOF
}

parse_args() {
    while [ $# -gt 0 ]; do
        case "$1" in
            --url) URL="${2:-}"; shift 2 ;;
            --join) JOIN="${2:-}"; shift 2 ;;
            --main) MAIN="${2:-}"; shift 2 ;;
            --name) NAME="${2:-}"; shift 2 ;;
            --auth-user) AUTH_USER="${2:-}"; shift 2 ;;
            --auth-pass) AUTH_PASS="${2:-}"; shift 2 ;;
            --docker-root) DOCKER_ROOT="${2:-}"; shift 2 ;;
            --swap-size) SWAP_SIZE="${2:-}"; shift 2 ;;
            --no-join) NO_JOIN=1; shift ;;
            --no-docker) NO_DOCKER=1; shift ;;
            --no-grow) NO_GROW=1; shift ;;
            --no-cleanup) NO_CLEANUP=1; shift ;;
            --update) ACTION="update"; shift ;;
            --status) ACTION="status"; shift ;;
            --dry-run) DRY_RUN=1; shift ;;
            --version) printf 'sshkit node installer %s\n' "$VERSION"; exit 0 ;;
            --help|-h) usage; exit 0 ;;
            *) die "unknown option: $1 (try --help)" ;;
        esac
    done
}

require_root() {
    [ "$(id -u)" -eq 0 ] || die "run as root (sudo ...)"
}

command_exists() { command -v "$1" >/dev/null 2>&1; }

rand_hex() {
    local bytes="${1:-32}"
    od -An -N"$bytes" -tx1 /dev/urandom | tr -d ' \n'
}

normalize_url() {
    local url="$1"
    while [ "${url%/}" != "$url" ]; do
        url="${url%/}"
    done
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
                *) die "unsupported distribution '${ID:-unknown}'; Ubuntu or Debian is required" ;;
            esac
            ;;
    esac
    [ -d /run/systemd/system ] || die "systemd is not running"
    command_exists systemctl || die "systemctl not found"
    case "$(uname -m)" in
        x86_64|amd64|aarch64|arm64) ;;
        *) die "unsupported CPU architecture: $(uname -m)" ;;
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

node_name_default() {
    local raw
    raw=$(hostname -s 2>/dev/null || hostname 2>/dev/null || printf 'node')
    printf '%s' "$raw" \
        | tr '[:upper:]' '[:lower:]' \
        | tr -c 'a-z0-9-' '-' \
        | sed 's/^-*//; s/-*$//' \
        | cut -c1-32
}

validate_name() {
    case "$1" in
        ''|*[!A-Za-z0-9_-]*) die "invalid node name: '$1' (letters, digits, dash and underscore only)" ;;
    esac
    [ "${#1}" -le 32 ] || die "node name must be 32 characters or fewer"
}

validate_url() {
    local rest
    case "$1" in
        https://*) rest="${1#https://}" ;;
        http://127.0.0.1*) rest="${1#http://}" ;;
        http://localhost*) rest="${1#http://}" ;;
        *) die "URL must be a public https:// origin (or loopback http:// for testing)" ;;
    esac
    case "$1" in
        *' '*|*$'\t'*|*'?'*|*'#'*) die "URL must be an origin without spaces, query or fragment" ;;
    esac
    case "$rest" in
        */*) die "URL must be an origin such as https://node.example.net (no path)" ;;
        '') die "URL has no host" ;;
    esac
    [ "${#1}" -le 300 ] || die "URL is too long"
}

validate_main() {
    case "$1" in
        https://*) ;;
        http://127.0.0.1*|http://localhost*) ;;
        *) die "MAIN must start with https://" ;;
    esac
}

install_base_packages() {
    log "installing base packages"
    apt_install ca-certificates curl tar gzip xz-utils cloud-guest-utils \
        zram-tools ufw iptables iproute2 procps util-linux
    command_exists growpart || warn "growpart is unavailable; the root disk will not be grown"
}

grow_root() {
    [ "$NO_GROW" = 0 ] || { warn "skipping root filesystem growth (--no-grow)"; return 0; }
    local source fstype disk partnum
    source=$(findmnt -n -o SOURCE / 2>/dev/null || true)
    fstype=$(findmnt -n -o FSTYPE / 2>/dev/null || true)
    [ -n "$source" ] || { warn "cannot detect the root device"; return 0; }
    case "$source" in
        *overlay*|*tmpfs*) warn "root is not a block device; skipping growth"; return 0 ;;
    esac
    log "growing the root filesystem (${source}, ${fstype:-unknown})"
    case "$source" in
        /dev/mapper/*)
            if command_exists lvextend; then
                lvextend -l +100%FREE "$source" >/dev/null 2>&1 || true
            fi
            ;;
        /dev/*)
            disk=$(lsblk -no PKNAME "$source" 2>/dev/null | head -n 1 | tr -d ' ')
            partnum=$(lsblk -no PARTN "$source" 2>/dev/null | head -n 1 | tr -d ' ')
            if [ -z "$partnum" ]; then
                partnum=$(printf '%s' "$source" | sed -n 's/.*[^0-9]\([0-9][0-9]*\)$/\1/p')
            fi
            if [ -n "$disk" ] && [ -n "$partnum" ] && command_exists growpart; then
                growpart "/dev/${disk}" "$partnum" >/dev/null 2>&1 || true
            fi
            ;;
    esac
    case "$fstype" in
        ext2|ext3|ext4) resize2fs "$source" >/dev/null 2>&1 || true ;;
        xfs) xfs_growfs / >/dev/null 2>&1 || true ;;
        btrfs) btrfs filesystem resize max / >/dev/null 2>&1 || true ;;
        *) warn "unknown root filesystem '${fstype:-unknown}'; not resized" ;;
    esac
    df -h / | tail -n 1 | awk '{ printf "  root: %s total, %s used, %s available\n", $2, $3, $4 }'
}

cleanup_services() {
    [ "$NO_CLEANUP" = 0 ] || { warn "skipping service cleanup (--no-cleanup)"; return 0; }
    log "trimming services that are not used on this node"
    local unit
    for unit in \
        snapd.service snapd.socket snapd.seeded.service \
        multipathd.service multipathd.socket \
        open-iscsi.service iscsid.service \
        ModemManager.service \
        fwupd.service fwupd-refresh.timer \
        apport.service \
        udisks2.service upower.service thermald.service \
        motd-news.timer update-notifier-download.timer update-notifier-motd.timer \
        apt-news.service esm-cache.service ua-timer.timer
    do
        systemctl disable --now "$unit" >/dev/null 2>&1 || true
        systemctl mask "$unit" >/dev/null 2>&1 || true
    done
    DEBIAN_FRONTEND=noninteractive apt-get purge -y -qq \
        snapd multipath-tools open-iscsi modemmanager fwupd apport \
        udisks2 upower thermald update-notifier whoopsie popularity-contest \
        >/dev/null 2>&1 || true
    DEBIAN_FRONTEND=noninteractive apt-get autoremove -y -qq >/dev/null 2>&1 || true
    systemctl set-default multi-user.target >/dev/null 2>&1 || true
    timedatectl set-timezone UTC >/dev/null 2>&1 || true
    journalctl --vacuum-size=200M >/dev/null 2>&1 || true
    ok "optional services trimmed; sshd and port 22 untouched"
}

swap_size_mb() {
    local mem_mb value
    mem_mb=$(awk '/MemTotal/ { print int($2 / 1024) }' /proc/meminfo)
    case "$SWAP_SIZE" in
        auto)
            if [ "$mem_mb" -le 2048 ]; then
                printf '2048\n'
            else
                printf '4096\n'
            fi
            return 0
            ;;
        none|0) printf '0\n'; return 0 ;;
        *G) value="${SWAP_SIZE%G}"; printf '%s\n' "$((value * 1024))"; return 0 ;;
        *M) value="${SWAP_SIZE%M}"; printf '%s\n' "$value"; return 0 ;;
        *[!0-9]*) die "invalid swap size: ${SWAP_SIZE}" ;;
        *) printf '%s\n' "$SWAP_SIZE"; return 0 ;;
    esac
}

setup_swap() {
    local mb
    mb=$(swap_size_mb)
    if [ "$mb" = 0 ]; then
        warn "swap setup disabled"
        return 0
    fi
    log "configuring ${mb} MiB swap"
    if swapon --show=NAME --noheadings 2>/dev/null | grep -qx '/swapfile'; then
        ok "/swapfile is already active"
    elif [ -f /swapfile ]; then
        chmod 600 /swapfile
        swapon /swapfile || die "/swapfile exists but cannot be enabled; inspect it first"
        ok "enabled the existing /swapfile"
    else
        local avail_mb
        avail_mb=$(df -Pm / | awk 'NR == 2 { print $4 }')
        case "$avail_mb" in ''|*[!0-9]*) avail_mb=0 ;; esac
        if [ "$avail_mb" -lt $((mb + 512)) ]; then
            die "not enough free disk for ${mb} MiB swap (${avail_mb} MiB free)"
        fi
        if ! fallocate -l "${mb}M" /swapfile 2>/dev/null; then
            dd if=/dev/zero of=/swapfile bs=1M count="$mb" status=none
        fi
        chmod 600 /swapfile
        mkswap /swapfile >/dev/null
        swapon /swapfile
        ok "created /swapfile (${mb} MiB)"
    fi
    grep -q '^/swapfile[[:space:]]' /etc/fstab 2>/dev/null \
        || printf '/swapfile none swap sw 0 0\n' >> /etc/fstab

    if apt_install zram-tools >/dev/null 2>&1; then
        cat > /etc/default/zramswap <<EOF
ALGO=zstd
PERCENT=50
PRIORITY=100
EOF
        systemctl enable zramswap.service >/dev/null 2>&1 || true
        systemctl restart zramswap.service >/dev/null 2>&1 || true
        if systemctl is-active --quiet zramswap.service; then
            ok "zram active (zstd, 50% of RAM, priority 100)"
        else
            warn "zram-tools installed but zramswap.service is not active"
        fi
    else
        warn "zram-tools is unavailable; skipping compressed swap"
    fi
    sysctl -w vm.swappiness=100 >/dev/null 2>&1 || true
}

tune_system() {
    log "tuning kernel and systemd limits for containers"
    cat > "$SYSCTL_FILE" <<'EOF'
# sshkit node: container-friendly limits
vm.swappiness = 100
vm.vfs_cache_pressure = 50
fs.inotify.max_user_instances = 8192
fs.inotify.max_user_watches = 524288
fs.file-max = 2097152
net.core.somaxconn = 4096
net.ipv4.ip_forward = 1
net.ipv6.conf.all.forwarding = 1
kernel.pid_max = 4194304
EOF
    install -d -m 755 /etc/systemd/system.conf.d /etc/systemd/journald.conf.d
    cat > "$LIMITS_FILE" <<'EOF'
[Manager]
DefaultLimitNOFILE=1048576
DefaultTasksMax=infinity
EOF
    cat > "$JOURNALD_DROPIN" <<'EOF'
[Journal]
SystemMaxUse=200M
RuntimeMaxUse=64M
EOF
    sysctl --system >/dev/null 2>&1 || true
    systemctl daemon-reload || true
    ok "kernel, file descriptor and journal limits written"
}

configure_firewall() {
    log "configuring ufw (22 and 18080 only)"
    ufw --force default deny incoming >/dev/null
    ufw --force default allow outgoing >/dev/null
    ufw allow 22/tcp comment 'ssh' >/dev/null 2>&1 || true
    ufw allow 18080/tcp comment 'sshkit router' >/dev/null 2>&1 || true
    ufw --force enable >/dev/null
    ufw status | sed -n '1,12p'
    ok "firewall active; 18081 stays loopback-only"
}

write_docker_config() {
    local changed=0
    install -d -m 755 /etc/docker
    install -d -m 711 "$DOCKER_ROOT"
    local tmp
    tmp=$(mktemp)
    cat > "$tmp" <<EOF
{
  "log-driver": "json-file",
  "log-opts": {
    "max-size": "50m",
    "max-file": "3"
  },
  "storage-driver": "overlay2",
  "data-root": "${DOCKER_ROOT}",
  "live-restore": true,
  "userland-proxy": false,
  "default-address-pools": [
    { "base": "172.30.0.0/16", "size": 24 }
  ]
}
EOF
    if [ ! -f /etc/docker/daemon.json ] || ! cmp -s "$tmp" /etc/docker/daemon.json; then
        install -m 644 "$tmp" /etc/docker/daemon.json
        changed=1
    fi
    rm -f "$tmp"
    printf '%s\n' "$changed"
}

setup_docker() {
    if [ "$NO_DOCKER" = 1 ]; then
        warn "Docker setup skipped (--no-docker)"
        return 0
    fi
    log "installing Docker"
    apt_install docker.io
    if ! docker compose version >/dev/null 2>&1; then
        apt_install docker-compose-v2 >/dev/null 2>&1 \
            || apt_install docker-compose >/dev/null 2>&1 \
            || warn "docker compose is unavailable"
    fi
    local changed
    changed=$(write_docker_config)
    systemctl enable docker >/dev/null 2>&1 || die "could not enable docker"
    if [ "$changed" = 1 ] || ! systemctl is-active --quiet docker; then
        systemctl restart docker || die "docker failed to start"
    fi
    for _ in $(seq 1 30); do
        if docker info >/dev/null 2>&1; then break; fi
        sleep 1
    done
    docker info >/dev/null 2>&1 || die "docker did not become ready"

    if ! docker network inspect "$DOCKER_NET" >/dev/null 2>&1; then
        docker network create \
            --driver bridge \
            --opt "com.docker.network.bridge.name=${DOCKER_BRIDGE}" \
            --opt com.docker.network.bridge.enable_icc=false \
            --label sshkit.node=true \
            "$DOCKER_NET" >/dev/null
        ok "created Docker network ${DOCKER_NET} (inter-container traffic disabled)"
    else
        ok "Docker network ${DOCKER_NET} already exists"
    fi

    cat > "$DOCKER_GUARD" <<'EOF'
#!/bin/sh
# Keep container bridge addresses private even when a container publishes a
# port. The sshkit router reaches containers through 127.0.0.1 only.
set -eu
iptables -N DOCKER-USER 2>/dev/null || true
iptables -C DOCKER-USER -m conntrack --ctstate RELATED,ESTABLISHED -j ACCEPT 2>/dev/null \
    || iptables -I DOCKER-USER 1 -m conntrack --ctstate RELATED,ESTABLISHED -j ACCEPT
iptables -C DOCKER-USER -d 172.30.0.0/16 -j DROP 2>/dev/null \
    || iptables -A DOCKER-USER -d 172.30.0.0/16 -j DROP
EOF
    chmod 755 "$DOCKER_GUARD"
    cat > "$DOCKER_GUARD_UNIT" <<EOF
[Unit]
Description=sshkit Docker network guard
After=docker.service
Requires=docker.service

[Service]
Type=oneshot
ExecStart=${DOCKER_GUARD}
RemainAfterExit=yes

[Install]
WantedBy=multi-user.target
EOF
    systemctl daemon-reload
    systemctl enable --now sshkit-docker-guard.service >/dev/null 2>&1 || true
    ok "Docker ready (data root: ${DOCKER_ROOT})"
}

install_sshkit() {
    log "installing the sshkit router and control API"
    local tmp
    tmp=$(mktemp -d /tmp/sshkit-node.XXXXXX)
    if ! curl -fsSL --retry 3 --max-time 60 "$SETUP_URL" -o "${tmp}/setup.sh"; then
        rm -rf "$tmp"
        die "cannot download ${SETUP_URL}"
    fi
    bash -n "${tmp}/setup.sh" || { rm -rf "$tmp"; die "downloaded installer is not valid bash"; }
    if ! bash "${tmp}/setup.sh" \
        --url "$URL" \
        --auth-user "$AUTH_USER" \
        --auth-pass "$AUTH_PASS" \
        --yes
    then
        rm -rf "$tmp"
        die "sshkit installer failed"
    fi
    rm -rf "$tmp"
    [ -x "$BIN" ] || die "sshkitd is missing after installation"
    systemctl is-active --quiet sshkit || die "sshkit router is not active"
    systemctl is-active --quiet sshkit-api || die "sshkit-api is not active"
    ok "sshkit router and API are active"
}

install_user_helper() {
    local tmp
    tmp=$(mktemp)
    if curl -fsSL --retry 2 --max-time 30 "$USER_HELPER_URL" -o "$tmp"; then
        bash -n "$tmp" || die "downloaded sshkit-user is not valid bash"
        install -m 755 "$tmp" "$USER_HELPER"
        ok "installed ${USER_HELPER}"
    else
        warn "could not download ${USER_HELPER_URL}; sshkit-user is not installed"
    fi
    rm -f "$tmp"
}

join_main() {
    if [ "$NO_JOIN" = 1 ]; then
        warn "node registration skipped (--no-join)"
        return 0
    fi
    if [ -z "$JOIN" ]; then
        warn "JOIN is empty; install is complete but the node is not registered"
        warn "run again with JOIN='<token>' or use --no-join to silence this"
        return 0
    fi
    local key body code attempt sleep_for
    key=$(tr -d '[:space:]' < "${CONFIG_DIR}/api.key" 2>/dev/null || true)
    [ "${#key}" -eq 256 ] || die "cannot read the node API key after installation"
    body=$(mktemp)
    for attempt in $(seq 1 12); do
        sleep_for=$((attempt * 3))
        log "registering with the main node (attempt ${attempt}/12)"
        code=$(curl -sS --max-time 40 -o "$body" -w '%{http_code}' \
            -X POST \
            -H "X-Join-Token: ${JOIN}" \
            --data-urlencode "name=${NAME}" \
            --data-urlencode "url=${URL}" \
            --data-urlencode "key=${key}" \
            "${MAIN%/}/api/join" 2>/dev/null || true)
        case "$code" in
            200)
                cat "$body"
                rm -f "$body"
                ok "registered with ${MAIN} as '${NAME}'"
                return 0
                ;;
            401|403)
                cat "$body" >&2 || true
                rm -f "$body"
                die "join rejected: check JOIN with 'sshkit node token' on the main node"
                ;;
            400|409)
                cat "$body" >&2 || true
                rm -f "$body"
                die "join rejected; fix the name/url or remove the stale node on MAIN"
                ;;
            404)
                cat "$body" >&2 || true
                rm -f "$body"
                die "MAIN does not expose /api/join; update the main node to ${VERSION} first"
                ;;
            *)
                warn "main not ready (HTTP ${code}); retrying in ${sleep_for}s"
                sleep "$sleep_for"
                ;;
        esac
    done
    cat "$body" >&2 || true
    rm -f "$body"
    die "could not register with ${MAIN}; check MAIN, URL and the platform route"
}

write_node_conf() {
    local joined="${1:-0}"
    cat > "$NODE_CONF" <<EOF
name = ${NAME}
role = subnode
main_url = ${MAIN}
public_url = ${URL}
docker_root = ${DOCKER_ROOT}
docker_network = ${DOCKER_NET}
joined = ${joined}
updated = $(date -u +%Y-%m-%dT%H:%M:%SZ)
EOF
    chmod 600 "$NODE_CONF"
    chown root:root "$NODE_CONF"
    ok "node metadata written to ${NODE_CONF}"
}

write_invite() {
    local key auth_pass url
    key=$(tr -d '[:space:]' < "${CONFIG_DIR}/api.key")
    auth_pass=$(read_config_value auth_pass)
    url="${URL}"
    {
        echo "sshkit sub-node"
        echo "==============="
        echo
        echo "Name:        ${NAME}"
        echo "Public URL:  ${url}"
        echo "Main node:   ${MAIN}"
        echo "Control API: ${url}/api/help"
        echo "API key:     ${key}"
        echo "Key file:    ${CONFIG_DIR}/api.key (mode 600, root)"
        echo "Portal user: ${AUTH_USER}"
        echo "Portal pass: ${auth_pass}"
        echo "Node metadata: ${NODE_CONF}"
        echo
        echo "From the main node:"
        echo "  sshkit node list --check"
        echo "  sshkit node status ${NAME}"
        echo "  sshkit node exec ${NAME} -- docker ps"
        echo "  sshkit node route ${NAME} add app 18082"
        echo
        echo "Docker:"
        echo "  data root: ${DOCKER_ROOT}"
        echo "  network:   ${DOCKER_NET} (inter-container traffic disabled)"
        echo "  publish ports on loopback only, then add a route:"
        echo "    docker run -d --name user1 --restart unless-stopped \\"
        echo "      --network ${DOCKER_NET} --cpus 1 --memory 1g --pids-limit 512 \\"
        echo "      --security-opt no-new-privileges:true \\"
        echo "      -p 127.0.0.1:18082:18082 IMAGE"
        echo "    sshkit-user add user1 IMAGE 18082"
        echo
        echo "Ports: router 18080, API 18081 (loopback), SSH 22 untouched."
        echo "Keep this file private: it contains the root execution key."
    } > "$INVITE_FILE"
    chmod 600 "$INVITE_FILE"
    chown root:root "$INVITE_FILE"
    ok "node invite written to ${INVITE_FILE}"
}

print_summary() {
    local joined="${1:-0}"
    printf '\n%s============================================================%s\n' "$C_BOLD" "$C_RESET"
    printf '%s sshkit sub-node ready%s\n' "$C_BOLD$C_GREEN" "$C_RESET"
    printf '%s============================================================%s\n' "$C_BOLD" "$C_RESET"
    printf 'Name:         %s\n' "$NAME"
    printf 'Public URL:   %s/\n' "$URL"
    printf 'Main node:    %s\n' "$MAIN"
    if [ "$joined" = 1 ]; then
        printf 'Registration: joined\n'
    else
        printf 'Registration: pending (JOIN was not provided)\n'
    fi
    printf 'API key:      %s\n' "$(tr -d '[:space:]' < "${CONFIG_DIR}/api.key")"
    printf 'Portal:       %s / %s\n' "$AUTH_USER" "$(read_config_value auth_pass)"
    printf 'Invite:       %s\n' "$INVITE_FILE"
    printf 'Docker root:  %s\n' "$DOCKER_ROOT"
    printf 'Swap:         %s\n' "$(swapon --show=SIZE --noheadings 2>/dev/null | awk '{ printf "%s ", $1 }')"
    printf 'Disk:         %s\n' "$(df -h / | awk 'NR == 2 { print $2 " total, " $4 " free" }')"
    printf '%s------------------------------------------------------------%s\n' "$C_DIM" "$C_RESET"
    printf 'From the main node:\n'
    printf '  sshkit node list --check\n'
    printf '  sshkit node exec %s -- docker ps\n' "$NAME"
    printf '%s============================================================%s\n\n' "$C_BOLD" "$C_RESET"
}

print_status() {
    local key_mode auth_pass
    printf 'node installer: %s\n' "$VERSION"
    printf 'node file:      %s\n' "$NODE_CONF"
    if [ -r "$NODE_CONF" ]; then
        sed 's/^/  /' "$NODE_CONF"
    else
        printf '  missing\n'
    fi
    printf 'service router: '; systemctl is-active sshkit 2>/dev/null || true
    printf 'service api:    '; systemctl is-active sshkit-api 2>/dev/null || true
    printf 'service docker: '; systemctl is-active docker 2>/dev/null || true
    printf 'router:         %s\n' "$(read_config_value listen)"
    printf 'api:            127.0.0.1:%s\n' "$(read_config_value api_port)"
    printf 'public:         %s\n' "$(read_config_value public_url)"
    if [ -f "${CONFIG_DIR}/api.key" ]; then
        key_mode=$(stat -c '%a %U:%G' "${CONFIG_DIR}/api.key" 2>/dev/null || true)
        printf 'api key:        %s\n' "$key_mode"
    else
        printf 'api key:        missing\n'
    fi
    auth_pass=$(read_config_value auth_pass)
    printf 'portal:         %s / %s\n' "$(read_config_value auth_user)" "${auth_pass:-<missing>}"
    printf '\nswap:\n'; swapon --show 2>/dev/null || true
    printf '\nzram:\n'; zramctl 2>/dev/null || true
    printf '\ndisk:\n'; df -h / 2>/dev/null || true
    if command_exists docker; then
        printf '\ndocker:\n'
        docker info --format '  version: {{.ServerVersion}}  driver: {{.Driver}}  root: {{.DockerRootDir}}' 2>/dev/null || true
        docker ps --format '  {{.Names}}\t{{.Status}}\t{{.Ports}}' 2>/dev/null || true
        printf '  networks:\n'
        docker network ls --format '    {{.Name}}\t{{.Driver}}' 2>/dev/null || true
    fi
    printf '\nroutes:\n'
    "$BIN" route list 2>/dev/null || true
}

print_plan() {
    printf 'sshkit sub-node dry-run\n'
    printf '  action:        %s\n' "$ACTION"
    printf '  name:          %s\n' "$NAME"
    printf '  public URL:    %s\n' "${URL:-<required>}"
    printf '  main node:     %s\n' "$MAIN"
    if [ "$NO_JOIN" = 1 ]; then
        printf '  join:          skipped\n'
    elif [ -n "$JOIN" ]; then
        printf '  join:          provided\n'
    else
        printf '  join:          required\n'
    fi
    printf '  docker:        %s\n' "$([ "$NO_DOCKER" = 1 ] && printf skipped || printf '%s' "$DOCKER_ROOT")"
    printf '  swap:          %s\n' "$SWAP_SIZE"
    printf '  root growth:   %s\n' "$([ "$NO_GROW" = 1 ] && printf skipped || printf yes)"
    printf '  cleanup:       %s\n' "$([ "$NO_CLEANUP" = 1 ] && printf skipped || printf yes)"
    printf '  sshkit:        %s\n' "$SETUP_URL"
    printf '  user helper:   %s\n' "$USER_HELPER_URL"
    printf '  firewall:      22/tcp, 18080/tcp; 18081 loopback only\n'
    printf '  sshd:          untouched\n'
}

do_install() {
    log "sshkit sub-node installer ${VERSION}"
    check_platform
    validate_main "$MAIN"
    validate_url "$URL"
    validate_name "$NAME"
    [ "$URL" != "$(normalize_url "$MAIN")" ] || die "URL and MAIN must be different"
    case "$DOCKER_ROOT" in
        /*) ;;
        *) die "docker root must be an absolute path: ${DOCKER_ROOT}" ;;
    esac
    printf '%s' "$DOCKER_ROOT" | grep -Eq '^/[^"[:space:]]+$' \
        || die "docker root contains invalid characters: ${DOCKER_ROOT}"

    install_base_packages
    grow_root
    cleanup_services
    setup_swap
    tune_system
    configure_firewall
    setup_docker
    install_sshkit
    install_user_helper

    local joined=0
    if [ "$(read_config_value joined "$NODE_CONF")" = 1 ]; then
        joined=1
    fi
    if [ "$NO_JOIN" = 0 ] && [ -n "$JOIN" ]; then
        join_main
        joined=1
    else
        join_main
    fi
    write_node_conf "$joined"
    write_invite
    print_summary "$joined"
}

do_update() {
    if [ -z "$URL" ]; then
        URL=$(read_config_value public_url)
    fi
    [ -n "$URL" ] || die "--url is required (or run the installer first)"
    URL=$(normalize_url "$URL")
    if [ -z "$NAME" ]; then
        NAME=$(read_config_value name "$NODE_CONF")
    fi
    if [ -z "$NAME" ]; then
        NAME=$(node_name_default)
    fi
    if [ -z "$AUTH_PASS" ]; then
        AUTH_PASS=$(read_config_value auth_pass)
    fi
    if [ "$DRY_RUN" = 1 ]; then
        print_plan
        exit 0
    fi
    do_install
}

main() {
    parse_args "$@"
    URL=$(normalize_url "${URL:-}")
    MAIN=$(normalize_url "${MAIN:-$DEFAULT_MAIN}")

    case "$ACTION" in
        status)
            require_root
            print_status
            ;;
        install|update)
            if [ "$ACTION" = "update" ]; then
                do_update
                exit 0
            fi
            [ -n "$NAME" ] || NAME=$(node_name_default)
            [ -n "$NAME" ] || NAME="node-$(rand_hex 3)"
            [ -n "$URL" ] || die "URL is required, for example: URL='https://node.example.net' JOIN='...' bash setup.sh"
            if [ "$DRY_RUN" = 1 ]; then
                print_plan
                exit 0
            fi
            require_root
            TMP_DIR=$(mktemp -d /tmp/sshkit-node.XXXXXX)
            trap 'rm -rf "${TMP_DIR:-}"' EXIT
            do_install
            ;;
        *)
            die "unknown action: ${ACTION}"
            ;;
    esac
}

main "$@"
