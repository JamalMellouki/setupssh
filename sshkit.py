#!/usr/bin/env python3
"""
sshkit - portable SSH client, WebSocket bridge and HTTP route manager.

Single file. Python 3.8+. Standard library only.

Client side:
    python3 sshkit.py keygen --name lab
    python3 sshkit.py import --invite '<base64>'
    python3 sshkit.py connect lab
    python3 sshkit.py run lab "docker ps"
    python3 sshkit.py tunnel lab -L 5432:127.0.0.1:5432

Server side (installed by setup.sh):
    python3 sshkit.py serve-ws --config /etc/sshkit/config.json
    python3 sshkit.py route-add NAME PORT
"""
from __future__ import annotations

import argparse
import asyncio
import base64
import hashlib
import hmac
import json
import os
import re
import shlex
import shutil
import socket
import ssl
import struct
import subprocess
import sys
import tempfile
import threading
import time
import urllib.parse
from pathlib import Path
from typing import Any, Dict, List, Optional, Tuple

APP = "sshkit"
VERSION = "1.0.2"
DEFAULT_SERVER_CONFIG = "/etc/sshkit/config.json"
DEFAULT_REMOTE_SSHKIT = "/opt/sshkit/sshkit.py"
WS_GUID = "258EAFA5-E914-47DA-95CA-C5AB0DC85B11"
MAX_FRAME = 2 * 1024 * 1024
PROFILE_NAME_RE = re.compile(r"^[A-Za-z0-9][A-Za-z0-9_.-]{0,63}$")
ROUTE_NAME_RE = re.compile(r"^[A-Za-z0-9][A-Za-z0-9_-]{0,31}$")


class CliError(Exception):
    """User-facing error."""


class WSError(CliError):
    def __init__(self, message: str, status: Optional[int] = None,
                 body: bytes = b"", headers: Optional[Dict[str, str]] = None):
        super().__init__(message)
        self.status = status
        self.body = body
        self.headers = headers or {}


def eprint(*args: Any) -> None:
    print(*args, file=sys.stderr, flush=True)


def fail(message: str, code: int = 2) -> "NoReturn":  # type: ignore[name-defined]
    eprint(f"sshkit: {message}")
    raise SystemExit(code)


# ---------------------------------------------------------------------------
# files, data directory and profile storage
# ---------------------------------------------------------------------------

def default_data_dir() -> Path:
    env = os.environ.get("SSHKIT_DATA_DIR")
    if env:
        return Path(env).expanduser().resolve()
    here = Path(__file__).resolve().parent
    try:
        if os.access(here, os.W_OK):
            return here
    except OSError:
        pass
    return (Path.home() / ".sshkit").resolve()


def ensure_dir(path: Path, mode: int = 0o700) -> Path:
    path.mkdir(parents=True, exist_ok=True)
    try:
        os.chmod(path, mode)
    except OSError:
        pass
    return path


def data_file(data_dir: Path) -> Path:
    return data_dir / "sshkit_data.json"


def keys_dir(data_dir: Path) -> Path:
    return data_dir / "keys"


def known_hosts_file(data_dir: Path) -> Path:
    return data_dir / "sshkit_known_hosts"


def read_json(path: Path, default: Any = None) -> Any:
    try:
        with open(path, "r", encoding="utf-8") as handle:
            return json.load(handle)
    except FileNotFoundError:
        return default
    except json.JSONDecodeError as exc:
        raise CliError(f"invalid JSON in {path}: {exc}") from exc


def atomic_write(path: Path, content: str, mode: int = 0o600) -> None:
    path = Path(path)
    ensure_dir(path.parent, 0o755)
    fd, tmp_name = tempfile.mkstemp(prefix=f".{path.name}.", dir=str(path.parent))
    tmp = Path(tmp_name)
    try:
        with os.fdopen(fd, "w", encoding="utf-8", newline="\n") as handle:
            handle.write(content)
            handle.flush()
            os.fsync(handle.fileno())
        os.chmod(tmp, mode)
        os.replace(tmp, path)
    finally:
        if tmp.exists():
            try:
                tmp.unlink()
            except OSError:
                pass


def write_json(path: Path, obj: Any, mode: int = 0o600) -> None:
    atomic_write(path, json.dumps(obj, ensure_ascii=False, indent=2) + "\n", mode)


def load_data(data_dir: Path) -> Dict[str, Any]:
    data = read_json(data_file(data_dir), None)
    if data is None:
        data = {"version": 1, "profiles": {}, "default": None}
    if not isinstance(data, dict):
        raise CliError(f"broken data file: {data_file(data_dir)}")
    data.setdefault("version", 1)
    data.setdefault("profiles", {})
    data.setdefault("default", None)
    if not isinstance(data["profiles"], dict):
        raise CliError(f"broken profiles in {data_file(data_dir)}")
    return data


def save_data(data_dir: Path, data: Dict[str, Any]) -> None:
    ensure_dir(data_dir, 0o700)
    write_json(data_file(data_dir), data, 0o600)


def valid_profile_name(name: str) -> bool:
    return bool(PROFILE_NAME_RE.match(name))


def get_profile(data: Dict[str, Any], name: Optional[str] = None) -> Tuple[str, Dict[str, Any]]:
    if not name:
        name = data.get("default")
    if not name:
        raise CliError("no profile selected; create one with 'import' or pass a name")
    profiles = data.get("profiles", {})
    if name not in profiles:
        available = ", ".join(sorted(profiles)) or "none"
        raise CliError(f"profile '{name}' not found (available: {available})")
    return str(name), profiles[name]


def resolve_identity(data_dir: Path, profile: Dict[str, Any]) -> Path:
    raw = profile.get("identity_file") or ""
    if not raw:
        raise CliError("profile has no identity_file; generate one with 'keygen'")
    path = Path(str(raw)).expanduser()
    if not path.is_absolute():
        path = data_dir / path
    if not path.exists():
        raise CliError(
            f"identity key not found: {path}\n"
            f"  generate it with: python3 {Path(sys.argv[0]).name} keygen --name {profile.get('name', 'lab')}"
        )
    return path


# ---------------------------------------------------------------------------
# external programs and command quoting
# ---------------------------------------------------------------------------

def find_bin(name: str) -> Optional[str]:
    found = shutil.which(name)
    if found:
        return found
    candidates: List[str] = []
    if os.name == "nt":
        windir = os.environ.get("WINDIR", r"C:\Windows")
        candidates.append(os.path.join(windir, "System32", "OpenSSH", name + ".exe"))
    prefix = os.environ.get("PREFIX")
    if prefix:
        candidates.append(os.path.join(prefix, "bin", name))
    for candidate in ("/usr/bin", "/usr/local/bin", "/bin", "/usr/sbin"):
        candidates.append(os.path.join(candidate, name))
    for candidate in candidates:
        if os.path.isfile(candidate) and os.access(candidate, os.X_OK):
            return candidate
    return None


def require_bin(name: str) -> str:
    path = find_bin(name)
    if not path:
        hint = "pkg install openssh" if os.environ.get("PREFIX") else "install openssh-client"
        raise CliError(f"'{name}' not found in PATH ({hint})")
    return path


def quote_command_arg(value: str) -> str:
    if os.name == "nt":
        if not re.search(r'[\s"&|<>^()]', value):
            return value
        return '"' + value.replace('"', '\\"') + '"'
    return shlex.quote(value)


def proxy_command_string() -> str:
    """Command executed by ssh for each WebSocket transport."""
    python = sys.executable or ("python.exe" if os.name == "nt" else "python3")
    script = str(Path(__file__).resolve())
    return f"{quote_command_arg(python)} {quote_command_arg(script)} wsproxy"


# ---------------------------------------------------------------------------
# keys and invites
# ---------------------------------------------------------------------------

def looks_like_public_key(value: str) -> bool:
    parts = value.strip().split()
    if len(parts) < 2:
        return False
    key_type = parts[0]
    if key_type not in ("ssh-ed25519", "ssh-rsa", "ssh-dss") and not key_type.startswith("ecdsa-sha2-") and not key_type.startswith("sk-"):
        return False
    try:
        base64.b64decode(parts[1] + "===", validate=False)
    except Exception:
        return False
    return True


def cmd_keygen(args: argparse.Namespace, data_dir: Path) -> int:
    ssh_keygen = require_bin("ssh-keygen")
    name = args.name or "lab"
    if not valid_profile_name(name):
        raise CliError("key name may contain letters, digits, dot, dash and underscore only")
    target_dir = ensure_dir(keys_dir(data_dir), 0o700)
    private = target_dir / f"{name}_ed25519"
    public = Path(str(private) + ".pub")
    if private.exists() and not args.force:
        raise CliError(f"key already exists: {private} (use --force to replace)")
    if private.exists():
        private.unlink()
    if public.exists():
        public.unlink()
    result = subprocess.run(
        [ssh_keygen, "-t", "ed25519", "-f", str(private), "-N", "", "-C", f"sshkit {name}"],
        capture_output=True, text=True,
    )
    if result.returncode != 0:
        raise CliError(f"ssh-keygen failed: {result.stderr.strip()}")
    os.chmod(private, 0o600)
    os.chmod(public, 0o644)
    print(f"private: {private}")
    print("public:")
    print(public.read_text(encoding="utf-8").strip())
    return 0


def encode_invite(obj: Dict[str, Any]) -> str:
    raw = json.dumps(obj, ensure_ascii=False, separators=(",", ":")).encode("utf-8")
    return base64.urlsafe_b64encode(raw).decode("ascii").rstrip("=")


