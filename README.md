# setupssh

Persistent, low-resource control for an Ubuntu/Debian VM:

- **Direct SSH** over OpenSSH using a key and an `ssh://` link.
- **One public HTTPS port** that routes to internal HTTP services by path.
- **Rust router** (`sshkitd`, no external crates) with a small web portal.
- **WebSocket SSH fallback** for environments that only expose HTTPS.
- **systemd** service with automatic restart, low memory/CPU limits and reboot persistence.
- **CLI** (`sshkit`) for routes, tokens, status and diagnostics.

```
                    direct SSH (primary)
  phone / laptop ───────────────────────────────► VM sshd :22
                                                      ▲
                                                      │ 127.0.0.1
  browser ──https──► platform edge ──http──► sshkitd :18080
                                                      ├── /            portal (Basic auth)
                                                      ├── /r/<name>/   internal HTTP services
                                                      ├── /ssh         WebSocket ↔ sshd (fallback)
                                                      └── /healthz     unauthenticated health
```

Direct SSH does **not** depend on the router. If the VM has an inbound TCP port,
`ssh://root@host:22` works even when `sshkitd` is stopped.

---

## Quick start

On the VM, as root (ArtificialLabs browser terminal):

```bash
curl -fsSL https://raw.githubusercontent.com/JamalMellouki/setupssh/main/setup.sh \
  | sudo bash -s -- \
      --url 'https://app-hz1fumrdpg.ca-central-2.artificiallabs.net' \
      --generate-key
```

Then read the generated invite:

```bash
sudo cat /root/sshkit-invite.txt
```

It contains the private key, the `ssh://` link, the WebSocket URL/token and the
portal password. Save the key as `id_ed25519`, `chmod 600 id_ed25519`, and connect:

```bash
ssh -i ./id_ed25519 root@<host> -p <port>
```

If you already have a key, supply its public half instead of generating one:

```bash
curl -fsSL https://raw.githubusercontent.com/JamalMellouki/setupssh/main/setup.sh \
  | sudo bash -s -- \
      --url 'https://app-hz1fumrdpg.ca-central-2.artificiallabs.net' \
      --pubkey 'ssh-ed25519 AAAA... you@example'
```

Prefer to inspect the script before running it:

```bash
curl -fsSLO https://raw.githubusercontent.com/JamalMellouki/setupssh/main/setup.sh
less setup.sh
sudo bash setup.sh --url 'https://app.example.net' --pubkey "$(cat ~/.ssh/id_ed25519.pub)"
```

> The direct `ssh://` link works only if the VM has a public TCP port. Many
> app platforms expose only 80/443. In that case use the platform's own SSH
> endpoint if it provides one, or the WebSocket fallback described below.
> `setup.sh` prints the detected public IP; override it with
> `--ssh-public-host` and `--ssh-public-port` when the platform uses NAT or a
> different hostname.

---

## What the installer does

1. Installs `openssh-server`, `curl`, CA certificates and (only if needed) `rustc`.
2. Creates the system user `sshkit` and directories under `/etc/sshkit`.
3. Generates or authorizes an SSH key for `root` (or `--ssh-user`).
4. Configures OpenSSH with a drop-in at `/etc/ssh/sshd_config.d/00-sshkit.conf`:
   key-only authentication, no password login, `PermitRootLogin prohibit-password`,
   TCP forwarding enabled, X11 disabled.
5. Installs `sshkitd` to `/usr/local/bin/sshkitd` and links `/usr/local/bin/sshkit`.
6. Writes `/etc/sshkit/config.conf`, a random WebSocket token, a random portal
   password and an empty route table.
7. Installs and enables `sshkit.service` (`Restart=always`, `MemoryMax=64M`,
   `CPUQuota=50%`, unprivileged user, read-only system paths).
8. Restarts SSH and the router, tests a local key login, checks the public
   `/healthz`, and writes `/root/sshkit-invite.txt`.
9. Opens the SSH and router ports in `ufw`/`firewalld` when they are active.
   Cloud security groups are outside the VM and must be opened separately.

The installer is idempotent. Re-running it keeps existing secrets and routes
unless you pass `--rotate-token`, `--token`, `--auth-pass` or `--no-auth`.

---

## Access

### Direct SSH

The invite contains a link like:

```
ssh://root@203.0.113.10:22
```

OpenSSH cannot embed a private key in a URI, so pass it with `-i`:

```bash
ssh -i ./id_ed25519 'ssh://root@203.0.113.10:22'
# or
ssh -i ./id_ed25519 -p 22 root@203.0.113.10
```

Useful client config (`~/.ssh/config`) so later commands are just `ssh lab`:

```sshconfig
Host lab
    HostName 203.0.113.10
    Port 22
    User root
    IdentityFile ~/keys/id_ed25519
    IdentitiesOnly yes
```

Then:

```bash
ssh lab
scp file lab:/root/
ssh -L 5432:127.0.0.1:5432 lab
```

### WebSocket fallback

