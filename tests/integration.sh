#!/usr/bin/env bash
# End-to-end integration test for sshkitd. Runs on any Linux with curl.
set -Eeuo pipefail

ROOT="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." >/dev/null 2>&1 && pwd)"
BIN="${ROOT}/target/sshkitd-test"
WORK="$(mktemp -d /tmp/sshkit-it.XXXXXX)"
ROUTER_PID=""
API_PID=""
NODE_API_PID=""
HTTP_PID=""
SLEEP_PID=""
PORT="18980"
API_PORT="18981"
NODE_PORT="18983"
NODE_API_PORT="18984"
HTTP_PORT="18982"
API_KEY="$(head -c 128 /dev/urandom | od -An -tx1 | tr -d ' \n')"
NODE_API_KEY="$(head -c 128 /dev/urandom | od -An -tx1 | tr -d ' \n')"
NODE_NAME="node1"
JOIN_TOKEN="$(head -c 32 /dev/urandom | od -An -tx1 | tr -d ' \n')"

cleanup() {
    [ -n "$ROUTER_PID" ] && kill "$ROUTER_PID" 2>/dev/null || true
    [ -n "$API_PID" ] && kill "$API_PID" 2>/dev/null || true
    [ -n "$NODE_API_PID" ] && kill "$NODE_API_PID" 2>/dev/null || true
    [ -n "$HTTP_PID" ] && kill "$HTTP_PID" 2>/dev/null || true
    [ -n "$SLEEP_PID" ] && kill "$SLEEP_PID" 2>/dev/null || true
    wait 2>/dev/null || true
    rm -rf "$WORK"
}
trap cleanup EXIT

pass() { printf '[ok]   %s\n' "$*"; }
fail() { printf '[fail] %s\n' "$*" >&2; exit 1; }

wait_http() {
    local url="$1" tries=60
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

mkdir -p "$WORK/www" "$WORK/data"
printf 'hello from sshkit\n' > "$WORK/www/hello.txt"
printf 'download me\n' > "$WORK/data/hello.txt"
printf '%s\n' "$API_KEY" > "$WORK/api.key"
chmod 600 "$WORK/api.key"

cat > "$WORK/config.conf" <<EOF
listen = 127.0.0.1:${PORT}
public_url = http://127.0.0.1:${PORT}
routes_file = ${WORK}/routes.conf
portal_title = sshkit integration
auth_user = admin
auth_pass = secret
api_port = ${API_PORT}
verbose = true
EOF
printf '# routes\n' > "$WORK/routes.conf"

printf '%s\n' "$NODE_API_KEY" > "$WORK/node.key"
chmod 600 "$WORK/node.key"
printf '%s\n' "$JOIN_TOKEN" > "$WORK/join.token"
chmod 600 "$WORK/join.token"
export SSHKIT_NODES_FILE="$WORK/nodes.conf"
export SSHKIT_JOIN_TOKEN_FILE="$WORK/join.token"
cat > "$WORK/node.conf" <<EOF
listen = 127.0.0.1:${NODE_PORT}
public_url = http://127.0.0.1:${NODE_PORT}
routes_file = ${WORK}/node-routes.conf
portal_title = sshkit node
auth_user = admin
auth_pass = nodesecret
api_port = ${NODE_API_PORT}
verbose = true
EOF
printf '# routes\n' > "$WORK/node-routes.conf"

echo "==> starting API and router"
"$BIN" api --config "$WORK/config.conf" --bind "127.0.0.1:${API_PORT}" \
    --key-file "$WORK/api.key" --data-dir "$WORK/state" --log-file "$WORK/api.log" \
    >"$WORK/api.out" 2>&1 &
API_PID=$!
"$BIN" api --config "$WORK/node.conf" --bind "127.0.0.1:${NODE_API_PORT}" \
    --key-file "$WORK/node.key" --data-dir "$WORK/node-state" --log-file "$WORK/node.log" \
    >"$WORK/node.out" 2>&1 &
NODE_API_PID=$!
"$BIN" serve --config "$WORK/config.conf" >"$WORK/router.out" 2>&1 &
ROUTER_PID=$!
wait_http "http://127.0.0.1:${API_PORT}/api/help" || true
wait_http "http://127.0.0.1:${NODE_API_PORT}/api/help" || true
wait_http "http://127.0.0.1:${PORT}/healthz" || {
    cat "$WORK/router.out" "$WORK/api.out" >&2
    fail "router health"
}
pass "health endpoint"

code=$(curl -s -o /dev/null -w '%{http_code}' "http://127.0.0.1:${PORT}/")
[ "$code" = "401" ] || fail "portal should require auth (got $code)"
pass "portal auth required"

curl -fsS -u admin:secret "http://127.0.0.1:${PORT}/" | grep -q "sshkit integration" \
    || fail "portal content"
pass "portal serves with auth"

echo "==> API authentication"
code=$(curl -s -o /dev/null -w '%{http_code}' "http://127.0.0.1:${API_PORT}/api/help")
[ "$code" = "401" ] || fail "API must reject missing key (got $code)"
code=$(curl -s -o /dev/null -w '%{http_code}' -H "Authorization: Bearer wrong" "http://127.0.0.1:${API_PORT}/api/help")
[ "$code" = "401" ] || fail "API must reject a wrong key (got $code)"
code=$(curl -s -o /dev/null -w '%{http_code}' -u admin:secret "http://127.0.0.1:${API_PORT}/api/help")
[ "$code" = "401" ] || fail "API must reject Basic auth (got $code)"
code=$(curl -s -o /dev/null -w '%{http_code}' "http://127.0.0.1:${API_PORT}/api/help?token=${API_KEY}")
[ "$code" = "401" ] || fail "API must reject a query token (got $code)"
curl -fsS -H "Authorization: Bearer ${API_KEY}" "http://127.0.0.1:${API_PORT}/api/help" | grep -q "/api/exec" \
    || fail "API help with the key"
pass "API accepts only the Bearer key"

echo "==> API through the public router"
curl -fsS -H "Authorization: Bearer ${API_KEY}" "http://127.0.0.1:${PORT}/api/help" | grep -q "/api/exec" \
    || fail "API proxy"
code=$(curl -s -o /dev/null -w '%{http_code}' "http://127.0.0.1:${PORT}/api/help")
[ "$code" = "401" ] || fail "API proxy must preserve auth (got $code)"
body=$(curl -fsS -H "Authorization: Bearer ${API_KEY}" \
    --data-urlencode "cmd=printf 'through-router'" \
    "http://127.0.0.1:${PORT}/api/exec")
case "$body" in
    *through-router*) ;;
    *) fail "exec through router: $body" ;;