def decode_invite(text: str) -> Dict[str, Any]:
    value = "".join(text.split())
    value = value.replace("+", "-").replace("/", "_")
    value += "=" * (-len(value) % 4)
    try:
        raw = base64.urlsafe_b64decode(value.encode("ascii"))
        obj = json.loads(raw.decode("utf-8"))
    except Exception as exc:
        raise CliError(f"invalid invite string: {exc}") from exc
    if not isinstance(obj, dict):
        raise CliError("invalid invite: expected a JSON object")
    return obj


def normalize_profile(name: str, obj: Dict[str, Any]) -> Dict[str, Any]:
    transport = str(obj.get("transport") or "wss").lower()
    if transport not in ("wss", "direct"):
        raise CliError("profile transport must be 'wss' or 'direct'")
    host = str(obj.get("ssh_host") or "").strip()
    user = str(obj.get("ssh_user") or "root").strip()
    if not host:
        raise CliError("profile is missing ssh_host")
    if not user:
        raise CliError("profile is missing ssh_user")
    try:
        port = int(obj.get("ssh_port") or 22)
    except (TypeError, ValueError):
        raise CliError("profile ssh_port must be a number")
    if not 1 <= port <= 65535:
        raise CliError("profile ssh_port is out of range")
    profile: Dict[str, Any] = {
        "name": name,
        "transport": transport,
        "ssh_host": host,
        "ssh_user": user,
        "ssh_port": port,
        "identity_file": str(obj.get("identity_file") or f"keys/{name}_ed25519"),
        "remote_sshkit": str(obj.get("remote_sshkit") or DEFAULT_REMOTE_SSHKIT),
    }
    if transport == "wss":
        ws_url = str(obj.get("ws_url") or "").strip()
        if not ws_url.startswith(("ws://", "wss://")):
            raise CliError("profile ws_url must start with ws:// or wss://")
        profile["ws_url"] = ws_url
        profile["token"] = str(obj.get("token") or "")
    else:
        profile["ws_url"] = ""
        profile["token"] = ""
    for key in ("portal_url", "portal_user", "portal_pass"):
        if obj.get(key):
            profile[key] = str(obj[key])
    return profile


def known_hosts_entry(host: str, port: int, host_key: str) -> str:
    pieces = host_key.strip().split()
    if len(pieces) < 2:
        raise CliError("invalid host key")
    key_type, key_data = pieces[0], pieces[1]
    host_part = host if port == 22 else f"[{host}]:{port}"
    return f"{host_part} {key_type} {key_data}"


def has_known_host(data_dir: Path, host: str, port: int) -> bool:
    path = known_hosts_file(data_dir)
    if not path.exists():
        return False
    host_part = host if port == 22 else f"[{host}]:{port}"
    for line in path.read_text(encoding="utf-8", errors="replace").splitlines():
        if line.strip() and not line.startswith("#") and line.split()[0] == host_part:
            return True
    return False


def add_known_host(data_dir: Path, host: str, port: int, host_key: str) -> bool:
    entry = known_hosts_entry(host, port, host_key)
    path = known_hosts_file(data_dir)
    ensure_dir(data_dir, 0o700)
    ensure_dir(path.parent, 0o700)
    existing = path.read_text(encoding="utf-8", errors="replace") if path.exists() else ""
    host_part = entry.split()[0]
    for line in existing.splitlines():
        if line.strip() and not line.startswith("#") and line.split()[0] == host_part:
            if line.strip() != entry:
                eprint(f"warning: a different host key is already pinned for {host_part}; keeping the old one")
            return False
    if existing and not existing.endswith("\n"):
        existing += "\n"
    atomic_write(path, existing + entry + "\n", 0o600)
    return True


def cmd_import(args: argparse.Namespace, data_dir: Path) -> int:
    raw = args.invite
    if raw == "-":
        raw = sys.stdin.read()
    obj = decode_invite(raw)
    name = args.name or str(obj.get("name") or "lab")
    if not valid_profile_name(name):
        raise CliError("profile name may contain letters, digits, dot, dash and underscore only")
    profile = normalize_profile(name, obj)
    if args.identity:
        profile["identity_file"] = args.identity
    data = load_data(data_dir)
    data["profiles"][name] = profile
    if not data.get("default"):
        data["default"] = name
    save_data(data_dir, data)
    if obj.get("host_key") and profile["transport"] == "wss":
        add_known_host(data_dir, profile["ssh_host"], profile["ssh_port"], str(obj["host_key"]))
    ensure_dir(keys_dir(data_dir), 0o700)
    print(f"imported profile: {name}")
    print(f"  transport: {profile['transport']}")
    print(f"  ssh:       {profile['ssh_user']}@{profile['ssh_host']}:{profile['ssh_port']}")
    if profile.get("ws_url"):
        print(f"  websocket: {profile['ws_url']}")
    identity = resolve_identity(data_dir, profile) if Path(profile["identity_file"]).exists() or (data_dir / profile["identity_file"]).exists() else None
    if identity:
        print(f"  key:       {identity}")
    else:
        print(f"  key:       missing -> run: python3 {Path(sys.argv[0]).name} keygen --name {name}")
    if profile.get("portal_url"):
        print(f"  portal:    {profile['portal_url']}")
    print()
    print(f"next: python3 {Path(sys.argv[0]).name} doctor {name}")
    return 0


# ---------------------------------------------------------------------------
# WebSocket peer (RFC 6455), client side
# ---------------------------------------------------------------------------

class WSConn:
    def __init__(self, sock: socket.socket, leftover: bytes = b""):
        self.sock = sock
        self.buf = bytearray(leftover)
        self.write_lock = threading.Lock()
        self.closed = False

    def send(self, payload: bytes, opcode: int = 0x2) -> None:
        frame = build_frame(payload, opcode=opcode, mask=True)
        with self.write_lock:
            if self.closed:
                raise ConnectionError("websocket closed")
            self.sock.sendall(frame)

    def recv(self) -> Tuple[int, bytes]:
        opcode, payload = read_frame_sync(self.sock, self.buf, require_mask=False)
        return opcode, payload

    def close(self, code: int = 1000) -> None:
        with self.write_lock:
            if self.closed:
                return
            self.closed = True
            try:
                self.sock.sendall(build_frame(struct.pack("!H", code), opcode=0x8, mask=True))
            except OSError:
                pass
        try:
            self.sock.shutdown(socket.SHUT_RDWR)
        except OSError:
            pass
        try:
            self.sock.close()
        except OSError:
            pass


def build_frame(payload: bytes, opcode: int = 0x2, mask: bool = True) -> bytes:
    length = len(payload)
    first = 0x80 | (opcode & 0x0F)
    mask_bit = 0x80 if mask else 0
    if length < 126:
        header = struct.pack("!BB", first, mask_bit | length)
    elif length < 65536:
        header = struct.pack("!BBH", first, mask_bit | 126, length)
    else:
        header = struct.pack("!BBQ", first, mask_bit | 127, length)
    if not mask:
        return header + payload
    key = os.urandom(4)
    masked = bytearray(payload)
    for index in range(len(masked)):
        masked[index] ^= key[index & 3]
    return header + key + bytes(masked)


def _recv_exact(sock: socket.socket, size: int, buf: bytearray) -> bytes:
    out = bytearray()
    while len(out) < size:
        if buf:
            take = min(size - len(out), len(buf))
            out.extend(buf[:take])
            del buf[:take]
            continue
        chunk = sock.recv(min(65536, size - len(out)))
        if not chunk:
            raise ConnectionError("websocket connection closed")
        out.extend(chunk)
    return bytes(out)


def read_frame_sync(sock: socket.socket, buf: bytearray, require_mask: bool = False,
                    max_frame: int = MAX_FRAME) -> Tuple[int, bytes]:
    first, second = _recv_exact(sock, 2, buf)
    fin = bool(first & 0x80)
    opcode = first & 0x0F
    masked = bool(second & 0x80)
    length = second & 0x7F
    if length == 126:
        length = struct.unpack("!H", _recv_exact(sock, 2, buf))[0]
    elif length == 127:
        length = struct.unpack("!Q", _recv_exact(sock, 8, buf))[0]
    if length > max_frame:
        raise ConnectionError(f"websocket frame too large ({length} bytes)")
    if opcode >= 0x8 and (length > 125 or not fin):
        raise ConnectionError("invalid websocket control frame")
    if require_mask and not masked:
        raise ConnectionError("client websocket frame is not masked")
    key = _recv_exact(sock, 4, buf) if masked else b""
    payload = _recv_exact(sock, length, buf) if length else b""
    if masked:
        payload = bytes(value ^ key[index & 3] for index, value in enumerate(payload))
    return opcode, payload


def ws_url_parts(url: str) -> Tuple[str, str, int, str]:
    parts = urllib.parse.urlsplit(url)
    if parts.scheme not in ("ws", "wss"):
        raise CliError("websocket URL must start with ws:// or wss://")
    if not parts.hostname:
        raise CliError("websocket URL has no hostname")
    secure = parts.scheme == "wss"
    host = parts.hostname
    port = parts.port or (443 if secure else 80)
    path = parts.path or "/"
    if parts.query:
        path += "?" + parts.query
    return parts.scheme, host, port, path