`https://<app>/ssh` is a WebSocket ↔ TCP bridge to `127.0.0.1:22`. It is useful
when the platform can only reach the VM over HTTPS. It needs a WebSocket-capable
SSH client; the optional `sshkit.py` in this repository is one (Python 3.8+,
standard library only):

```bash
python3 sshkit.py keygen --name lab
python3 sshkit.py import --invite '<base64 invite>'
python3 sshkit.py doctor lab
python3 sshkit.py connect lab
python3 sshkit.py run lab 'uptime'
python3 sshkit.py tunnel lab -L 5432:127.0.0.1:5432
```

This fallback is **not** plain `ssh`; plain OpenSSH has no built-in WebSocket
transport. Use it only when direct SSH is unavailable.

The generated `/root/sshkit-invite.txt` includes a ready-to-paste
`Client invite (sshkit.py)` string. The WebSocket endpoint accepts the token in
`X-SSHKit-Token`, `?token=`, `Authorization: Bearer`, or the path
`/ssh/<token>`. The path form works through proxies that strip custom headers
and query strings. `sshkit.py` sends both headers; its generated invite uses the
path form.

### Portal and routes

Open `https://app.example.net/` and authenticate with the portal user/password
from the invite. The portal lists configured services.

```bash
sshkit route add files 8081                 # https://host/r/files/ -> 127.0.0.1:8081
sshkit route add app 3000 --path /r/app/ --keep-prefix
sshkit route add api 9000 --no-ws
sshkit route list
sshkit route remove files
```

Default behavior:

- The path must look like `/r/<name>/` and ends with `/`.
- The prefix is **stripped** before forwarding (`/r/files/a` → `/a`).
  Use `--keep-prefix` if the upstream expects `/r/files/a`.
- WebSocket passthrough is enabled by default; `--no-ws` disables it.
- Changes are written atomically and the daemon reloads within about a second.
  No restart is required.

Routes only proxy to `127.0.0.1:<port>`; they cannot be pointed at arbitrary
remote hosts. This keeps the router from becoming an open proxy.

---

## CLI reference

```text
sshkit status                  service, config, health, routes
sshkit doctor [--url URL]      full diagnostics including public health
sshkit invite [--show-token]   print links and token
sshkit probe                   WebSocket → SSH banner test
sshkit route add NAME PORT [--path /r/NAME/] [--no-ws] [--keep-prefix] [--force]
sshkit route remove NAME
sshkit route list
sshkit token rotate            rotate the WebSocket token
sshkit selftest                built-in crypto/parser/config tests
```

All commands accept `--config PATH` (default `/etc/sshkit/config.conf`).

Installer actions:

```bash
sudo bash setup.sh --status
sudo bash setup.sh --probe
sudo bash setup.sh --update
sudo bash setup.sh --uninstall          # keeps config
sudo bash setup.sh --uninstall --purge  # removes config, keys, user
```

---

## Configuration

`/etc/sshkit/config.conf` is line-oriented and safe to edit by hand:

```ini
listen = 0.0.0.0:18080
public_url = https://app.example.net
token_file = /etc/sshkit/ws.token
routes_file = /etc/sshkit/routes.conf
portal_title = sshkit
auth_user = admin
auth_pass = <random>
ssh_path = /ssh
ssh_target = 127.0.0.1:22
ssh_user = root
ssh_public_host = 203.0.113.10
ssh_public_port = 22
max_conns = 128
verbose = false
```

`/etc/sshkit/routes.conf`:

```text
# name port path ws strip
files 8081 /r/files/ ws strip
app   3000 /r/app/   ws keep
```

The daemon watches the config, routes and token files. A valid change is applied
automatically; an invalid change is logged and the previous config stays active.

### Files and permissions

| Path | Purpose | Mode |
| --- | --- | --- |
| `/usr/local/bin/sshkitd` | router and CLI | `755` |
| `/usr/local/bin/sshkit` | symlink to `sshkitd` | `755` |
| `/etc/sshkit/config.conf` | settings | `640 root:sshkit` |
| `/etc/sshkit/routes.conf` | route table | `644` |
| `/etc/sshkit/ws.token` | WebSocket token | `640 root:sshkit` |
| `/etc/systemd/system/sshkit.service` | service unit | `644` |
| `/root/sshkit-access/id_ed25519` | generated key (optional) | `600` |
| `/root/sshkit-invite.txt` | links, key and passwords | `600` |
| `/var/lib/sshkit` | service state | `750 sshkit:sshkit` |

Secrets stay on the server. They are never written to this repository.

---

## Persistence and operations

Both services are enabled at boot:

```bash
systemctl is-enabled ssh sshkit
systemctl status sshkit --no-pager
journalctl -u sshkit -n 100 --no-pager
systemctl restart sshkit
```

`sshkitd` handles `SIGTERM` for shutdown and `SIGHUP` for a forced reload.
`Restart=always` recovers from crashes. The service runs as the unprivileged
`sshkit` user with no capabilities, a private `/tmp`, a read-only system and a
64 MB memory cap.

Update to the latest release/source:

```bash
sudo bash setup.sh --update
```