esac
printf 'routed upload\n' > "$WORK/routed.txt"
curl -fsS -H "Authorization: Bearer ${API_KEY}" \
    --data-binary @"$WORK/routed.txt" \
    "http://127.0.0.1:${PORT}/api/upload?path=${WORK}/data/routed.txt" >/dev/null \
    || fail "upload through router"
curl -fsS -H "Authorization: Bearer ${API_KEY}" \
    "http://127.0.0.1:${PORT}/api/download?path=${WORK}/data/routed.txt" \
    | grep -q "routed upload" || fail "download through router"
pass "API proxy forwards Bearer auth, bodies and responses"

echo "==> exec"
body=$(curl -fsS -H "Authorization: Bearer ${API_KEY}" \
    --data-urlencode "cmd=printf 'hello-api'" \
    "http://127.0.0.1:${API_PORT}/api/exec")
case "$body" in
    *hello-api*"[exit code: 0]"*) ;;
    *) fail "exec output: $body" ;;
esac
pass "exec captures output and exit code"

body=$(curl -fsS -H "Authorization: Bearer ${API_KEY}" \
    --data-urlencode "cmd=sleep 5" --data-urlencode "timeout=1" \
    "http://127.0.0.1:${API_PORT}/api/exec")
case "$body" in
    *"timeout after 1s"*|*"exit code: 124"*) ;;
    *) fail "exec timeout: $body" ;;
esac
pass "exec enforces the timeout"

echo "==> status and processes"
curl -fsS -H "Authorization: Bearer ${API_KEY}" "http://127.0.0.1:${API_PORT}/api/status" | grep -q "host:" \
    || fail "status"
curl -fsS -H "Authorization: Bearer ${API_KEY}" "http://127.0.0.1:${API_PORT}/api/processes" | grep -q "PID" \
    || fail "processes"
pass "status and processes"

