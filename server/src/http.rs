// Minimal HTTP/1.1 request parsing and response writing.
// Only what the router needs: request heads, Basic auth, WebSocket upgrades.

use crate::crypto::{b64_decode, ct_eq};
use std::io::{self, Read, Write};
use std::net::TcpStream;

pub const MAX_HEAD: usize = 64 * 1024;

pub struct Conn {
    pub stream: TcpStream,
    pub buf: Vec<u8>,
}

impl Conn {
    pub fn new(stream: TcpStream) -> Conn {
        Conn {
            stream,
            buf: Vec::with_capacity(4096),
        }
    }

    /// Read one HTTP request head (including the final CRLFCRLF).
    /// Returns Ok(None) on a clean EOF before any byte.
    pub fn read_head(&mut self, max: usize) -> io::Result<Option<Vec<u8>>> {
        loop {
            if let Some(pos) = find_subslice(&self.buf, b"\r\n\r\n") {
                let end = pos + 4;
                let head: Vec<u8> = self.buf[..end].to_vec();
                self.buf.drain(..end);
                return Ok(Some(head));
            }
            if self.buf.len() > max {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "request headers too large",
                ));
            }
            let mut chunk = [0u8; 4096];
            let n = self.stream.read(&mut chunk)?;
            if n == 0 {
                if self.buf.is_empty() {
                    return Ok(None);
                }
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "connection closed inside request headers",
                ));
            }
            self.buf.extend_from_slice(&chunk[..n]);
        }
    }

    /// Read client bytes, first draining anything the HTTP parser buffered.
    pub fn read_some(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if !self.buf.is_empty() {
            let take = std::cmp::min(out.len(), self.buf.len());
            out[..take].copy_from_slice(&self.buf[..take]);
            self.buf.drain(..take);
            return Ok(take);
        }
        self.stream.read(out)
    }

    pub fn write_all(&mut self, data: &[u8]) -> io::Result<()> {
        self.stream.write_all(data)
    }

    pub fn flush(&mut self) -> io::Result<()> {
        self.stream.flush()
    }

    pub fn set_read_timeout(&self, dur: Option<std::time::Duration>) -> io::Result<()> {
        self.stream.set_read_timeout(dur)
    }

    pub fn set_write_timeout(&self, dur: Option<std::time::Duration>) -> io::Result<()> {
        self.stream.set_write_timeout(dur)
    }
}

pub fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || haystack.len() < needle.len() {
        return None;
    }
    haystack.windows(needle.len()).position(|window| window == needle)
}

#[derive(Clone, Debug)]
pub struct Request {
    pub method: String,
    pub target: String,
    pub version: String,
    pub headers: Vec<(String, String)>,
    pub path: String,
    pub query: Option<String>,
}

impl Request {
    pub fn parse(head: &[u8]) -> Result<Request, String> {
        let text = std::str::from_utf8(head).map_err(|_| "request is not valid UTF-8/ASCII".to_string())?;
        let mut lines = text.split("\r\n");
        let request_line = lines.next().ok_or_else(|| "empty request".to_string())?;
        let mut parts = request_line.splitn(3, ' ');
        let method = parts.next().unwrap_or("").to_string();
        let target = parts.next().unwrap_or("").to_string();
        let version = parts.next().unwrap_or("").to_string();
        if method.is_empty() || target.is_empty() || !version.starts_with("HTTP/") {
            return Err("bad request line".to_string());
        }
        if method.len() > 16 || target.len() > 8192 {
            return Err("request line too long".to_string());
        }
        let mut headers = Vec::new();
        for line in lines {
            if line.is_empty() {
                continue;
            }
            let (name, value) = match line.split_once(':') {
                Some(pair) => pair,
                None => continue,
            };
            let name = name.trim();
            if name.is_empty() || name.len() > 128 {
                continue;
            }
            let name = name.to_ascii_lowercase();
            let value = value.trim();
            if value.bytes().any(|b| b == 0 || b == b'\r' || b == b'\n') {
                return Err("invalid header value".to_string());
            }
            headers.push((name, value.to_string()));
            if headers.len() > 128 {
                return Err("too many headers".to_string());
            }
        }

        let (raw_path, query) = split_target(&target)?;
        if !raw_path.starts_with('/') {
            return Err("request path must be absolute".to_string());
        }
        if raw_path.len() > 4096 || query.as_ref().map(|q| q.len() > 8192).unwrap_or(false) {
            return Err("path or query too long".to_string());
        }
        let lower = raw_path.to_ascii_lowercase();
        if lower.contains("%2e") || lower.split('/').any(|part| part == "..") {
            return Err("path traversal rejected".to_string());
        }
        Ok(Request {
            method,
            target,
            version,
            headers,
            path: raw_path,
            query,
        })
    }

    pub fn header(&self, name: &str) -> Option<&str> {
        let name = name.to_ascii_lowercase();
        self.headers
            .iter()
            .find(|(key, _)| *key == name)
            .map(|(_, value)| value.as_str())
    }

    pub fn host(&self) -> &str {
        self.header("host").unwrap_or("")
    }

    pub fn is_websocket(&self) -> bool {
        let connection_ok = self
            .header("connection")
            .map(|value| header_has_token(value, "upgrade"))
            .unwrap_or(false);
        let upgrade_ok = self
            .header("upgrade")
            .map(|value| value.eq_ignore_ascii_case("websocket"))
            .unwrap_or(false);
        connection_ok && upgrade_ok
    }