def ws_connect(url: str, token: str = "", timeout: float = 20.0) -> Tuple[socket.socket, bytes]:
    scheme, host, port, path = ws_url_parts(url)
    raw = socket.create_connection((host, port), timeout=timeout)
    sock: socket.socket = raw
    try:
        if scheme == "wss":
            context = ssl.create_default_context()
            context.set_alpn_protocols(["http/1.1"])
            sock = context.wrap_socket(raw, server_hostname=host)
        sock.settimeout(timeout)
        key = base64.b64encode(os.urandom(16)).decode("ascii")
        origin_scheme = "https" if scheme == "wss" else "http"
        lines = [
            f"GET {path} HTTP/1.1",
            f"Host: {host}",
            "Upgrade: websocket",
            "Connection: Upgrade",
            f"Sec-WebSocket-Key: {key}",
            "Sec-WebSocket-Version: 13",
            f"User-Agent: {APP}/{VERSION}",
            f"Origin: {origin_scheme}://{host}",
        ]
        if token:
            lines.append(f"X-SSHKit-Token: {token}")
            # Some HTTP reverse proxies strip custom X-* headers; keep a
            # standard header as well.
            lines.append(f"Authorization: Bearer {token}")
        request = "\r\n".join(lines) + "\r\n\r\n"
        sock.sendall(request.encode("ascii"))
        received = bytearray()
        while b"\r\n\r\n" not in received:
            chunk = sock.recv(4096)
            if not chunk:
                raise WSError("connection closed during websocket handshake")
            received.extend(chunk)
            if len(received) > 65536:
                raise WSError("websocket handshake response too large")
        head, _, leftover = bytes(received).partition(b"\r\n\r\n")
        header_lines = head.decode("latin1").split("\r\n")
        status_parts = header_lines[0].split(" ", 2)
        status = int(status_parts[1]) if len(status_parts) >= 2 and status_parts[1].isdigit() else 0
        headers: Dict[str, str] = {}
        for line in header_lines[1:]:
            if ":" in line:
                name, _, value = line.partition(":")
                headers[name.strip().lower()] = value.strip()
        if status != 101:
            body = b""
            try:
                content_length = int(headers.get("content-length", "0") or "0")
            except ValueError:
                content_length = 0
            if content_length:
                try:
                    body = sock.recv(min(content_length, 2048))
                except OSError:
                    body = b""
            raise WSError(f"websocket upgrade failed (HTTP {status})", status=status, body=body, headers=headers)
        expected = base64.b64encode(hashlib.sha1((key + WS_GUID).encode("ascii")).digest()).decode("ascii")
        if headers.get("sec-websocket-accept") != expected:
            raise WSError("invalid websocket accept value")
        return sock, leftover
    except Exception:
        try:
            sock.close()
        except OSError:
            pass
        raise


def wsproxy_main(data_dir: Path) -> int:
    """stdio <-> websocket bridge used by ssh ProxyCommand."""
    profile_name = os.environ.get("SSHKIT_PROFILE", "")
    if not profile_name:
        eprint("sshkit wsproxy: SSHKIT_PROFILE is not set")
        return 2
    try:
        data = load_data(data_dir)
        name, profile = get_profile(data, profile_name)
        if profile.get("transport") != "wss":
            eprint(f"sshkit wsproxy: profile '{name}' is not a websocket profile")
            return 2
        identity = resolve_identity(data_dir, profile)
        if not identity.exists():
            eprint(f"sshkit wsproxy: missing key {identity}")
            return 2
        sock, leftover = ws_connect(str(profile["ws_url"]), str(profile.get("token") or ""), timeout=30.0)
        sock.settimeout(300.0)
        conn = WSConn(sock, leftover)
    except (CliError, OSError, ssl.SSLError) as exc:
        eprint(f"sshkit wsproxy: {exc}")
        return 2

    stop = threading.Event()

    def stdin_loop() -> None:
        stdin = sys.stdin.buffer
        reader = getattr(stdin, "read1", None) or stdin.read
        try:
            while not stop.is_set():
                chunk = reader(32768)
                if not chunk:
                    break
                conn.send(chunk)
        except (OSError, ConnectionError, ValueError):
            pass
        finally:
            try:
                conn.send(b"", opcode=0x8)
            except (OSError, ConnectionError):
                pass

    def ping_loop() -> None:
        while not stop.wait(25.0):
            try:
                conn.send(b"", opcode=0x9)
            except (OSError, ConnectionError):
                stop.set()
                return

    threading.Thread(target=stdin_loop, name="sshkit-stdin", daemon=True).start()
    threading.Thread(target=ping_loop, name="sshkit-ping", daemon=True).start()

    stdout = sys.stdout.buffer
    try:
        while not stop.is_set():
            opcode, payload = conn.recv()
            if opcode in (0x0, 0x1, 0x2):
                if payload:
                    stdout.write(payload)
                    stdout.flush()
            elif opcode == 0x9:
                conn.send(payload, opcode=0xA)
            elif opcode == 0xA:
                continue
            elif opcode == 0x8:
                break
    except (socket.timeout, OSError, ConnectionError):
        pass
    finally:
        stop.set()
        conn.close()
    return 0


def probe_ws(url: str, token: str, expect: str, timeout: float = 20.0) -> int:
    started = time.time()
    try:
        sock, leftover = ws_connect(url, token, timeout=timeout)
        sock.settimeout(timeout)
        conn = WSConn(sock, leftover)
        try:
            if expect == "ssh":
                data = b""
                deadline = time.time() + timeout
                while time.time() < deadline:
                    opcode, payload = conn.recv()
                    if opcode in (0x0, 0x1, 0x2) and payload:
                        data += payload
                        if len(data) >= 4:
                            break
                    elif opcode == 0x8:
                        raise WSError("websocket closed before SSH banner")
                    elif opcode == 0x9:
                        conn.send(payload, opcode=0xA)
                if not data.startswith(b"SSH-"):
                    raise WSError(f"unexpected data instead of SSH banner: {data[:80]!r}")
                banner = data.split(b"\n", 1)[0].decode("utf-8", "replace").strip()
                elapsed = (time.time() - started) * 1000
                print(f"ok websocket 101, ssh banner: {banner} ({elapsed:.0f} ms)")
            else:
                conn.send(b"sshkit-probe")
                deadline = time.time() + timeout
                while time.time() < deadline:
                    opcode, payload = conn.recv()
                    if opcode in (0x0, 0x1, 0x2) and payload:
                        if payload != b"sshkit-probe":
                            raise WSError(f"unexpected echo: {payload[:80]!r}")
                        elapsed = (time.time() - started) * 1000
                        print(f"ok websocket 101, echo verified ({elapsed:.0f} ms)")
                        return 0
                    if opcode == 0x8:
                        raise WSError("websocket closed before echo")
                raise WSError("timeout waiting for echo")
            return 0
        finally:
            conn.close()
    except WSError as exc:
        detail = f"HTTP {exc.status}" if exc.status else str(exc)
        print(f"fail {detail}")
        if exc.body:
            snippet = exc.body[:400].decode("utf-8", "replace").replace("\n", " ")
            print(f"body: {snippet}")
        return 1
    except (OSError, ssl.SSLError, CliError) as exc:
        print(f"fail {exc}")
        return 1


# ---------------------------------------------------------------------------
# SSH command construction and client actions
# ---------------------------------------------------------------------------

def ssh_env(profile_name: str, data_dir: Path) -> Dict[str, str]:
    env = os.environ.copy()
    env["SSHKIT_PROFILE"] = profile_name
    env["SSHKIT_DATA_DIR"] = str(data_dir)
    env.setdefault("PYTHONIOENCODING", "utf-8")
    return env


def ssh_common_options(data_dir: Path, profile: Dict[str, Any]) -> List[str]:
    options: List[str] = []
    if profile.get("transport") == "wss":
        options += ["-o", f"ProxyCommand={proxy_command_string()}"]
    options += [
        "-o", f"UserKnownHostsFile={known_hosts_file(data_dir)}",
        "-o", "IdentitiesOnly=yes",
        "-o", "ServerAliveInterval=30",
        "-o", "ServerAliveCountMax=3",
        "-o", "LogLevel=ERROR",
    ]
    identity = resolve_identity(data_dir, profile)
    options += ["-i", str(identity)]
    if has_known_host(data_dir, str(profile["ssh_host"]), int(profile["ssh_port"])):
        options += ["-o", "StrictHostKeyChecking=yes"]
    else:
        options += ["-o", "StrictHostKeyChecking=accept-new"]
    port = int(profile["ssh_port"])
    if port != 22:
        options += ["-p", str(port)]
    return options


def build_ssh(data_dir: Path, name: str, profile: Dict[str, Any], *,
              command: Optional[List[str]] = None, tty: bool = False,
              batch: bool = False, extra: Optional[List[str]] = None) -> Tuple[List[str], Dict[str, str]]:
    ssh = require_bin("ssh")
    args = [ssh] + ssh_common_options(data_dir, profile)
    if tty:
        args.insert(1, "-t")
    if batch:
        args += ["-o", "BatchMode=yes", "-o", "ConnectTimeout=15"]
    if extra:
        args += extra
    args += ["--", f"{profile['ssh_user']}@{profile['ssh_host']}"]
    if command:
        args += command
    return args, ssh_env(name, data_dir)


def run_process(args: List[str], env: Dict[str, str]) -> int:
    try:
        return int(subprocess.call(args, env=env))
    except FileNotFoundError:
        raise CliError(f"program not found: {args[0]}")
    except KeyboardInterrupt:
        return 130


def cmd_connect(args: argparse.Namespace, data_dir: Path) -> int:
    data = load_data(data_dir)
    name, profile = get_profile(data, args.profile)
    eprint(f"sshkit: connecting to {name} ({profile['ssh_user']}@{profile['ssh_host']})")
    command_args, env = build_ssh(data_dir, name, profile, tty=bool(args.tty))
    return run_process(command_args, env)


