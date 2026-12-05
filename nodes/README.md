# sshkit sub-nodes

A sub-node is a Docker host that runs the same `sshkitd` router and API as the
main node and is controlled from the main node's `sshkit node` commands.

## One command

On the main node, update once and print the join token:

```bash
curl -fsSLO https://raw.githubusercontent.com/JamalMellouki/setupssh/main/setup.sh
sudo bash setup.sh --update
sudo sshkit node token
```

On the new Ubuntu/Debian VM, as root:

```bash
sudo URL='https://node1.example.net' JOIN='<join-token>' \
  bash -c "$(curl -fsSL https://raw.githubusercontent.com/JamalMellouki/setupssh/main/nodes/setup.sh)"
```

`URL` is the new node's own public HTTPS URL. `MAIN` defaults to the current
ArtificialLabs main node; pass `MAIN='https://main.example.net'` for another
deployment. `NAME` defaults to the sanitized hostname.

The installer is idempotent. `--update` keeps the existing API key and portal
password. `--status` shows Docker, swap, zram, disk and routes. Use
`--no-join` to install without registering, `--no-docker` for a router-only
node, `--no-grow` or `--no-cleanup` to opt out of those steps.

## Control from the main node

```bash
sshkit node list --check
sshkit node status node1
sshkit node exec node1 -- docker ps
sshkit node services node1
sshkit node logs node1 --unit docker --lines 200
sshkit node docker node1 list
sshkit node route node1 add app 18082
sshkit node files node1 /var/lib/docker
sshkit node download node1 /var/log/sshkit/api.log ./api.log
sshkit node upload node1 ./backup.tar /root/backup.tar
sshkit node api node1 GET /api/status
sshkit node doctor
```

The main registry is `/etc/sshkit/nodes.conf` (mode `600`). API keys are stored
there for outbound calls and are never returned by `/api/nodes`.

## Per-user containers

```bash
sshkit-user add alice nginx:alpine 18082
sshkit-user list
sshkit-user logs alice --tail 100
sshkit-user restart alice
sshkit-user remove alice --yes
```

The container is attached to `sshkit-net` (inter-container traffic disabled),
published on `127.0.0.1:18082` only, limited by `--cpus`, `--memory` and
`--pids-limit`, and exposed through `https://NODE/r/alice/` with the normal
portal Basic auth. The main node can run it remotely:

```bash
sshkit node exec node1 -- sshkit-user add alice nginx:alpine 18082
```

## Files on a sub-node

| Path | Purpose |
| --- | --- |
| `/etc/sshkit/node.conf` | node name, main URL, Docker root and join state |
| `/root/sshkit-node.txt` | API key, portal password and examples (mode `600`) |
| `/usr/local/bin/sshkit-user` | per-user container wrapper |
| `/etc/docker/daemon.json` | Docker data root and log limits |
| `/usr/local/sbin/sshkit-docker-guard` | blocks public access to container IPs |
| `/etc/systemd/system/sshkit-docker-guard.service` | applies the guard at boot |

Port `22` and `sshd` are not modified. Only `22/tcp` and `18080/tcp` are open;
`18081` is loopback-only.