echo "==> files, download and upload"
curl -fsS -H "Authorization: Bearer ${API_KEY}" \
    "http://127.0.0.1:${API_PORT}/api/files?path=${WORK}/data" | grep -q "hello.txt" \
    || fail "file listing"
curl -fsS -H "Authorization: Bearer ${API_KEY}" \
    "http://127.0.0.1:${API_PORT}/api/download?path=${WORK}/data/hello.txt" | grep -q "download me" \
    || fail "download"
printf 'uploaded body\n' > "$WORK/upload.txt"
curl -fsS -H "Authorization: Bearer ${API_KEY}" \
    --data-binary @"$WORK/upload.txt" \
    "http://127.0.0.1:${API_PORT}/api/upload?path=${WORK}/data/new.txt" >/dev/null \
    || fail "upload"
grep -q "uploaded body" "$WORK/data/new.txt" || fail "upload content"
code=$(curl -s -o /dev/null -w '%{http_code}' -H "Authorization: Bearer ${API_KEY}" \
    --data-binary @"$WORK/upload.txt" \
    "http://127.0.0.1:${API_PORT}/api/upload?path=${WORK}/data/new.txt")
[ "$code" = "409" ] || fail "upload overwrite should require overwrite=1 (got $code)"
curl -fsS -H "Authorization: Bearer ${API_KEY}" \
    --data-binary $'replaced body\n' \
    "http://127.0.0.1:${API_PORT}/api/upload?path=${WORK}/data/new.txt&overwrite=1" >/dev/null \
    || fail "upload overwrite"
grep -q "replaced body" "$WORK/data/new.txt" || fail "upload overwrite content"
pass "files, download and upload"

echo "==> kill confirmation"
sleep 60 &
SLEEP_PID=$!
code=$(curl -s -o /dev/null -w '%{http_code}' -H "Authorization: Bearer ${API_KEY}" \
    --data-urlencode "pid=${SLEEP_PID}" "http://127.0.0.1:${API_PORT}/api/kill")
[ "$code" = "409" ] || fail "kill without confirmation (got $code)"
curl -fsS -H "Authorization: Bearer ${API_KEY}" -H "Confirm: yes" \
    --data-urlencode "pid=${SLEEP_PID}" "http://127.0.0.1:${API_PORT}/api/kill" >/dev/null \
    || fail "kill with confirmation"
sleep 0.2
if kill -0 "$SLEEP_PID" 2>/dev/null; then fail "process still alive"; fi
SLEEP_PID=""
pass "kill requires Confirm: yes"

echo "==> routes"
python3 -m http.server "$HTTP_PORT" --bind 127.0.0.1 --directory "$WORK/www" >"$WORK/http.log" 2>&1 &
HTTP_PID=$!
sleep 0.5
"$BIN" route add files "$HTTP_PORT" --path /r/files/ --config "$WORK/config.conf" >/dev/null
sleep 1.5
curl -fsS -u admin:secret "http://127.0.0.1:${PORT}/r/files/hello.txt" | grep -q "hello from sshkit" \
    || fail "route proxy"
code=$(curl -s -o /dev/null -w '%{http_code}' -u admin:secret "http://127.0.0.1:${PORT}/r/files")
[ "$code" = "301" ] || fail "route redirect (got $code)"
code=$(curl -s -o /dev/null -w '%{http_code}' "http://127.0.0.1:${PORT}/r/files")
[ "$code" = "401" ] || fail "route redirect must require auth (got $code)"
pass "route proxy, redirect and auth"

echo "==> removed SSH endpoint"
code=$(curl -s -o /dev/null -w '%{http_code}' "http://127.0.0.1:${PORT}/ssh")
[ "$code" = "404" ] || fail "/ssh should be 404 (got $code)"
pass "/ssh is gone"

echo "==> sub-nodes"
code=$(curl -s -o /dev/null -w '%{http_code}' -X POST \
    -H "X-Join-Token: wrong" \
    --data-urlencode "name=${NODE_NAME}" \
    --data-urlencode "url=http://127.0.0.1:${NODE_API_PORT}" \
    --data-urlencode "key=${NODE_API_KEY}" \
    "http://127.0.0.1:${PORT}/api/join")