    pub fn target_with_query(&self, path: &str) -> String {
        match &self.query {
            Some(query) => format!("{}?{}", path, query),
            None => path.to_string(),
        }
    }

    pub fn query_token(&self) -> Option<&str> {
        let query = self.query.as_deref()?;
        for pair in query.split('&') {
            let mut pieces = pair.splitn(2, '=');
            let key = pieces.next().unwrap_or("");
            if key == "token" {
                return pieces.next();
            }
        }
        None
    }

    /// `Authorization: Bearer <token>`, used when a proxy strips custom headers.
    pub fn bearer_token(&self) -> Option<&str> {
        let header = self.header("authorization")?;
        let mut pieces = header.splitn(2, ' ');
        let scheme = pieces.next().unwrap_or("");
        if !scheme.eq_ignore_ascii_case("bearer") {
            return None;
        }
        pieces.next().map(str::trim).filter(|value| !value.is_empty())
    }
}

fn split_target(target: &str) -> Result<(String, Option<String>), String> {
    let mut rest = target;
    if let Some(after_scheme) = target
        .strip_prefix("http://")
        .or_else(|| target.strip_prefix("https://"))
    {
        match after_scheme.find('/') {
            Some(pos) => rest = &after_scheme[pos..],
            None => rest = "/",
        }
    }
    let mut pieces = rest.splitn(2, '?');
    let path = pieces.next().unwrap_or("/").to_string();
    let query = pieces.next().map(|value| value.to_string());
    Ok((path, query))
}

pub fn header_has_token(value: &str, token: &str) -> bool {
    value
        .split(',')
        .any(|part| part.trim().eq_ignore_ascii_case(token))
}

pub fn basic_auth_ok(req: &Request, user: &str, pass: &str) -> bool {
    if pass.is_empty() {
        return true;
    }
    let header = match req.header("authorization") {
        Some(value) => value,
        None => return false,
    };
    let mut pieces = header.splitn(2, ' ');
    let scheme = pieces.next().unwrap_or("");
    let payload = pieces.next().unwrap_or("");
    if !scheme.eq_ignore_ascii_case("basic") {
        return false;
    }
    let decoded = match b64_decode(payload) {
        Some(value) => value,
        None => return false,
    };
    let expected = format!("{}:{}", user, pass);
    ct_eq(&decoded, expected.as_bytes())
}

pub fn response(
    status: u16,
    reason: &str,
    content_type: &str,
    body: &[u8],
    extra_headers: &[(&str, &str)],
) -> Vec<u8> {
    let mut out = Vec::with_capacity(body.len() + 256);
    out.extend_from_slice(format!("HTTP/1.1 {} {}\r\n", status, reason).as_bytes());
    out.extend_from_slice(format!("Content-Type: {}\r\n", content_type).as_bytes());
    out.extend_from_slice(format!("Content-Length: {}\r\n", body.len()).as_bytes());
    out.extend_from_slice(b"Connection: close\r\n");
    out.extend_from_slice(b"X-Content-Type-Options: nosniff\r\n");
    out.extend_from_slice(b"Cache-Control: no-store\r\n");
    for (name, value) in extra_headers {
        out.extend_from_slice(format!("{}: {}\r\n", name, value).as_bytes());
    }
    out.extend_from_slice(b"\r\n");
    out.extend_from_slice(body);
    out
}

pub fn text_response(status: u16, reason: &str, text: &str) -> Vec<u8> {
    response(status, reason, "text/plain; charset=utf-8", text.as_bytes(), &[])
}

pub fn reason(code: u16) -> &'static str {
    match code {
        200 => "OK",
        301 => "Moved Permanently",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        426 => "Upgrade Required",
        500 => "Internal Server Error",
        502 => "Bad Gateway",
        503 => "Service Unavailable",
        _ => "Error",
    }
}

/// Tiny localhost GET used by status/doctor. Plain HTTP only.
pub fn local_get(host: &str, port: u16, path: &str, timeout: std::time::Duration) -> io::Result<(u16, Vec<u8>)> {
    use std::net::{SocketAddr, ToSocketAddrs};
    let addr: SocketAddr = (host, port)
        .to_socket_addrs()?
        .next()
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no address"))?;
    let mut stream = TcpStream::connect_timeout(&addr, timeout)?;
    stream.set_read_timeout(Some(timeout))?;
    stream.set_write_timeout(Some(timeout))?;
    let request = format!(
        "GET {} HTTP/1.1\r\nHost: {}:{}\r\nUser-Agent: sshkitd\r\nConnection: close\r\n\r\n",
        path, host, port
    );
    stream.write_all(request.as_bytes())?;
    let mut data = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        let n = stream.read(&mut chunk)?;
        if n == 0 {
            break;
        }
        data.extend_from_slice(&chunk[..n]);
        if data.len() > 64 * 1024 {
            break;
        }
    }
    let text = String::from_utf8_lossy(&data);
    let status = text
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .and_then(|value| value.parse::<u16>().ok())
        .unwrap_or(0);
    Ok((status, data))
}

pub fn html_escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 16);
    for ch in text.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(ch),
        }
    }
    out
}
