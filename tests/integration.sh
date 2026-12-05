#!/usr/bin/env bash
# End-to-end integration test for sshkitd. Runs on any Linux with curl/python3.
set -Eeuo pipefail

ROOT="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." >/dev/null 2>&1 && pwd)"
BIN="${ROOT}/target/sshkitd-test"
WORK="$(mktemp -d /tmp/sshkit-it.XXXXXX)"
DAEMON_PID=""
FAKE_PID=""
HTTP_PID=""
PORT="18981"
SSH_PORT="18922"
HTTP_PORT="18980"
TOKEN="0123456789abcdef0123456789abcdef"

cleanup() {
    [ -n "$DAEMON_PID" ] && kill "$DAEMON_PID" 2>/dev/null || true
    [ -n "$FAKE_PID" ] && kill "$FAKE_PID" 2>/dev/null || true
    [ -n "$HTTP_PID" ] && kill "$HTTP_PID" 2>/dev/null || true
    wait 2>/dev/null || true
    rm -rf "$WORK"
}
trap cleanup EXIT

pass() { printf '[ok]   %s\n' "$*"; }
fail() { printf '[fail] %s\n' "$*" >&2; exit 1; }

wait_http() {
    local url="$1" tries=50
    for _ in $(seq 1 "$tries"); do
        if curl -fsS --max-time 1 "$url" >/dev/null 2>&1; then
            return 0
        fi
        sleep 0.1
    done
    return 1
}

echo "==> building"
mkdir -p "${ROOT}/target"
rustc --edition 2021 -O "${ROOT}/server/src/main.rs" -o "$BIN"
"$BIN" selftest >/dev/null
pass "build and selftest"

mkdir -p "$WORK/www"
printf 'hello from sshkit\n' > "$WORK/www/hello.txt"
printf '%s\n' "$TOKEN" > "$WORK/token"

cat > "$WORK/config.conf" <<EOF
listen = 127.0.0.1:${PORT}
public_url = http://127.0.0.1:${PORT}
token_file = ${WORK}/token
routes_file = ${WORK}/routes.conf
portal_title = sshkit integration
auth_user = admin
auth_pass = secret
ssh_path = /ssh
ssh_target = 127.0.0.1:${SSH_PORT}
ssh_user = root
ssh_public_host = 127.0.0.1
ssh_public_port = ${SSH_PORT}
max_conns = 32
verbose = true
EOF
printf '# routes\n' > "$WORK/routes.conf"

echo "==> starting fake sshd and http upstream"
python3 "${ROOT}/tests/fake_sshd.py" "$SSH_PORT" >"$WORK/fake.log" 2>&1 &
FAKE_PID=$!
python3 -m http.server "$HTTP_PORT" --bind 127.0.0.1 --directory "$WORK/www" >"$WORK/http.log" 2>&1 &
HTTP_PID=$!
sleep 0.7

echo "==> starting daemon"
"$BIN" serve --config "$WORK/config.conf" >"$WORK/daemon.log" 2>&1 &
DAEMON_PID=$!
wait_http "http://127.0.0.1:${PORT}/healthz" || {
    cat "$WORK/daemon.log" >&2
    fail "daemon health"
}
pass "health endpoint"

status=$(curl -s -o /dev/null -w '%{http_code}' "http://127.0.0.1:${PORT}/")
[ "$status" = "401" ] || fail "portal should require auth (got $status)"
pass "portal auth required"

curl -fsS -u admin:secret "http://127.0.0.1:${PORT}/" | grep -q "sshkit integration" \
    || fail "portal content"
pass "portal serves with auth"

echo "==> websocket bridge"
banner=$("$BIN" probe --host 127.0.0.1 --port "$PORT" --path /ssh --token "$TOKEN" --timeout 5)
case "$banner" in
    *"SSH-2.0-sshkit-test"*) ;;
    *) fail "unexpected banner: $banner" ;;
esac
pass "websocket probe: $banner"

banner=$("$BIN" probe --host 127.0.0.1 --port "$PORT" --path "/ssh/${TOKEN}" --token "" --timeout 5)
case "$banner" in
    *"SSH-2.0-sshkit-test"*) ;;
    *) fail "unexpected path-token banner: $banner" ;;
esac
pass "websocket path token: $banner"

if "$BIN" probe --host 127.0.0.1 --port "$PORT" --path /ssh --token wrong-token --timeout 3 >/dev/null 2>&1; then
    fail "bad token was accepted"
fi
pass "bad websocket token rejected"

echo "==> routes"
"$BIN" route add files "$HTTP_PORT" --path /r/files/ --config "$WORK/config.conf" >/dev/null
sleep 1.5
curl -fsS -u admin:secret "http://127.0.0.1:${PORT}/r/files/hello.txt" | grep -q "hello from sshkit" \
    || fail "route proxy"
pass "route proxy"

code=$(curl -s -o /dev/null -w '%{http_code}' -u admin:secret "http://127.0.0.1:${PORT}/r/files")
[ "$code" = "301" ] || fail "route redirect (got $code)"
pass "route redirect"

"$BIN" route list --config "$WORK/config.conf" | grep -q "files" || fail "route list"
pass "route list"

"$BIN" route remove files --config "$WORK/config.conf" >/dev/null
sleep 1.5
code=$(curl -s -o /dev/null -w '%{http_code}' -u admin:secret "http://127.0.0.1:${PORT}/r/files/hello.txt")
[ "$code" = "404" ] || fail "route removal (got $code)"
pass "route removal and hot reload"

echo "==> status"
"$BIN" status --config "$WORK/config.conf" | grep -q "health:      ok" || {
    "$BIN" status --config "$WORK/config.conf" >&2
    fail "status health"
}
pass "status command"

echo
echo "integration: all checks passed"