def cmd_run(args: argparse.Namespace, data_dir: Path) -> int:
    data = load_data(data_dir)
    name, profile = get_profile(data, args.profile)
    words = list(args.command)
    while words and words[0] == "--":
        words.pop(0)
    if not words:
        raise CliError("run needs a remote command")
    command_args, env = build_ssh(
        data_dir, name, profile, command=words, tty=bool(args.tty), batch=bool(args.batch)
    )
    return run_process(command_args, env)


def transfer_options(data_dir: Path, profile: Dict[str, Any]) -> List[str]:
    options: List[str] = ["-P", str(profile["ssh_port"])]
    identity = resolve_identity(data_dir, profile)
    options += ["-i", str(identity)]
    options += [
        "-o", f"UserKnownHostsFile={known_hosts_file(data_dir)}",
        "-o", "IdentitiesOnly=yes",
        "-o", "LogLevel=ERROR",
    ]
    if profile.get("transport") == "wss":
        options += ["-o", f"ProxyCommand={proxy_command_string()}"]
    if has_known_host(data_dir, str(profile["ssh_host"]), int(profile["ssh_port"])):
        options += ["-o", "StrictHostKeyChecking=yes"]
    else:
        options += ["-o", "StrictHostKeyChecking=accept-new"]
    return options


def cmd_upload(args: argparse.Namespace, data_dir: Path) -> int:
    data = load_data(data_dir)
    name, profile = get_profile(data, args.profile)
    scp = require_bin("scp")
    args_list = [scp] + transfer_options(data_dir, profile)
    if args.recursive:
        args_list.append("-r")
    args_list += ["--", args.local, f"{profile['ssh_user']}@{profile['ssh_host']}:{args.remote}"]
    return run_process(args_list, ssh_env(name, data_dir))


def cmd_download(args: argparse.Namespace, data_dir: Path) -> int:
    data = load_data(data_dir)
    name, profile = get_profile(data, args.profile)
    scp = require_bin("scp")
    args_list = [scp] + transfer_options(data_dir, profile)
    if args.recursive:
        args_list.append("-r")
    args_list += ["--", f"{profile['ssh_user']}@{profile['ssh_host']}:{args.remote}", args.local]
    return run_process(args_list, ssh_env(name, data_dir))


def cmd_sftp(args: argparse.Namespace, data_dir: Path) -> int:
    data = load_data(data_dir)
    name, profile = get_profile(data, args.profile)
    sftp = require_bin("sftp")
    args_list = [sftp] + transfer_options(data_dir, profile)
    destination = f"{profile['ssh_user']}@{profile['ssh_host']}"
    if args.remote_path:
        destination += ":" + args.remote_path
    args_list += ["--", destination]
    return run_process(args_list, ssh_env(name, data_dir))


def cmd_tunnel(args: argparse.Namespace, data_dir: Path) -> int:
    data = load_data(data_dir)
    name, profile = get_profile(data, args.profile)
    forwards: List[str] = []
    for spec in args.local or []:
        forwards += ["-L", spec]
    for spec in args.remote or []:
        forwards += ["-R", spec]
    for spec in args.dynamic or []:
        forwards += ["-D", spec]
    if not forwards:
        raise CliError("tunnel needs at least one -L, -R or -D forwarding")
    eprint("sshkit: opening tunnel (Ctrl+C to stop)")
    command_args, env = build_ssh(
        data_dir, name, profile, extra=["-N", "-o", "ExitOnForwardFailure=yes"] + forwards
    )
    return run_process(command_args, env)


def cmd_socks(args: argparse.Namespace, data_dir: Path) -> int:
    data = load_data(data_dir)
    name, profile = get_profile(data, args.profile)
    listen = f"127.0.0.1:{args.port}"
    eprint(f"sshkit: SOCKS5 proxy on {listen} (Ctrl+C to stop)")
    command_args, env = build_ssh(
        data_dir, name, profile,
        extra=["-N", "-D", listen, "-o", "ExitOnForwardFailure=yes"],
    )
    return run_process(command_args, env)


def remote_ssh_command(data_dir: Path, name: str, profile: Dict[str, Any],
                       remote_args: List[str]) -> Tuple[List[str], Dict[str, str]]:
    remote_python = "python3"
    remote_sshkit = str(profile.get("remote_sshkit") or DEFAULT_REMOTE_SSHKIT)
    command = " ".join(shlex.quote(part) for part in [remote_python, remote_sshkit] + remote_args)
    if str(profile.get("ssh_user")) != "root":
        command = "sudo -n " + command
    return build_ssh(data_dir, name, profile, command=[command], tty=True)


def cmd_route_client(args: argparse.Namespace, data_dir: Path) -> int:
    data = load_data(data_dir)
    name, profile = get_profile(data, args.profile)
    if args.action == "add":
        remote_args = ["route-add", str(args.name), str(args.port)]
        if args.path:
            remote_args += ["--path", args.path]
        if args.no_ws:
            remote_args += ["--no-ws"]
        if args.keep_prefix:
            remote_args += ["--keep-prefix"]
        if args.force:
            remote_args += ["--force"]
    elif args.action == "remove":
        remote_args = ["route-remove", str(args.name)]
    elif args.action == "list":
        remote_args = ["route-list"]
    else:
        raise CliError(f"unknown route action: {args.action}")
    command_args, env = remote_ssh_command(data_dir, name, profile, remote_args)
    code = run_process(command_args, env)
    if code == 255:
        eprint("sshkit: remote command failed; check SSH access and that the SSH user can run sshkit as root")
    return code


def cmd_profile(args: argparse.Namespace, data_dir: Path) -> int:
    data = load_data(data_dir)
    profiles: Dict[str, Any] = data.get("profiles", {})
    action = args.action
    if action == "list":
        if not profiles:
            print("no profiles yet")
            return 0
        default = data.get("default")
        for name in sorted(profiles):
            profile = profiles[name]
            marker = "*" if name == default else " "
            print(f"{marker} {name:<16} {profile.get('transport', '?'):<6} "
                  f"{profile.get('ssh_user', '?')}@{profile.get('ssh_host', '?')}:{profile.get('ssh_port', '?')}")
        return 0
    if action == "show":
        name, profile = get_profile(data, args.name)
        shown = dict(profile)
        if not args.show_secrets:
            for key in ("token", "portal_pass"):
                if shown.get(key):
                    shown[key] = "***"
        print(json.dumps(shown, ensure_ascii=False, indent=2))
        return 0
    if action == "remove":
        name = args.name or data.get("default")
        if not name or name not in profiles:
            raise CliError("profile not found")
        if not args.yes:
            answer = input(f"remove profile '{name}'? [y/N] ").strip().lower()
            if answer not in ("y", "yes"):
                print("cancelled")
                return 1
        del profiles[name]
        if data.get("default") == name:
            data["default"] = sorted(profiles)[0] if profiles else None
        save_data(data_dir, data)
        print(f"removed profile: {name}")
        return 0
    if action == "default":
        if args.name not in profiles:
            raise CliError("profile not found")
        data["default"] = args.name
        save_data(data_dir, data)
        print(f"default profile: {args.name}")
        return 0
    raise CliError(f"unknown profile action: {action}")


# ---------------------------------------------------------------------------
# WebSocket server (bridge to sshd, and echo for the probe)
# ---------------------------------------------------------------------------

def ws_accept_value(key: str) -> str:
    digest = hashlib.sha1((key + WS_GUID).encode("ascii")).digest()
    return base64.b64encode(digest).decode("ascii")


async def send_http(writer: asyncio.StreamWriter, status: int, reason: str,
                    headers: Optional[List[Tuple[str, str]]] = None, body: bytes = b"") -> None:
    lines = [f"HTTP/1.1 {status} {reason}"]
    if headers:
        for name, value in headers:
            lines.append(f"{name}: {value}")
    lines.append("Content-Length: %d" % len(body))
    lines.append("Connection: close")
    lines.append("")
    writer.write(("\r\n".join(lines) + "\r\n").encode("latin1") + body)
    try:
        await writer.drain()
    except (ConnectionError, OSError):
        pass


def parse_http_head(head: bytes) -> Tuple[str, str, Dict[str, str]]:
    lines = head.decode("latin1", "replace").split("\r\n")
    if not lines or not lines[0]:
        raise ValueError("empty request")
    parts = lines[0].split(" ", 2)
    if len(parts) != 3:
        raise ValueError("bad request line")
    method, target, _version = parts
    headers: Dict[str, str] = {}
    for line in lines[1:]:
        if not line:
            continue
        name, separator, value = line.partition(":")
        if separator:
            headers[name.strip().lower()] = value.strip()
    return method, target, headers


def request_token(headers: Dict[str, str]) -> str:
    token = headers.get("x-sshkit-token", "")
    if not token:
        auth = headers.get("authorization", "")
        if auth.lower().startswith("bearer "):
            token = auth[7:].strip()
    return token


async def ws_read_frame(reader: asyncio.StreamReader, require_mask: bool = True) -> Tuple[int, bytes]:
    first, second = await reader.readexactly(2)
    opcode = first & 0x0F
    fin = bool(first & 0x80)
    masked = bool(second & 0x80)
    length = second & 0x7F
    if length == 126:
        length = struct.unpack("!H", await reader.readexactly(2))[0]
    elif length == 127:
        length = struct.unpack("!Q", await reader.readexactly(8))[0]
    if length > MAX_FRAME:
        raise ValueError("frame too large")
    if opcode >= 0x8 and (length > 125 or not fin):
        raise ValueError("bad control frame")
    if require_mask and not masked:
        raise ValueError("unmasked client frame")
    key = await reader.readexactly(4) if masked else b""
    payload = await reader.readexactly(length) if length else b""
    if masked:
        payload = bytes(value ^ key[index & 3] for index, value in enumerate(payload))
    return opcode, payload


