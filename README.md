# sshkit

Persistent, single-port control for an Ubuntu/Debian VM.

- **Root HTTP control API** over the public HTTPS URL; plain `curl`, nothing to install on the client.
- **One public port** (`18080`) for the API, the portal and internal HTTP services by path.
- **No SSH bridge, no WebSocket terminal, no client script.** OpenSSH and port `22` are left untouched.
- **systemd services** (`sshkit`, `sshkit-api`) enabled at boot with `Restart=always`.
- **Sub-nodes**: register extra Docker hosts with one command and control them
  from `sshkit node …` on the main node.
- **Dependency-free Rust daemon** (`sshkitd`) with a small optional status portal.

```
 phone / laptop / CI
        │  HTTPS (platform edge terminates TLS)
        ▼
   platform proxy ──► sshkitd :18080
                         ├── /                 status portal (Basic auth)
                         ├── /api/…            root control API (Bearer key) ──► 127.0.0.1:18081
                         ├── /r/<name>/…       internal HTTP services (Basic auth) ──► 127.0.0.1:18082+
                         └── /healthz          unauthenticated health
```

Only `18080` needs to be reachable from the platform. The API listens on
`127.0.0.1:18081`; routes point at loopback services on `18082` and up.

---

## Quick start

On the VM, as root (ArtificialLabs browser terminal):

```bash
curl -fsSL https://raw.githubusercontent.com/JamalMellouki/setupssh/main/setup.sh \
  | sudo bash -s -- --url 'https://app.example.net'
```

The installer prints the 256-character API key once and writes it, together with
ready-to-run examples, to:

```text
/root/sshkit-api.txt        mode 600
```

The key itself is also stored on the server at `/etc/sshkit/api.key` (mode `600`,
root) and is never written to this repository or to the router logs.

Update an existing installation (keeps the key, routes and portal password):

```bash
curl -fsSLO https://raw.githubusercontent.com/JamalMellouki/setupssh/main/setup.sh
sudo bash setup.sh --update
```

Inspect the installer before running it if you prefer:

```bash
less setup.sh
sudo bash setup.sh --url 'https://app.example.net'
```

---

## Sub-nodes (Docker hosts)

A sub-node is a second Ubuntu/Debian VM that runs the same `sshkitd` router and
root API, plus Docker for user containers. The main node keeps a registry in
`/etc/sshkit/nodes.conf` (mode `600`) with one line per node:

```text
name<TAB>public url<TAB>API key<TAB>added
```

The API keys are never returned by `/api/nodes`; only the main node can read
the registry. Joining requires the cluster join token stored on the main node
at `/etc/sshkit/join.token` (mode `600`). Rotate it with
`sshkit node token --rotate`; the API restarts itself so the new token applies.

### 1. Update the main node and read its join token

```bash
curl -fsSLO https://raw.githubusercontent.com/JamalMellouki/setupssh/main/setup.sh
sudo bash setup.sh --update
sudo sshkit node token
```

`setup.sh --update` keeps the existing API key, portal password and registry.

### 2. Install the sub-node with one command

Run this on the new VM, as root, in the platform browser terminal:

```bash
sudo URL='https://node1.example.net' JOIN='<join-token>' \
  bash -c "$(curl -fsSL https://raw.githubusercontent.com/JamalMellouki/setupssh/main/nodes/setup.sh)"
```

`URL` is the node's own public HTTPS URL (the platform route to port `18080`),
not the main node's URL. The installer:

- grows the root partition/filesystem to use the disk;
- creates a swap file (4 GiB for a typical 4 GiB VM) and 50% zram with zstd;
- removes snapd, multipath, modem-manager, fwupd, apport, udisks and other
  services that are not needed on a Docker host; `sshd` and port `22` are not
  modified;
- installs Docker with log rotation, a private `sshkit-net` bridge and
  `DOCKER-USER` rules that keep container addresses off the public interface;
- installs the normal `sshkit` router/API and opens only `22/tcp` and
  `18080/tcp`;
- registers itself with the main node and verifies the control API.

The node writes its own key, portal password and control examples to
`/root/sshkit-node.txt` (mode `600`).

### 3. Control it from the main node