The installer first tries a prebuilt static binary from GitHub Releases, then
falls back to building with the system `rustc`. A failed start automatically
restores the previous binary.

---

## Security notes

- **SSH:** public-key authentication only by default, root login restricted to
  keys. Password authentication is disabled unless `--keep-password-auth` is
  passed. Verify the host key fingerprint printed in the invite on first use.
- **Router:** the portal and HTTP routes use Basic auth. The WebSocket endpoint
  requires `X-SSHKit-Token: <token>` or `?token=<token>`. Prefer the header; query
  strings can appear in proxy logs.
- **Transport:** TLS is terminated by the platform edge. Traffic between the
  edge and `127.0.0.1:18080` is plain HTTP on the VM network. Do not expose port
  18080 directly to the internet; let the platform proxy reach it.
- **Least privilege:** the service user cannot read the generated private key
  under `/root`. Upstream routes are loopback-only.
- **Rate limiting:** `max_conns` limits concurrent connections. There is no
  per-IP rate limiter; use the platform firewall or `ufw` for that.

If the VM is compromised, rotate the token and the SSH key:

```bash
sshkit token rotate
sudo rm -f /root/.ssh/authorized_keys   # only if you know what you are doing
```

---

## Troubleshooting

### `ssh://` times out

1. Confirm the VM has an inbound public port:
   ```bash
   ss -ltnp | grep -E ':(22|18080)'
   curl -sS https://api.ipify.org; echo
   ```
2. Check the platform dashboard for an SSH endpoint or TCP mapping. The app
   hostname may only proxy HTTP; it is not necessarily the SSH host.
3. Open the port in the cloud firewall/security group.
4. Try the IPv6 link if the VM has a global IPv6 address; `setup.sh` prints it.
5. Override the advertised endpoint:
   ```bash
   sudo bash setup.sh --update --ssh-public-host <real-host> --ssh-public-port <real-port>
   ```
   or edit `ssh_public_host` / `ssh_public_port` in `/etc/sshkit/config.conf`.

### `Permission denied (publickey)`

```bash
sudo sshd -T | grep -E '^(port|permitrootlogin|passwordauthentication|pubkeyauthentication|authorizedkeysfile)'
sudo ls -la /root/.ssh /root/.ssh/authorized_keys
sudo tail -n 50 /var/log/auth.log 2>/dev/null || sudo journalctl -u ssh -n 50 --no-pager
ssh -vvv -i ./id_ed25519 root@host
```

Make sure the private key is `chmod 600` and matches the public key in
`authorized_keys`.

### Portal returns 401

Use the credentials from `/root/sshkit-invite.txt`, or read them:

```bash
sudo awk -F' = ' '/^(auth_user|auth_pass)/ {print}' /etc/sshkit/config.conf
```

### Route returns 502

The upstream is not listening on `127.0.0.1:<port>`:

```bash
curl -v http://127.0.0.1:8081/
ss -ltnp | grep 8081
```

### Router does not start

```bash
sudo /usr/local/bin/sshkitd doctor --config /etc/sshkit/config.conf
sudo journalctl -u sshkit -n 80 --no-pager
sudo ss -ltnp | grep 18080
```

A common cause is another process already using port 18080. Stop it, or install
with `--port <free-port>` and point the platform route at that port.

### WebSocket probe fails

```bash
sshkit probe
curl -i https://app.example.net/healthz
curl -i -H 'Connection: Upgrade' -H 'Upgrade: websocket' \
  -H 'Sec-WebSocket-Version: 13' -H 'Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==' \
  -H "X-SSHKit-Token: $(sudo cat /etc/sshkit/ws.token)" \
  https://app.example.net/ssh
```

A `101` means the platform forwards WebSocket upgrades. A `403` means the token
is wrong. A `426` means the request was not an upgrade. A `502` means local
`sshd` is unreachable.

---

## Development

Requirements: Rust (any recent stable), Bash, Python 3 (tests only), ShellCheck.

```bash
# build without Cargo
rustc --edition 2021 -O server/src/main.rs -o sshkitd

# or with Cargo
cargo build --release --manifest-path server/Cargo.toml

./sshkitd selftest
bash tests/integration.sh
shellcheck -S warning setup.sh
cargo test --manifest-path server/Cargo.toml
```

The integration test starts a fake sshd, a local HTTP upstream and `sshkitd`,
then exercises health, auth, WebSocket probe, token rejection, route proxying,
redirects, hot reload and status.

Release tags (`v*`) build static `sshkitd-x86_64` and `sshkitd-aarch64` binaries
with `cross` and attach them to the GitHub release. The installer verifies the
ELF header and runs `--version` before using a downloaded binary.

Repository layout:

```text
setup.sh                 installer / updater / uninstaller
server/src/              dependency-free Rust daemon and CLI
server/Cargo.toml        optional Cargo build
sshkit.py                optional portable WebSocket SSH client
tests/                   fake sshd + end-to-end integration test
.github/workflows/       CI and release builds
```

---

## License

MIT. See [LICENSE](LICENSE).