async def ws_send_frame(writer: asyncio.StreamWriter, payload: bytes, opcode: int = 0x2) -> None:
    writer.write(build_frame(payload, opcode=opcode, mask=False))
    await writer.drain()


async def handle_ws_client(reader: asyncio.StreamReader, writer: asyncio.StreamWriter,
                           mode: str, path: str, token: str,
                           target_host: str, target_port: int) -> None:
    peer = writer.get_extra_info("peername")
    target_writer: Optional[asyncio.StreamWriter] = None
    try:
        head = await asyncio.wait_for(reader.readuntil(b"\r\n\r\n"), timeout=10)
        method, target, headers = parse_http_head(head)
        request_path = urllib.parse.urlsplit(target).path
        if request_path == "/healthz":
            await send_http(writer, 200, "OK", [("Content-Type", "text/plain")], b"ok\n")
            return
        if method != "GET":
            await send_http(writer, 405, "Method Not Allowed", [("Content-Type", "text/plain")], b"GET required\n")
            return
        if request_path != path:
            await send_http(writer, 404, "Not Found", [("Content-Type", "text/plain")], b"not found\n")
            return
        if "upgrade" not in headers.get("connection", "").lower() or headers.get("upgrade", "").lower() != "websocket":
            await send_http(writer, 426, "Upgrade Required", [("Content-Type", "text/plain")], b"websocket required\n")
            return
        if headers.get("sec-websocket-version") != "13" or not headers.get("sec-websocket-key"):
            await send_http(writer, 400, "Bad Request", [("Content-Type", "text/plain")], b"bad websocket request\n")
            return
        if token and not hmac.compare_digest(request_token(headers), token):
            await send_http(writer, 403, "Forbidden", [("Content-Type", "text/plain")], b"bad token\n")
            return
        accept = ws_accept_value(headers["sec-websocket-key"])
        await send_http(writer, 101, "Switching Protocols", [
            ("Upgrade", "websocket"),
            ("Connection", "Upgrade"),
            ("Sec-WebSocket-Accept", accept),
        ])
        if mode == "echo":
            while True:
                opcode, payload = await ws_read_frame(reader, require_mask=True)
                if opcode == 0x8:
                    await ws_send_frame(writer, payload[:125], 0x8)
                    break
                if opcode == 0x9:
                    await ws_send_frame(writer, payload[:125], 0xA)
                elif opcode == 0xA:
                    continue
                elif opcode in (0x0, 0x1, 0x2):
                    await ws_send_frame(writer, payload, 0x2)
            return

        tcp_reader, tcp_writer = await asyncio.wait_for(
            asyncio.open_connection(target_host, target_port), timeout=10
        )
        target_writer = tcp_writer

        async def ws_to_tcp() -> None:
            while True:
                opcode, payload = await ws_read_frame(reader, require_mask=True)
                if opcode == 0x8:
                    try:
                        await ws_send_frame(writer, payload[:125], 0x8)
                    except (ConnectionError, OSError):
                        pass
                    return
                if opcode == 0x9:
                    await ws_send_frame(writer, payload[:125], 0xA)
                elif opcode == 0xA:
                    continue
                elif opcode in (0x0, 0x1, 0x2):
                    if payload:
                        tcp_writer.write(payload)
                        await tcp_writer.drain()

        async def tcp_to_ws() -> None:
            while True:
                chunk = await tcp_reader.read(65536)
                if not chunk:
                    try:
                        await ws_send_frame(writer, struct.pack("!H", 1000), 0x8)
                    except (ConnectionError, OSError):
                        pass
                    return
                await ws_send_frame(writer, chunk, 0x2)

        async def ping_loop() -> None:
            while True:
                await asyncio.sleep(25)
                await ws_send_frame(writer, b"", 0x9)

        tasks = [asyncio.create_task(ws_to_tcp()),
                 asyncio.create_task(tcp_to_ws()),
                 asyncio.create_task(ping_loop())]
        try:
            done, pending = await asyncio.wait(tasks, return_when=asyncio.FIRST_COMPLETED)
            for task in pending:
                task.cancel()
            for task in done:
                try:
                    task.result()
                except (asyncio.CancelledError, ConnectionError, OSError, ValueError):
                    pass
        finally:
            for task in tasks:
                task.cancel()
    except (asyncio.IncompleteReadError, asyncio.LimitOverrunError, asyncio.TimeoutError,
            ValueError, ConnectionError, OSError):
        pass
    finally:
        if target_writer is not None:
            try:
                target_writer.close()
                await target_writer.wait_closed()
            except (ConnectionError, OSError):
                pass
        try:
            writer.close()
            await writer.wait_closed()
        except (ConnectionError, OSError):
            pass
        if peer:
            eprint(f"[ws] closed {peer[0]}:{peer[1]}")


async def serve_forever(mode: str, listen_host: str, listen_port: int, path: str,
                        token: str, target_host: str, target_port: int) -> None:
    async def handler(reader: asyncio.StreamReader, writer: asyncio.StreamWriter) -> None:
        peer = writer.get_extra_info("peername")
        if peer:
            eprint(f"[ws] connection from {peer[0]}:{peer[1]}")
        await handle_ws_client(reader, writer, mode, path, token, target_host, target_port)

    server = await asyncio.start_server(handler, listen_host, listen_port, limit=MAX_FRAME + 8192)
    addresses = ", ".join(str(sock.getsockname()) for sock in (server.sockets or []))
    if mode == "echo":
        eprint(f"sshkit probe server listening on {addresses} (path {path})")
    else:
        eprint(f"sshkit ws bridge listening on {addresses} -> {target_host}:{target_port} (path {path})")
    stop = asyncio.Event()
    loop = asyncio.get_running_loop()
    for sig_name in ("SIGINT", "SIGTERM"):
        sig = getattr(__import__("signal"), sig_name, None)
        if sig is None:
            continue
        try:
            loop.add_signal_handler(sig, stop.set)
        except (NotImplementedError, RuntimeError):
            pass
    async with server:
        try:
            await stop.wait()
        except asyncio.CancelledError:
            pass


def server_config(path: Path) -> Dict[str, Any]:
    config = read_json(path, None)
    if config is None:
        raise CliError(f"server config not found: {path}")
    if not isinstance(config, dict):
        raise CliError(f"broken server config: {path}")
    return config


def read_token(args: argparse.Namespace, config: Dict[str, Any]) -> str:
    if getattr(args, "token", None):
        return str(args.token)
    token_file = getattr(args, "token_file", None) or config.get("ws", {}).get("token_file")
    if token_file:
        try:
            return Path(str(token_file)).read_text(encoding="utf-8").strip()
        except FileNotFoundError:
            raise CliError(f"token file not found: {token_file}")
    return ""


def cmd_serve_ws(args: argparse.Namespace, _data_dir: Path) -> int:
    config_path = Path(args.config or DEFAULT_SERVER_CONFIG)
    config = server_config(config_path) if config_path.exists() else {}
    ws = config.get("ws", {}) if isinstance(config.get("ws"), dict) else {}
    listen_host = args.listen_host or ws.get("listen_host") or "127.0.0.1"
    listen_port = int(args.listen_port or ws.get("listen_port") or 18022)
    path = args.path or ws.get("path") or "/ssh"
    target_host = args.target_host or ws.get("target_host") or "127.0.0.1"
    target_port = int(args.target_port or ws.get("target_port") or 22)
    token = read_token(args, config)
    if not token and not args.allow_no_token:
        raise CliError("no websocket token configured (use --token, --token-file, or --allow-no-token)")
    try:
        asyncio.run(serve_forever("bridge", listen_host, listen_port, path, token, target_host, target_port))
    except KeyboardInterrupt:
        pass
    return 0


def cmd_serve_echo(args: argparse.Namespace, _data_dir: Path) -> int:
    listen_host = args.listen_host or "0.0.0.0"
    listen_port = int(args.listen_port or 18080)
    path = args.path or "/ssh"
    token = args.token or ""
    try:
        asyncio.run(serve_forever("echo", listen_host, listen_port, path, token, "127.0.0.1", 1))
    except KeyboardInterrupt:
        pass
    return 0


# ---------------------------------------------------------------------------
# Server-side route manager (nginx)
# ---------------------------------------------------------------------------

def load_routes(path: Path) -> Dict[str, Any]:
    data = read_json(path, None)
    if data is None:
        data = {"version": 1, "routes": []}
    if not isinstance(data, dict) or not isinstance(data.get("routes"), list):
        raise CliError(f"broken routes file: {path}")
    data.setdefault("version", 1)
    return data


def route_default_path(name: str) -> str:
    return f"/r/{name}/"


def validate_route(name: str, port: int, path: str) -> None:
    if not ROUTE_NAME_RE.match(name):
        raise CliError("route name may contain letters, digits, dash and underscore only (max 32)")
    if not 1 <= port <= 65535:
        raise CliError("route port must be between 1 and 65535")
    if not path.startswith("/r/") or not path.endswith("/"):
        raise CliError("route path must start with /r/ and end with /")
    if ".." in path or re.search(r"\s", path):
        raise CliError("route path contains invalid characters")
    if path in ("/r/", "/ssh/", "/healthz/"):
        raise CliError("reserved route path")