```bash
sshkit node list --check
sshkit node status node1
sshkit node exec node1 -- docker ps
sshkit node services node1
sshkit node logs node1 --unit docker --lines 200
sshkit node docker node1 list
sshkit node route node1 add app 18082
sshkit node route node1 list
sshkit node files node1 /var/lib/docker
sshkit node download node1 /var/log/sshkit/api.log ./api.log
sshkit node upload node1 ./backup.tar /root/backup.tar
sshkit node api node1 GET /api/status
sshkit node doctor
```

`node exec` supports `--timeout 1..600` and `--confirm` for actions that the
node API marks dangerous. `node route` is a thin wrapper around the node's own
`sshkit route` command; it is equivalent to `node exec node1 -- sshkit route …`
but quotes arguments for you.

### User containers

Each node ships `/usr/local/bin/sshkit-user`, a small wrapper that creates one
isolated container and one `/r/<name>/` route:

```bash
sshkit-user add alice nginx:alpine 18082
# public: https://node1.example.net/r/alice/  (portal Basic auth)
sshkit-user list
sshkit-user logs alice --tail 100
sshkit-user restart alice
sshkit-user remove alice --yes
```

The wrapper pins the container to the private `sshkit-net` network, publishes
the port on `127.0.0.1` only, sets `--cpus`, `--memory`, `--pids-limit`,
`--init` and `no-new-privileges`, and adds the router path. The main node can
run the same command remotely:

```bash
sshkit node exec node1 -- sshkit-user add alice nginx:alpine 18082
```

---

## What the installer does

1. Installs `ca-certificates`, `curl`, `tar` and, only if no prebuilt binary is
   available, `rustc`.
2. Creates the `sshkit` system user and the directories under `/etc/sshkit`,
   `/var/lib/sshkit` and `/var/log/sshkit`.
3. Generates a 256-character API key if `/etc/sshkit/api.key` does not exist.
4. Writes `/etc/sshkit/config.conf` and an empty `/etc/sshkit/routes.conf`.
5. Installs `sshkitd` to `/usr/local/bin/sshkitd` and links `/usr/local/bin/sshkit`.
6. Installs and enables:
   - `sshkit.service`: the unprivileged router on `0.0.0.0:18080`.
   - `sshkit-api.service`: the root API on `127.0.0.1:18081`.
7. Creates the sub-node join token (`/etc/sshkit/join.token`) and an empty
   node registry (`/etc/sshkit/nodes.conf`), both mode `600` and root-owned.
8. Starts both services, checks `/healthz` and `/api/help`, and verifies that the
   API rejects requests without the Bearer key.
9. Removes legacy sshkit artifacts: `/ssh` code is gone, the WebSocket token and
   old invite files are deleted, the sshkit `sshd_config.d` drop-in is removed,
   and only keys tagged `sshkit-managed` are removed from `authorized_keys`.
10. Writes `/root/sshkit-api.txt` with the key, join token, portal credentials
    and examples.

`sshd`, its configuration and port `22` are **not** modified. No backup of the
previous release is made before an update.

Re-running `setup.sh --update` is idempotent. Existing secrets are kept unless
you explicitly pass `--auth-pass`, new ports, or delete the key file.

---

## Control API

Base URL: `https://<app>/api`. Every request needs:

```http
Authorization: Bearer <256-character key>
```

Responses are plain text. `curl` is the only client required.

| Endpoint | Method | Purpose |
| --- | --- | --- |
| `/api/exec` | POST | Run `bash -lc` as root: `cmd=…`, optional `timeout=1..600` (default 60) |
| `/api/status` | GET | Host, kernel, uptime, load, memory, disk, systemd state |
| `/api/nodes` | GET | Registered sub-nodes (names, URLs, timestamps; never keys) |
| `/api/join` | POST | Node registration: `X-Join-Token: …`, `name=…`, `url=…`, `key=…` |
| `/api/node` | POST | Run `cmd=…` on a registered sub-node (`name=…`, optional `timeout`) |
| `/api/services` | GET | All systemd services |
| `/api/service` | POST | `unit=…`, `action=…` (any `systemctl` verb) |
| `/api/logs` | GET | `journalctl`, optional `lines=1..5000` and `unit=…` |
| `/api/files` | GET | Directory listing or file metadata: `path=/absolute/path` |
| `/api/download` | GET | Raw file download: `path=/absolute/file` (max 1 GiB) |
| `/api/upload` | POST | Raw body upload: `path=/absolute/file`, `overwrite=1` to replace (max 1 GiB) |
| `/api/processes` | GET | `ps` output |
| `/api/kill` | POST | `pid=…`, optional `signal=TERM` |
| `/api/docker` | GET | Containers and images |
| `/api/docker` | POST | `action=…`, `target=…`, optional `cmd=…` |
| `/api/help` | GET | Endpoint reference and examples |

