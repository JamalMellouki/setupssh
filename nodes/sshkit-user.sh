#!/usr/bin/env bash
# Small, opinionated wrapper for one isolated Docker user container.
# Installed on sub-nodes as /usr/local/bin/sshkit-user.
set -Eeuo pipefail

CONFIG_FILE="/etc/sshkit/config.conf"
NETWORK="sshkit-net"
PREFIX="user-"

die() { printf '[error] %s\n' "$*" >&2; exit 1; }
ok()  { printf '[ok] %s\n' "$*"; }

usage() {
    cat <<EOF
sshkit-user - isolated Docker containers for sshkit sub-nodes

Usage:
  sshkit-user add NAME IMAGE HOST_PORT [CONTAINER_PORT] [options]
  sshkit-user remove NAME [--yes]
  sshkit-user list
  sshkit-user status NAME
  sshkit-user logs NAME [--tail N]
  sshkit-user start|stop|restart NAME
  sshkit-user exec NAME -- COMMAND

Options for add:
  --memory SIZE    memory limit (default: 1g)
  --cpus NUMBER    CPU limit (default: 1)
  --pids NUMBER    PID limit (default: 512)
  --env KEY=VALUE  environment variable (repeatable)

The container is published on 127.0.0.1:HOST_PORT only. A route is added as
/r/NAME/ on this node, so the service is reachable through the node's public
URL with the normal portal Basic auth. Ports start at 18082.
EOF
}

require_root() {
    [ "$(id -u)" -eq 0 ] || die "run as root"
}

command_exists() { command -v "$1" >/dev/null 2>&1; }

read_config_value() {
    local key="$1"
    [ -r "$CONFIG_FILE" ] || return 0
    awk -F= -v k="$key" '
        /^[[:space:]]*#/ { next }
        {
            name=$1; gsub(/^[[:space:]]+|[[:space:]]+$/, "", name)
            if (name == k) {
                value=substr($0, index($0,"=")+1)
                gsub(/^[[:space:]]+|[[:space:]]+$/, "", value)
                print value; exit
            }
        }' "$CONFIG_FILE"
}

validate_name() {
    case "$1" in
        ''|*[!A-Za-z0-9_-]*) die "invalid name: use letters, digits, dash and underscore" ;;
    esac
    [ "${#1}" -le 32 ] || die "name must be 32 characters or fewer"
}

port_in_use() {
    local port="$1"
    ss -ltn 2>/dev/null | awk -v suffix=":${port}" '
        NR > 1 && substr($4, length($4) - length(suffix) + 1) == suffix { found = 1 }
        END { exit(found ? 0 : 1) }'
}

require_docker() {
    command_exists docker || die "Docker is not installed on this node"
    docker info >/dev/null 2>&1 || die "Docker is not running"
    docker network inspect "$NETWORK" >/dev/null 2>&1 \
        || die "Docker network '${NETWORK}' is missing; re-run the node installer"
}

container_of() { printf '%s%s' "$PREFIX" "$1"; }

cmd_add() {
    [ $# -ge 3 ] || { usage; die "add needs NAME IMAGE HOST_PORT"; }
    local name="$1" image="$2" host_port="$3" container_port="" memory="1g" cpus="1" pids="512"
    local -a envs=()
    shift 3
    if [ $# -gt 0 ] && [[ "$1" != --* ]]; then
        container_port="$1"
        shift
    fi
    container_port="${container_port:-$host_port}"
    while [ $# -gt 0 ]; do
        case "$1" in
            --memory) memory="${2:-}"; shift 2 ;;
            --cpus) cpus="${2:-}"; shift 2 ;;
            --pids) pids="${2:-}"; shift 2 ;;
            --env) envs+=("${2:-}"); shift 2 ;;
            *) die "unknown add option: $1" ;;
        esac
    done
    validate_name "$name"
    [ -n "$image" ] || die "image is required"
    case "$host_port" in ''|*[!0-9]*) die "invalid host port: $host_port" ;; esac
    case "$container_port" in ''|*[!0-9]*) die "invalid container port: $container_port" ;; esac
    [ "$host_port" -ge 18082 ] && [ "$host_port" -le 65535 ] \
        || die "host port must be 18082..65535"
    [ "$container_port" -ge 1 ] && [ "$container_port" -le 65535 ] \
        || die "container port must be 1..65535"
    require_docker
    local container
    container=$(container_of "$name")
    docker inspect "$container" >/dev/null 2>&1 && die "container ${container} already exists"
    port_in_use "$host_port" && die "host port ${host_port} is already in use"
    if sshkit route list 2>/dev/null | awk 'NR > 1 { print $1 }' | grep -qx "$name"; then
        die "route ${name} already exists"
    fi

    local -a args=(
        run -d
        --name "$container"
        --label "sshkit.user=${name}"
        --restart unless-stopped
        --network "$NETWORK"
        --cpus "$cpus"
        --memory "$memory"
        --pids-limit "$pids"
        --init
        --security-opt no-new-privileges:true
        -p "127.0.0.1:${host_port}:${container_port}"
    )
    local item
    for item in "${envs[@]}"; do
        [ -n "$item" ] && args+=(--env "$item")
    done
    args+=("$image")

    docker "${args[@]}" >/dev/null
    if ! sshkit route add "$name" "$host_port" >/dev/null 2>&1; then
        docker rm -f "$container" >/dev/null 2>&1 || true
        die "could not add the route; container removed"
    fi
    local public
    public=$(read_config_value public_url)
    printf '\n'
    ok "container ${container} is running"
    printf 'Public URL: %s/r/%s/\n' "${public%/}" "$name"
    printf 'Port:       127.0.0.1:%s -> container:%s\n' "$host_port" "$container_port"
    printf 'Limits:     cpu=%s memory=%s pids=%s\n' "$cpus" "$memory" "$pids"
}