def render_routes(config: Dict[str, Any], routes: Dict[str, Any]) -> str:
    lines = [
        "# Generated by sshkit. Do not edit by hand.",
        "# routes are matched after /healthz and /ssh.",
        "",
    ]
    for route in routes.get("routes", []):
        if not route.get("enabled", True):
            continue
        name = str(route.get("name", ""))
        port = int(route.get("port", 0))
        path = str(route.get("path") or route_default_path(name))
        validate_route(name, port, path)
        use_ws = bool(route.get("ws", True))
        strip_prefix = bool(route.get("strip", True))
        prefix = path.rstrip("/")
        proxy_target = f"http://127.0.0.1:{port}/" if strip_prefix else f"http://127.0.0.1:{port}"
        lines.append(f"# route: {name}")
        lines.append(f"location = {prefix} {{ return 301 {path}; }}")
        lines.append(f"location {path} {{")
        lines.append(f"    proxy_pass {proxy_target};")
        lines.append("    proxy_http_version 1.1;")
        lines.append("    proxy_set_header Host $host;")
        lines.append("    proxy_set_header X-Real-IP $remote_addr;")
        lines.append("    proxy_set_header X-Forwarded-For $proxy_add_x_forwarded_for;")
        lines.append("    proxy_set_header X-Forwarded-Proto https;")
        lines.append(f"    proxy_set_header X-Forwarded-Prefix {prefix};")
        if use_ws:
            lines.append("    proxy_set_header Upgrade $http_upgrade;")
            lines.append("    proxy_set_header Connection $connection_upgrade;")
        lines.append("    proxy_read_timeout 3600s;")
        lines.append("    proxy_send_timeout 3600s;")
        lines.append("    proxy_buffering off;")
        lines.append("    proxy_redirect default;")
        lines.append("    client_max_body_size 1024m;")
        lines.append("}")
        lines.append("")
    return "\n".join(lines).rstrip() + "\n"


def render_portal(config: Dict[str, Any], routes: Dict[str, Any]) -> str:
    import html
    public_host = str(config.get("public_host") or "")
    cards: List[str] = []
    for route in sorted(routes.get("routes", []), key=lambda item: str(item.get("name", ""))):
        if not route.get("enabled", True):
            continue
        name = html.escape(str(route.get("name", "")))
        path = html.escape(str(route.get("path") or route_default_path(str(route.get("name", "")))))
        port = html.escape(str(route.get("port", "")))
        cards.append(
            f'<a class="card" href="{path}">'
            f'<span class="name">{name}</span>'
            f'<span class="meta">127.0.0.1:{port}</span>'
            f'<span class="path">{path}</span>'
            f'</a>'
        )
    cards_html = "\n".join(cards) if cards else (
        '<div class="empty">No routes yet. Add one from your phone:<br>'
        '<code>python3 sshkit.py route add lab NAME PORT</code></div>'
    )
    host_label = html.escape(public_host) if public_host else "sshkit"
    return f"""<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>{host_label} · sshkit</title>
<style>
:root {{ color-scheme: dark; }}
* {{ box-sizing: border-box; }}
body {{ margin: 0; font-family: ui-sans-serif, system-ui, -apple-system, Segoe UI, Roboto, sans-serif;
  background: #0b0f14; color: #e6edf3; min-height: 100vh; }}
main {{ max-width: 980px; margin: 0 auto; padding: 56px 20px 80px; }}
.brand {{ display: flex; align-items: center; gap: 12px; margin-bottom: 10px; }}
.logo {{ width: 38px; height: 38px; border-radius: 10px; background: linear-gradient(135deg, #2f81f7, #1a7f5a); }}
h1 {{ font-size: 26px; margin: 0; letter-spacing: -0.02em; }}
.sub {{ color: #8b949e; margin: 6px 0 34px; font-size: 15px; }}
.grid {{ display: grid; gap: 14px; grid-template-columns: repeat(auto-fill, minmax(240px, 1fr)); }}
.card {{ display: flex; flex-direction: column; gap: 6px; padding: 18px; border-radius: 14px;
  background: #111820; border: 1px solid #1f2937; color: inherit; text-decoration: none;
  transition: border-color .15s, transform .15s; }}
.card:hover {{ border-color: #2f81f7; transform: translateY(-2px); }}
.name {{ font-weight: 650; font-size: 17px; }}
.meta {{ color: #8b949e; font-size: 13px; font-family: ui-monospace, SFMono-Regular, Menlo, monospace; }}
.path {{ color: #58a6ff; font-size: 12px; font-family: ui-monospace, SFMono-Regular, Menlo, monospace; }}
.empty {{ padding: 28px; border: 1px dashed #30363d; border-radius: 14px; color: #8b949e; line-height: 1.8; }}
code {{ background: #161b22; padding: 2px 6px; border-radius: 6px; color: #e6edf3; }}
.foot {{ margin-top: 46px; padding-top: 18px; border-top: 1px solid #1f2937; color: #6e7681; font-size: 13px; line-height: 1.7; }}
.foot code {{ font-size: 12px; }}
</style>
</head>
<body>
<main>
  <div class="brand"><div class="logo"></div><h1>sshkit router</h1></div>
  <p class="sub">One public HTTPS port. SSH over WebSocket. Internal services by path.</p>
  <div class="grid">
    {cards_html}
  </div>
  <div class="foot">
    SSH transport: <code>wss://{host_label}/ssh</code><br>
    Client commands: <code>sshkit.py connect NAME</code> · <code>sshkit.py tunnel NAME -L ...</code><br>
    Add a route from the VM: <code>sshkit.py route-add NAME PORT</code>
  </div>
</main>
</body>
</html>
"""


def nginx_path() -> str:
    path = find_bin("nginx")
    if path:
        return path
    if Path("/usr/sbin/nginx").exists():
        return "/usr/sbin/nginx"
    raise CliError("nginx binary not found")


def nginx_test(config: Dict[str, Any]) -> str:
    conf = str(config.get("nginx_conf") or "/etc/sshkit/nginx/nginx.conf")
    if not Path(conf).exists():
        return ""
    result = subprocess.run([nginx_path(), "-t", "-c", conf], capture_output=True, text=True)
    output = (result.stdout + result.stderr).strip()
    if result.returncode != 0:
        raise CliError(f"nginx config test failed:\n{output}")
    return output


def nginx_reload(config: Dict[str, Any]) -> None:
    conf = str(config.get("nginx_conf") or "/etc/sshkit/nginx/nginx.conf")
    result = subprocess.run([nginx_path(), "-s", "reload", "-c", conf], capture_output=True, text=True)
    if result.returncode != 0:
        raise CliError(f"nginx reload failed:\n{(result.stdout + result.stderr).strip()}")
    eprint("sshkit: nginx reloaded")


def apply_routes(config: Dict[str, Any], routes: Dict[str, Any], *, reload: bool = True,
                 test: bool = True) -> None:
    routes_path = Path(str(config.get("nginx_routes") or "/etc/sshkit/nginx/routes.conf"))
    atomic_write(routes_path, render_routes(config, routes), 0o644)
    portal_dir = Path(str(config.get("portal_dir") or "/var/lib/sshkit/portal"))
    ensure_dir(portal_dir, 0o755)
    atomic_write(portal_dir / "index.html", render_portal(config, routes), 0o644)
    if test:
        nginx_test(config)
    if reload:
        nginx_reload(config)


def write_routes(path: Path, routes: Dict[str, Any]) -> None:
    write_json(path, routes, 0o600)


def cmd_route_add(args: argparse.Namespace, _data_dir: Path) -> int:
    config = server_config(Path(args.config))
    routes_path = Path(str(config.get("routes_file") or "/etc/sshkit/routes.json"))
    routes = load_routes(routes_path)
    name = str(args.name)
    port = int(args.port)
    path = args.path or route_default_path(name)
    validate_route(name, port, path)
    entries = routes.setdefault("routes", [])
    existing = next((item for item in entries if str(item.get("name")) == name), None)
    if existing is not None and not args.force:
        raise CliError(f"route '{name}' already exists (use --force to replace)")
    for item in entries:
        if str(item.get("name")) != name and str(item.get("path")) == path:
            raise CliError(f"path '{path}' is already used by route '{item.get('name')}'")
    new_entry = {
        "name": name,
        "port": port,
        "path": path,
        "ws": not bool(args.no_ws),
        "strip": not bool(args.keep_prefix),
        "enabled": True,
    }
    old_text = routes_path.read_text(encoding="utf-8") if routes_path.exists() else ""
    if existing is not None:
        entries[entries.index(existing)] = new_entry
    else:
        entries.append(new_entry)
    write_routes(routes_path, routes)
    try:
        apply_routes(config, routes, reload=not bool(args.no_reload))
    except CliError:
        if old_text:
            atomic_write(routes_path, old_text, 0o600)
            try:
                apply_routes(config, load_routes(routes_path), reload=not bool(args.no_reload))
            except CliError:
                pass
        else:
            try:
                routes_path.unlink()
            except OSError:
                pass
        raise
    public_host = str(config.get("public_host") or "your-host")
    print(f"route added: {name}")
    print(f"  url:  https://{public_host}{path}")
    print(f"  port: 127.0.0.1:{port}")
    print(f"  websocket: {'yes' if new_entry['ws'] else 'no'}  strip prefix: {'yes' if new_entry['strip'] else 'no'}")
    return 0


def cmd_route_remove(args: argparse.Namespace, _data_dir: Path) -> int:
    config = server_config(Path(args.config))
    routes_path = Path(str(config.get("routes_file") or "/etc/sshkit/routes.json"))
    routes = load_routes(routes_path)
    entries = routes.get("routes", [])
    target = next((item for item in entries if str(item.get("name")) == str(args.name)), None)
    if target is None:
        raise CliError(f"route '{args.name}' not found")
    old_text = routes_path.read_text(encoding="utf-8") if routes_path.exists() else ""
    entries.remove(target)
    write_routes(routes_path, routes)
    try:
        apply_routes(config, routes, reload=not bool(args.no_reload))
    except CliError:
        if old_text:
            atomic_write(routes_path, old_text, 0o600)
            try:
                apply_routes(config, load_routes(routes_path), reload=not bool(args.no_reload))
            except CliError:
                pass
        raise
    print(f"route removed: {args.name}")
    return 0