[ "$code" = "401" ] || fail "join must reject a wrong token (got $code)"
curl -fsS -X POST -H "X-Join-Token: ${JOIN_TOKEN}" \
    --data-urlencode "name=${NODE_NAME}" \
    --data-urlencode "url=http://127.0.0.1:${NODE_API_PORT}" \
    --data-urlencode "key=${NODE_API_KEY}" \
    "http://127.0.0.1:${PORT}/api/join" | grep -q "joined ${NODE_NAME}" \
    || fail "join through router"
nodes_body=$(curl -fsS -H "Authorization: Bearer ${API_KEY}" \
    "http://127.0.0.1:${API_PORT}/api/nodes")
case "$nodes_body" in
    *"${NODE_NAME}"*"http://127.0.0.1:${NODE_API_PORT}"*) ;;
    *) fail "nodes list: $nodes_body" ;;
esac
if printf '%s' "$nodes_body" | grep -q "$NODE_API_KEY"; then
    fail "nodes list leaked the API key"
fi
code=$(curl -s -o /dev/null -w '%{http_code}' \
    "http://127.0.0.1:${API_PORT}/api/nodes")
[ "$code" = "401" ] || fail "/api/nodes must require Bearer (got $code)"
"$BIN" node list --check | grep -q "ok" || fail "node list --check"
"$BIN" node status "$NODE_NAME" | grep -q "host:" || fail "node status"
"$BIN" node exec "$NODE_NAME" -- printf 'node-exec' | grep -q "node-exec" \
    || fail "node exec"
curl -fsS -H "Authorization: Bearer ${API_KEY}" \
    --data-urlencode "name=${NODE_NAME}" \
    --data-urlencode "cmd=printf node-api" \
    "http://127.0.0.1:${API_PORT}/api/node" | grep -q "node-api" \
    || fail "api node exec"
code=$(curl -s -o /dev/null -w '%{http_code}' \
    --data-urlencode "name=${NODE_NAME}" --data-urlencode "cmd=id" \
    "http://127.0.0.1:${API_PORT}/api/node")
[ "$code" = "401" ] || fail "/api/node must require Bearer (got $code)"
"$BIN" node api "$NODE_NAME" GET /api/status | grep -q "host:" || fail "node api"
printf 'node file\n' > "$WORK/node-local.txt"
"$BIN" node upload "$NODE_NAME" "$WORK/node-local.txt" "$WORK/node-remote.txt" >/dev/null \
    || fail "node upload"
grep -q "node file" "$WORK/node-remote.txt" || fail "node upload content"
"$BIN" node download "$NODE_NAME" "$WORK/node-remote.txt" "$WORK/node-back.txt" >/dev/null \
    || fail "node download"
cmp -s "$WORK/node-local.txt" "$WORK/node-back.txt" || fail "node download content"
if "$BIN" node download "$NODE_NAME" "$WORK/node-missing.txt" "$WORK/node-missing-local.txt" >/dev/null 2>&1; then
    fail "node download must fail for a missing file"
fi
[ ! -e "$WORK/node-missing-local.txt" ] || fail "node download left an error file"
"$BIN" node doctor | grep -q "all checks passed" || fail "node doctor"
"$BIN" node remove "$NODE_NAME" --yes >/dev/null || fail "node remove"
"$BIN" node list | grep -q "no nodes" || fail "node list after remove"
pass "join, list, status, exec, api, files and remove"

echo "==> audit log"
[ -s "$WORK/api.log" ] || fail "audit log is empty"
if grep -q "$API_KEY" "$WORK/api.log"; then fail "audit log contains the API key"; fi
pass "audit log exists and does not contain the key"

echo "==> docker (optional)"
if command -v docker >/dev/null 2>&1; then
    code=$(curl -s -o /dev/null -w '%{http_code}' -H "Authorization: Bearer ${API_KEY}" "http://127.0.0.1:${API_PORT}/api/docker")
    [ "$code" = "200" ] || fail "docker endpoint (got $code)"
    pass "docker endpoint"
else
    pass "docker not installed; endpoint not tested"
fi

status_output=$("$BIN" status --config "$WORK/config.conf")
case "$status_output" in
    *"router:"*"ok"*) ;;
    *)
        printf '%s\n' "$status_output" >&2
        fail "status command"
        ;;
esac
pass "status command"

echo
echo "integration: all checks passed"