### Examples

```bash
KEY='<256-character key>'
BASE='https://app.example.net'

# Run a command
curl -sS -H "Authorization: Bearer $KEY" \
  --data-urlencode 'cmd=hostname; uptime' "$BASE/api/exec"

# Longer command (up to 600 seconds)
curl -sS -H "Authorization: Bearer $KEY" \
  --data-urlencode 'cmd=apt-get update && apt-get -y upgrade' \
  --data-urlencode 'timeout=600' "$BASE/api/exec"

# Status, services, logs
curl -sS -H "Authorization: Bearer $KEY" "$BASE/api/status"
curl -sS -H "Authorization: Bearer $KEY" "$BASE/api/services"
curl -sS -H "Authorization: Bearer $KEY" "$BASE/api/logs?unit=nginx&lines=300"

# Restart and enable nginx; enable survives reboot
curl -sS -H "Authorization: Bearer $KEY" \
  --data-urlencode 'unit=nginx.service' --data-urlencode 'action=restart' \
  "$BASE/api/service"
curl -sS -H "Authorization: Bearer $KEY" \
  --data-urlencode 'unit=nginx.service' --data-urlencode 'action=enable' \
  "$BASE/api/service"

# Files
curl -sS -H "Authorization: Bearer $KEY" "$BASE/api/files?path=/root"
curl -sS -H "Authorization: Bearer $KEY" \
  "$BASE/api/download?path=/root/backup.tar" -o backup.tar
curl -sS -H "Authorization: Bearer $KEY" \
  --data-binary @backup.tar \
  "$BASE/api/upload?path=/root/backup.tar&overwrite=1"

# Processes and kill (confirmation required)
curl -sS -H "Authorization: Bearer $KEY" "$BASE/api/processes"
curl -sS -H "Authorization: Bearer $KEY" -H 'Confirm: yes' \
  --data-urlencode 'pid=1234' --data-urlencode 'signal=TERM' "$BASE/api/kill"

# Docker
curl -sS -H "Authorization: Bearer $KEY" "$BASE/api/docker"
curl -sS -H "Authorization: Bearer $KEY" \
  --data-urlencode 'action=logs' --data-urlencode 'target=web' \
  "$BASE/api/docker"
curl -sS -H "Authorization: Bearer $KEY" -H 'Confirm: yes' \
  --data-urlencode 'action=prune' "$BASE/api/docker"

# Sub-nodes: list them and run a command on one
curl -sS -H "Authorization: Bearer $KEY" "$BASE/api/nodes"
curl -sS -H "Authorization: Bearer $KEY" \
  --data-urlencode 'name=node1' --data-urlencode 'cmd=docker ps' \
  "$BASE/api/node"
```

### Confirmations

These actions require the extra header `Confirm: yes`:

- `systemctl stop`, `disable`, `mask`, `kill`, `isolate`, `poweroff`, `reboot`
- `/api/kill` (any signal)
- `docker rm` and `docker prune`

Everything else, including arbitrary `exec`, file access, service start/restart/
enable and `docker exec`, does not.

### Limits

- `exec` timeout: 1–600 seconds, default 60. The response contains the combined
  stdout/stderr and a final `[exit code: N]` line.
- Upload and download: 1 GiB per request.
- No artificial limit on concurrent requests, command output size or request
  rate. TCP, disk and memory limits of the VM still apply.

---

## Portal and internal routes

`https://<app>/` is a status page protected by Basic auth. It lists the
configured routes; it does not execute commands and has no terminal.

`https://<app>/r/<name>/…` proxies to a local HTTP service. Add routes with:

```bash
sshkit route add files 8081                    # /r/files/ -> 127.0.0.1:8081
sshkit route add app 3000 --path /r/app/ --keep-prefix
sshkit route add api 9000 --no-ws
sshkit route list
sshkit route remove files
```

Defaults:

- Path must start with `/r/` and end with `/`; the name is limited to letters,
  digits, `-` and `_`.
- The prefix is stripped: `/r/files/a` becomes `/a` upstream. Use
  `--keep-prefix` to forward the full path.
- WebSocket passthrough is enabled for routes by default; `--no-ws` disables it.
- The config is reloaded within about a second; no restart is needed.
- Routes can only target `127.0.0.1:<port>` and ports `18082` and above.

Routes use Basic auth with the portal user and password. The `Authorization`
header is removed before forwarding to internal services.

---

## Persistence

Both units are enabled at boot and restart automatically:

```bash
systemctl is-enabled sshkit sshkit-api
systemctl status sshkit sshkit-api --no-pager
journalctl -u sshkit -n 100 --no-pager
journalctl -u sshkit-api -n 100 --no-pager
```

`sshkit` (router) runs as the unprivileged `sshkit` user with a read-only system
view. `sshkit-api` runs as root because `exec`, file access and service control
require it. The API key, config, routes, uploads and audit log live on disk:

| Path | Purpose | Mode |
| --- | --- | --- |
| `/usr/local/bin/sshkitd` | router and CLI | `755` |
| `/usr/local/bin/sshkit` | symlink to `sshkitd` | `755` |
| `/etc/sshkit/config.conf` | settings | `640 root:sshkit` |
| `/etc/sshkit/routes.conf` | route table | `644` |
| `/etc/sshkit/api.key` | 256-character API key | `600 root` |
| `/etc/sshkit/join.token` | sub-node join token | `600 root` |
| `/etc/sshkit/nodes.conf` | sub-node registry (includes node keys) | `600 root` |
| `/etc/systemd/system/sshkit.service` | router unit | `644` |
| `/etc/systemd/system/sshkit-api.service` | API unit | `644` |
| `/root/sshkit-api.txt` | key, password and examples | `600 root` |
| `/var/lib/sshkit` | API state and temporary files | `750` |
| `/var/log/sshkit/api.log` | audit log, 24-hour retention | `600 root` |

`/etc/sshkit/config.conf` is line-oriented:

```ini
listen = 0.0.0.0:18080
public_url = https://app.example.net
routes_file = /etc/sshkit/routes.conf
portal_title = sshkit
auth_user = admin
auth_pass = <password>
api_port = 18081
verbose = false
```

The daemon watches the config and routes files and reloads valid changes
automatically; an invalid change is logged and the previous config stays active.

---

## CLI

```text
sshkit status                  services, ports, key mode, health and routes
sshkit doctor [--url URL]      full diagnostics including public health
sshkit route add NAME PORT [--path /r/NAME/] [--no-ws] [--keep-prefix] [--force]
sshkit route remove NAME
sshkit route list
sshkit node token [--rotate]   print or rotate the sub-node join token
sshkit node list [--check]     registry; --check probes every node
sshkit node add NAME URL KEY   manual registration (normally done by join)
sshkit node remove NAME        remove from the registry (node is not touched)
sshkit node status [NAME]      remote status; --full prints the full response
sshkit node exec NAME [--timeout N] [--confirm] -- COMMAND
sshkit node services NAME
sshkit node logs NAME [--unit U] [--lines N]
sshkit node files NAME PATH
sshkit node docker NAME list | ACTION [TARGET] [--yes]
sshkit node route NAME add|remove|list ...
sshkit node api NAME METHOD PATH [--data k=v] [--confirm]
sshkit node download NAME REMOTE LOCAL
sshkit node upload NAME LOCAL REMOTE
sshkit node doctor
sshkit selftest                parser, crypto, config, API and node tests
```

All commands accept `--config PATH` (default `/etc/sshkit/config.conf`).
The node registry defaults to `/etc/sshkit/nodes.conf`; for tests it can be
overridden with `SSHKIT_NODES_FILE` and `SSHKIT_JOIN_TOKEN_FILE`.

Installer actions:

```bash
sudo bash setup.sh --status
sudo bash setup.sh --probe
sudo bash setup.sh --update
sudo bash setup.sh --uninstall          # keeps config and key
sudo bash setup.sh --uninstall --purge  # removes config, key, state and logs
```

---

## Security

The API key grants full root control: arbitrary commands, every file, every
systemd unit and Docker. Treat it as the root password.