def cmd_route_list(args: argparse.Namespace, _data_dir: Path) -> int:
    config = server_config(Path(args.config))
    routes_path = Path(str(config.get("routes_file") or "/etc/sshkit/routes.json"))
    routes = load_routes(routes_path)
    entries = routes.get("routes", [])
    if not entries:
        print("no routes")
        return 0
    print(f"{'NAME':<18} {'PORT':<7} {'PATH':<24} {'WS':<4} {'STRIP'}")
    for item in entries:
        name = str(item.get("name", ""))
        port = str(item.get("port", ""))
        path = str(item.get("path") or route_default_path(name))
        ws = "yes" if item.get("ws", True) else "no"
        strip = "yes" if item.get("strip", True) else "no"
        print(f"{name:<18} {port:<7} {path:<24} {ws:<4} {strip}")
    return 0


def cmd_routes_gen(args: argparse.Namespace, _data_dir: Path) -> int:
    config = server_config(Path(args.config))
    routes_path = Path(str(config.get("routes_file") or "/etc/sshkit/routes.json"))
    routes = load_routes(routes_path)
    apply_routes(config, routes, reload=bool(args.reload), test=not bool(args.no_test))
    print(f"wrote {config.get('nginx_routes')}")
    return 0


def cmd_portal_gen(args: argparse.Namespace, _data_dir: Path) -> int:
    config = server_config(Path(args.config))
    routes_path = Path(str(config.get("routes_file") or "/etc/sshkit/routes.json"))
    routes = load_routes(routes_path)
    portal_dir = Path(str(config.get("portal_dir") or "/var/lib/sshkit/portal"))
    ensure_dir(portal_dir, 0o755)
    atomic_write(portal_dir / "index.html", render_portal(config, routes), 0o644)
    print(f"wrote {portal_dir / 'index.html'}")
    return 0


# ---------------------------------------------------------------------------
# diagnostics and self test
# ---------------------------------------------------------------------------

def http_health(url: str, timeout: float) -> Tuple[int, bytes]:
    import urllib.request
    request = urllib.request.Request(url, headers={"User-Agent": f"{APP}/{VERSION}"})
    with urllib.request.urlopen(request, timeout=timeout) as response:
        return int(response.status), response.read(512)


def portal_health_url(profile: Dict[str, Any]) -> str:
    portal = profile.get("portal_url")
    if portal:
        return str(portal).rstrip("/") + "/healthz"
    scheme, host, port, _path = ws_url_parts(str(profile["ws_url"]))
    http_scheme = "https" if scheme == "wss" else "http"
    default_port = 443 if scheme == "wss" else 80
    suffix = "" if port == default_port else f":{port}"
    return f"{http_scheme}://{host}{suffix}/healthz"


def cmd_doctor(args: argparse.Namespace, data_dir: Path) -> int:
    data = load_data(data_dir)
    name, profile = get_profile(data, args.profile)
    failures = 0

    def ok(label: str, detail: str = "") -> None:
        print(f"[ok]   {label}" + (f"  {detail}" if detail else ""))

    def warn(label: str, detail: str = "") -> None:
        print(f"[warn] {label}" + (f"  {detail}" if detail else ""))

    def bad(label: str, detail: str = "") -> None:
        nonlocal failures
        failures += 1
        print(f"[fail] {label}" + (f"  {detail}" if detail else ""))

    print(f"sshkit doctor: {name}")
    try:
        import platform
        ok("python", f"{platform.python_version()} ({platform.system()})")
    except Exception:
        ok("python", sys.version.split()[0])

    for binary in ("ssh", "scp", "sftp", "ssh-keygen"):
        path = find_bin(binary)
        if path:
            ok("binary", f"{binary}: {path}")
        else:
            if binary == "ssh":
                bad("binary", f"{binary} not found")
            else:
                warn("binary", f"{binary} not found")

    try:
        identity = resolve_identity(data_dir, profile)
        mode = identity.stat().st_mode & 0o777
        if mode & 0o077:
            warn("key", f"{identity} permissions are {oct(mode)} (recommended 0o600)")
        else:
            ok("key", str(identity))
    except CliError as exc:
        bad("key", str(exc))
        identity = None

    if has_known_host(data_dir, str(profile["ssh_host"]), int(profile["ssh_port"])):
        ok("host key", "pinned in sshkit_known_hosts")
    else:
        warn("host key", "not pinned yet; first connection will accept it")

    if profile.get("transport") == "wss":
        try:
            _scheme, host, port, _path = ws_url_parts(str(profile["ws_url"]))
            addresses = sorted({item[4][0] for item in socket.getaddrinfo(host, port, type=socket.SOCK_STREAM)})
            ok("dns", f"{host} -> {', '.join(addresses[:3])}")
        except Exception as exc:
            bad("dns", str(exc))
        try:
            started = time.time()
            status, body = http_health(portal_health_url(profile), float(args.timeout))
            elapsed = (time.time() - started) * 1000
            if status == 200:
                ok("portal", f"GET /healthz -> 200 ({elapsed:.0f} ms)")
            else:
                bad("portal", f"GET /healthz -> {status} {body[:120]!r}")
        except Exception as exc:
            bad("portal", str(exc))
        try:
            sock, leftover = ws_connect(str(profile["ws_url"]), str(profile.get("token") or ""),
                                        timeout=float(args.timeout))
            sock.settimeout(float(args.timeout))
            conn = WSConn(sock, leftover)
            data = b""
            try:
                deadline = time.time() + float(args.timeout)
                while time.time() < deadline and len(data) < 4:
                    opcode, payload = conn.recv()
                    if opcode in (0x0, 0x1, 0x2) and payload:
                        data += payload
                    elif opcode == 0x9:
                        conn.send(payload, 0xA)
                    elif opcode == 0x8:
                        break
            finally:
                conn.close()
            if data.startswith(b"SSH-"):
                banner = data.split(b"\n", 1)[0].decode("utf-8", "replace").strip()
                ok("websocket", f"101 upgrade, banner {banner}")
            else:
                bad("websocket", f"101 upgrade but no SSH banner: {data[:80]!r}")
        except WSError as exc:
            detail = f"HTTP {exc.status}" if exc.status else str(exc)
            if exc.body:
                detail += f" body={exc.body[:120]!r}"
            bad("websocket", detail)
        except Exception as exc:
            bad("websocket", str(exc))
    else:
        try:
            with socket.create_connection((str(profile["ssh_host"]), int(profile["ssh_port"])),
                                          timeout=float(args.timeout)) as sock:
                banner = sock.recv(255)
            if banner.startswith(b"SSH-"):
                ok("tcp", banner.split(b"\n", 1)[0].decode("utf-8", "replace").strip())
            else:
                bad("tcp", f"unexpected banner: {banner[:60]!r}")
        except Exception as exc:
            bad("tcp", str(exc))

    if identity is not None:
        try:
            command_args, env = build_ssh(data_dir, name, profile, command=["true"], batch=True)
            result = subprocess.run(command_args, env=env, capture_output=True, text=True, timeout=45)
            if result.returncode == 0:
                ok("auth", "SSH key accepted")
            else:
                detail = (result.stderr or "").strip().splitlines()
                bad("auth", detail[-1] if detail else f"exit {result.returncode}")
        except subprocess.TimeoutExpired:
            bad("auth", "SSH command timed out")
        except Exception as exc:
            bad("auth", str(exc))

    print()
    if failures:
        print(f"doctor: {failures} check(s) failed")
        return 1
    print("doctor: all checks passed")
    return 0


def cmd_selftest(_args: argparse.Namespace, _data_dir: Path) -> int:
    checks: List[str] = []

    def check(condition: bool, label: str) -> None:
        if not condition:
            raise CliError(f"selftest failed: {label}")
        checks.append(label)

    accept = ws_accept_value("dGhlIHNhbXBsZSBub25jZQ==")
    check(accept == "s3pPLMBiTxaQ9kYGzzhZRbK+xOo=", "RFC 6455 accept value")
    for size in (5, 126, 70000):
        left, right = socket.socketpair()
        try:
            payload = bytes((index * 37) % 256 for index in range(size))
            left.sendall(build_frame(payload, opcode=0x2, mask=True))
            buffer = bytearray()
            opcode, received = read_frame_sync(right, buffer, require_mask=True)
            check(opcode == 0x2 and received == payload, f"frame roundtrip {size}")
        finally:
            left.close()
            right.close()
    invite = {"v": 1, "name": "lab", "transport": "wss", "ws_url": "wss://example/ssh",
              "token": "abc", "ssh_user": "root", "ssh_host": "example", "ssh_port": 22}
    decoded = decode_invite(encode_invite(invite))
    check(decoded["name"] == "lab" and decoded["ws_url"] == "wss://example/ssh", "invite roundtrip")
    profile = normalize_profile("lab", {"transport": "wss", "ws_url": "wss://example/ssh",
                                        "token": "x", "ssh_user": "root", "ssh_host": "example"})
    check(profile["transport"] == "wss" and profile["ssh_port"] == 22, "profile normalize")
    check(known_hosts_entry("example", 22, "ssh-ed25519 AAAA") == "example ssh-ed25519 AAAA",
          "known_hosts default port")
    check(known_hosts_entry("example", 2222, "ssh-ed25519 AAAA") == "[example]:2222 ssh-ed25519 AAAA",
          "known_hosts custom port")
    routes = {"routes": [
        {"name": "files", "port": 8081, "path": "/r/files/", "ws": True, "strip": True},
        {"name": "api", "port": 9000, "path": "/r/api/", "ws": False, "strip": False},
    ]}
    rendered = render_routes({"public_host": "example"}, routes)
    check("proxy_pass http://127.0.0.1:8081/;" in rendered, "nginx route strip")
    check("proxy_pass http://127.0.0.1:9000;" in rendered, "nginx route keep prefix")
    portal = render_portal({"public_host": "example"}, routes)
    check("files" in portal and "/r/files/" in portal, "portal render")
    print(f"selftest: OK ({len(checks)} checks)")
    return 0