cmd_remove() {
    local name="" yes=0
    while [ $# -gt 0 ]; do
        case "$1" in
            --yes|-y) yes=1; shift ;;
            *) name="$1"; shift ;;
        esac
    done
    [ -n "$name" ] || { usage; die "remove needs NAME"; }
    validate_name "$name"
    local container
    container=$(container_of "$name")
    if [ "$yes" != 1 ]; then
        printf 'Remove container %s and route %s? [y/N] ' "$container" "$name"
        read -r answer
        case "$answer" in y|Y|yes|YES) ;; *) die "cancelled" ;; esac
    fi
    sshkit route remove "$name" >/dev/null 2>&1 || true
    if docker inspect "$container" >/dev/null 2>&1; then
        docker rm -f "$container" >/dev/null
        ok "removed ${container}"
    else
        warn_msg="container ${container} was not found"
        printf '[warn] %s\n' "$warn_msg" >&2
    fi
    ok "route ${name} removed"
}

cmd_list() {
    require_docker
    printf 'CONTAINERS\n'
    docker ps -a --filter "label=sshkit.user" \
        --format '  {{.Label "sshkit.user"}}\t{{.Names}}\t{{.Status}}\t{{.Ports}}' \
        | sort || true
    printf '\nROUTES\n'
    sshkit route list 2>/dev/null || true
}

cmd_status() {
    [ $# -eq 1 ] || { usage; die "status needs NAME"; }
    local name="$1" container
    validate_name "$name"
    container=$(container_of "$name")
    require_docker
    docker inspect "$container" >/dev/null 2>&1 || die "container ${container} not found"
    docker inspect --format \
        'name={{.Name}} image={{.Config.Image}} state={{.State.Status}} started={{.State.StartedAt}} cpu={{.HostConfig.NanoCpus}} memory={{.HostConfig.Memory}} pids={{.HostConfig.PidsLimit}}' \
        "$container"
    docker port "$container" || true
    sshkit route list 2>/dev/null | awk -v n="$name" 'NR == 1 || $1 == n' || true
    printf 'public: %s/r/%s/\n' "$(read_config_value public_url | sed 's:/*$::')" "$name"
}

cmd_logs() {
    local name="" tail="200"
    while [ $# -gt 0 ]; do
        case "$1" in
            --tail) tail="${2:-200}"; shift 2 ;;
            *) name="$1"; shift ;;
        esac
    done
    [ -n "$name" ] || { usage; die "logs needs NAME"; }
    validate_name "$name"
    require_docker
    docker logs --tail "$tail" "$(container_of "$name")"
}

cmd_control() {
    local action="$1" name="$2" container
    validate_name "$name"
    require_docker
    container=$(container_of "$name")
    docker "$action" "$container" >/dev/null
    ok "${action} ${container}"
}

cmd_exec() {
    [ $# -ge 3 ] || { usage; die "exec needs NAME -- COMMAND"; }
    local name="$1"
    shift
    [ "$1" = "--" ] && shift
    validate_name "$name"
    require_docker
    docker exec "$(container_of "$name")" "$@"
}

main() {
    require_root
    command_exists sshkit || die "sshkit CLI is missing"
    [ $# -gt 0 ] || { usage; exit 0; }
    local command="$1"
    shift
    case "$command" in
        add) cmd_add "$@" ;;
        remove|rm) cmd_remove "$@" ;;
        list|ls) cmd_list "$@" ;;
        status) cmd_status "$@" ;;
        logs) cmd_logs "$@" ;;
        start|stop|restart)
            [ $# -eq 1 ] || { usage; die "${command} needs NAME"; }
            cmd_control "$command" "$1"
            ;;
        exec) cmd_exec "$@" ;;
        help|-h|--help) usage ;;
        *) usage; die "unknown command: ${command}" ;;
    esac
}

main "$@"