- Transport is protected by the platform HTTPS edge. Do not expose `18080`
  directly to the internet; let the platform proxy reach it.
- The key is compared in constant time, is never printed by the API, and is
  redacted from `/api/logs` output. It is stored mode `600` in two places:
  `/etc/sshkit/api.key` and `/root/sshkit-api.txt`.
- The router strips `Authorization` before proxying to `/r/` services, so the
  portal password is not leaked upstream.
- `/healthz` is public and returns only `ok`.
- The portal and `/r/` use Basic auth with the password in
  `/etc/sshkit/config.conf`.
- The sub-node join token is a cluster secret: anyone who can reach `/api/join`
  with it can register a node and make the main node store an API key. Keep
  `/etc/sshkit/join.token` mode `600`, rotate it with
  `sshkit node token --rotate`, and re-join only nodes you trust. Registered
  node keys are stored in `/etc/sshkit/nodes.conf` mode `600`.
- There is deliberately no rate limit and no concurrency cap. If the key leaks,
  rotate it by deleting `/etc/sshkit/api.key`, running
  `sudo bash setup.sh --update`, and reading the new key from
  `/root/sshkit-api.txt`.
- `sshd` and port `22` are not touched by this project. The old WebSocket bridge
  and the sshkit SSH drop-in are removed during update.

---

## Troubleshooting

### The public URL returns 502

The router is not listening on `18080`, or the platform route points elsewhere:

```bash
sudo systemctl status sshkit --no-pager
sudo journalctl -u sshkit -n 80 --no-pager
sudo ss -ltnp | grep -E ':(18080|18081)'
curl -i http://127.0.0.1:18080/healthz
```

### `/api/help` returns 401

Send the exact key:

```bash
sudo cat /etc/sshkit/api.key
curl -i -H "Authorization: Bearer $(sudo cat /etc/sshkit/api.key)" \
  https://app.example.net/api/help
```

A Basic auth header or a `?token=` query is rejected on purpose.

### `/api/exec` returns 502

The API service is down:

```bash
sudo systemctl status sshkit-api --no-pager
sudo journalctl -u sshkit-api -n 80 --no-pager
sudo ss -ltnp | grep 18081
```

### Portal returns 401

Read the credentials:

```bash
sudo awk -F' = ' '/^(auth_user|auth_pass)/ {print}' /etc/sshkit/config.conf
```

### A route returns 502

The upstream is not listening:

```bash
curl -v http://127.0.0.1:8081/
sudo ss -ltnp | grep 8081
```

### The API key is lost

Delete the key file and update; a new 256-character key is generated and written
to `/root/sshkit-api.txt`:

```bash
sudo rm -f /etc/sshkit/api.key
sudo bash setup.sh --update
```

### `setup.sh` cannot download a binary

It falls back to building with the system `rustc`:

```bash
sudo apt-get install -y rustc
sudo bash setup.sh --update
```

---

## Development

Requirements: Rust (recent stable), Bash, Python 3 (integration test only),
ShellCheck.

```bash
# build without Cargo
rustc --edition 2021 -O server/src/main.rs -o sshkitd

# or with Cargo
cargo build --release --manifest-path server/Cargo.toml

./sshkitd selftest
bash tests/integration.sh
shellcheck -S warning setup.sh tests/integration.sh
cargo test --manifest-path server/Cargo.toml
```

The integration test starts the API, the router and a local HTTP upstream, then
exercises health, portal auth, Bearer-only authentication, proxying, `exec`,
timeouts, status, processes, files, upload/download, kill confirmation, route
redirects, audit logging and the removal of `/ssh`.

Release tags (`v*`) build static `sshkitd-x86_64` and `sshkitd-aarch64` binaries
with `cross` and attach them to the GitHub release. The installer verifies the
ELF header and runs `--version` before using a downloaded binary.

Repository layout:

```text
setup.sh                 main-node installer, updater, uninstaller
nodes/setup.sh           sub-node Docker-host installer
nodes/sshkit-user.sh     per-user container wrapper
server/src/              dependency-free Rust router, API and CLI
server/Cargo.toml        optional Cargo build
tests/integration.sh     end-to-end test (including node join/exec)
.github/workflows/       CI and release builds
```

---

## License

MIT. See [LICENSE](LICENSE).