# ---------------------------------------------------------------------------
# command line interface
# ---------------------------------------------------------------------------

def build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(
        prog="sshkit.py",
        description="Portable SSH client over WebSocket, plus a single-port nginx router.",
    )
    parser.add_argument("--data-dir", help="client data directory (default: next to this script)")
    parser.add_argument("--version", action="version", version=f"%(prog)s {VERSION}")
    sub = parser.add_subparsers(dest="cmd", required=True)

    keygen = sub.add_parser("keygen", help="generate an ed25519 key for a profile")
    keygen.add_argument("--name", default="lab", help="profile/key name (default: lab)")
    keygen.add_argument("--force", action="store_true")

    imp = sub.add_parser("import", help="import a client invite")
    imp.add_argument("--invite", required=True, help="invite string, or - for stdin")
    imp.add_argument("--name", help="override profile name")
    imp.add_argument("--identity", help="override identity file path")

    profile = sub.add_parser("profile", help="manage saved profiles")
    profile_sub = profile.add_subparsers(dest="action", required=True)
    profile_sub.add_parser("list")
    show = profile_sub.add_parser("show")
    show.add_argument("name", nargs="?")
    show.add_argument("--show-secrets", action="store_true")
    remove = profile_sub.add_parser("remove")
    remove.add_argument("name", nargs="?")
    remove.add_argument("--yes", action="store_true")
    default = profile_sub.add_parser("default")
    default.add_argument("name")

    doctor = sub.add_parser("doctor", help="check a profile end to end")
    doctor.add_argument("profile", nargs="?")
    doctor.add_argument("--timeout", type=float, default=15.0)

    connect = sub.add_parser("connect", help="open an interactive SSH session")
    connect.add_argument("profile", nargs="?")
    connect.add_argument("-t", "--tty", action="store_true")

    run = sub.add_parser("run", help="run a command on the remote host")
    run.add_argument("profile")
    run.add_argument("-t", "--tty", action="store_true")
    run.add_argument("--batch", action="store_true")
    run.add_argument("command", nargs=argparse.REMAINDER)

    upload = sub.add_parser("upload", help="copy a local file to the remote host")
    upload.add_argument("profile")
    upload.add_argument("local")
    upload.add_argument("remote")
    upload.add_argument("-r", "--recursive", action="store_true")

    download = sub.add_parser("download", help="copy a remote file to this machine")
    download.add_argument("profile")
    download.add_argument("remote")
    download.add_argument("local")
    download.add_argument("-r", "--recursive", action="store_true")

    sftp = sub.add_parser("sftp", help="open an interactive sftp session")
    sftp.add_argument("profile")
    sftp.add_argument("remote_path", nargs="?")

    tunnel = sub.add_parser("tunnel", help="open SSH port forwards")
    tunnel.add_argument("profile")
    tunnel.add_argument("-L", dest="local", action="append", metavar="SPEC")
    tunnel.add_argument("-R", dest="remote", action="append", metavar="SPEC")
    tunnel.add_argument("-D", dest="dynamic", action="append", metavar="SPEC")

    socks = sub.add_parser("socks", help="open a local SOCKS5 proxy")
    socks.add_argument("profile")
    socks.add_argument("-p", "--port", type=int, default=1080)

    route = sub.add_parser("route", help="manage nginx routes on the server")
    route_sub = route.add_subparsers(dest="action", required=True)
    route_add = route_sub.add_parser("add")
    route_add.add_argument("profile")
    route_add.add_argument("name")
    route_add.add_argument("port", type=int)
    route_add.add_argument("--path")
    route_add.add_argument("--no-ws", action="store_true")
    route_add.add_argument("--keep-prefix", action="store_true")
    route_add.add_argument("--force", action="store_true")
    route_list = route_sub.add_parser("list")
    route_list.add_argument("profile")
    route_remove = route_sub.add_parser("remove")
    route_remove.add_argument("profile")
    route_remove.add_argument("name")

    probe = sub.add_parser("probe", help="test a WebSocket endpoint from outside")
    probe.add_argument("--url", required=True)
    probe.add_argument("--token", default="")
    probe.add_argument("--expect", choices=("echo", "ssh"), default="echo")
    probe.add_argument("--timeout", type=float, default=20.0)

    serve_ws = sub.add_parser("serve-ws", help="run the server WebSocket bridge")
    serve_ws.add_argument("--config", default=DEFAULT_SERVER_CONFIG)
    serve_ws.add_argument("--listen-host")
    serve_ws.add_argument("--listen-port", type=int)
    serve_ws.add_argument("--path")
    serve_ws.add_argument("--token")
    serve_ws.add_argument("--token-file")
    serve_ws.add_argument("--target-host")
    serve_ws.add_argument("--target-port", type=int)
    serve_ws.add_argument("--allow-no-token", action="store_true")

    serve_echo = sub.add_parser("serve-echo", help="temporary WebSocket echo server (probe)")
    serve_echo.add_argument("--listen-host", default="0.0.0.0")
    serve_echo.add_argument("--listen-port", type=int, default=18080)
    serve_echo.add_argument("--path", default="/ssh")
    serve_echo.add_argument("--token", default="")

    routes_gen = sub.add_parser("routes-gen", help="render nginx routes from routes.json")
    routes_gen.add_argument("--config", required=True)
    routes_gen.add_argument("--no-test", action="store_true")
    routes_gen.add_argument("--reload", action="store_true")

    portal_gen = sub.add_parser("portal-gen", help="render the portal page")
    portal_gen.add_argument("--config", required=True)

    route_add_server = sub.add_parser("route-add", help="server: add an nginx route")
    route_add_server.add_argument("--config", default=DEFAULT_SERVER_CONFIG)
    route_add_server.add_argument("name")
    route_add_server.add_argument("port", type=int)
    route_add_server.add_argument("--path")
    route_add_server.add_argument("--no-ws", action="store_true")
    route_add_server.add_argument("--keep-prefix", action="store_true")
    route_add_server.add_argument("--no-reload", action="store_true")
    route_add_server.add_argument("--force", action="store_true")

    route_remove_server = sub.add_parser("route-remove", help="server: remove an nginx route")
    route_remove_server.add_argument("--config", default=DEFAULT_SERVER_CONFIG)
    route_remove_server.add_argument("name")
    route_remove_server.add_argument("--no-reload", action="store_true")

    route_list_server = sub.add_parser("route-list", help="server: list nginx routes")
    route_list_server.add_argument("--config", default=DEFAULT_SERVER_CONFIG)

    sub.add_parser("selftest", help="run offline self tests")
    sub.add_parser("wsproxy", help=argparse.SUPPRESS)
    return parser


def main(argv: Optional[List[str]] = None) -> int:
    parser = build_parser()
    args = parser.parse_args(argv)
    data_dir = Path(args.data_dir).expanduser().resolve() if args.data_dir else default_data_dir()
    try:
        if args.cmd == "keygen":
            return cmd_keygen(args, data_dir)
        if args.cmd == "import":
            return cmd_import(args, data_dir)
        if args.cmd == "profile":
            return cmd_profile(args, data_dir)
        if args.cmd == "doctor":
            return cmd_doctor(args, data_dir)
        if args.cmd == "connect":
            return cmd_connect(args, data_dir)
        if args.cmd == "run":
            return cmd_run(args, data_dir)
        if args.cmd == "upload":
            return cmd_upload(args, data_dir)
        if args.cmd == "download":
            return cmd_download(args, data_dir)
        if args.cmd == "sftp":
            return cmd_sftp(args, data_dir)
        if args.cmd == "tunnel":
            return cmd_tunnel(args, data_dir)
        if args.cmd == "socks":
            return cmd_socks(args, data_dir)
        if args.cmd == "route":
            return cmd_route_client(args, data_dir)
        if args.cmd == "probe":
            return probe_ws(args.url, args.token, args.expect, args.timeout)
        if args.cmd == "serve-ws":
            return cmd_serve_ws(args, data_dir)
        if args.cmd == "serve-echo":
            return cmd_serve_echo(args, data_dir)
        if args.cmd == "routes-gen":
            return cmd_routes_gen(args, data_dir)
        if args.cmd == "portal-gen":
            return cmd_portal_gen(args, data_dir)
        if args.cmd == "route-add":
            return cmd_route_add(args, data_dir)
        if args.cmd == "route-remove":
            return cmd_route_remove(args, data_dir)
        if args.cmd == "route-list":
            return cmd_route_list(args, data_dir)
        if args.cmd == "selftest":
            return cmd_selftest(args, data_dir)
        if args.cmd == "wsproxy":
            return wsproxy_main(data_dir)
        raise CliError(f"unknown command: {args.cmd}")
    except CliError as exc:
        eprint(f"sshkit: {exc}")
        return 2
    except KeyboardInterrupt:
        return 130


if __name__ == "__main__":
    raise SystemExit(main())
