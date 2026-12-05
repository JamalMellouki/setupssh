// HTTP/WebSocket reverse proxy for one route.

use crate::config::Route;
use crate::http::{Conn, Request};
use std::io::{self, Read, Write};
use std::net::{Shutdown, SocketAddr, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

pub struct Upstream {
    pub stream: TcpStream,
}

pub fn connect(route: &Route) -> io::Result<Upstream> {
    let addr: SocketAddr = format!("127.0.0.1:{}", route.port)
        .parse()
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error))?;
    let stream = TcpStream::connect_timeout(&addr, Duration::from_secs(10))?;
    Ok(Upstream { stream })
}

pub fn proxy(
    mut conn: Conn,
    req: &Request,
    route: &Route,
    upstream_path: &str,
    mut upstream: Upstream,
    client_ip: &str,
    proto: &str,
    keep_auth: bool,
) -> io::Result<()> {
    let websocket = req.is_websocket() && route.ws;
    let head = build_head(
        req,
        route,
        upstream_path,
        client_ip,
        proto,
        websocket,
        keep_auth,
    );
    upstream.stream.write_all(head.as_bytes())?;
    if !conn.buf.is_empty() {
        upstream.stream.write_all(&conn.buf)?;
        conn.buf.clear();
    }
    upstream.stream.flush()?;
    conn.stream.set_nodelay(true).ok();
    upstream.stream.set_nodelay(true).ok();

    // Uploads and exec calls can legitimately run for minutes; keep the
    // tunnel open long enough for the 1 GiB transfer limit and the 600s
    // execution limit. The API enforces its own tighter limits.
    let timeout = Duration::from_secs(3600);
    conn.set_read_timeout(Some(timeout))?;
    conn.set_write_timeout(Some(Duration::from_secs(60)))?;
    upstream.stream.set_read_timeout(Some(timeout))?;
    upstream.stream.set_write_timeout(Some(Duration::from_secs(60)))?;

    let mut client = conn;
    let mut upstream_reader = upstream.stream;
    let upstream_writer = upstream_reader.try_clone()?;
    let client_writer = client.stream.try_clone()?;
    let client_shutdown = client.stream.try_clone()?;
    let upstream_shutdown = upstream_reader.try_clone()?;
    let stop = Arc::new(AtomicBool::new(false));

    let client_stop = stop.clone();
    let upload = thread::spawn(move || {
        let mut up = upstream_writer;
        let mut buffer = [0u8; 32 * 1024];
        loop {
            if client_stop.load(Ordering::Relaxed) {
                break;
            }
            match client.read_some(&mut buffer) {
                Ok(0) => {
                    let _ = up.shutdown(Shutdown::Write);
                    break;
                }
                Ok(n) => {
                    if up.write_all(&buffer[..n]).is_err() {
                        break;
                    }
                }
                Err(ref error)
                    if error.kind() == io::ErrorKind::WouldBlock
                        || error.kind() == io::ErrorKind::TimedOut =>
                {
                    continue;
                }
                Err(_) => break,
            }
        }
        let _ = up.shutdown(Shutdown::Both);
    });

    let mut client_write = client_writer;
    let mut buffer = [0u8; 32 * 1024];
    loop {
        match upstream_reader.read(&mut buffer) {
            Ok(0) => break,
            Ok(n) => {
                if client_write.write_all(&buffer[..n]).is_err() {
                    break;
                }
            }
            Err(ref error)
                if error.kind() == io::ErrorKind::WouldBlock
                    || error.kind() == io::ErrorKind::TimedOut =>
            {
                continue;
            }
            Err(_) => break,
        }
    }

    stop.store(true, Ordering::Relaxed);
    let _ = client_write.shutdown(Shutdown::Write);
    let _ = client_shutdown.shutdown(Shutdown::Both);
    let _ = upstream_reader.shutdown(Shutdown::Both);
    let _ = upstream_shutdown.shutdown(Shutdown::Both);
    let _ = upload.join();
    Ok(())
}

pub fn build_head(
    req: &Request,
    route: &Route,
    upstream_path: &str,
    client_ip: &str,
    proto: &str,
    websocket: bool,
    keep_auth: bool,
) -> String {
    let mut out = String::with_capacity(1024);
    let target = req.target_with_query(upstream_path);
    out.push_str(&format!("{} {} {}\r\n", req.method, target, req.version));

    let mut saw_host = false;
    let mut original_xff: Option<String> = None;
    for (name, value) in &req.headers {
        match name.as_str() {
            "connection" | "keep-alive" | "proxy-connection" | "proxy-authorization" | "te"
            | "trailer" => continue,
            "authorization" if !keep_auth => continue,
            "upgrade" if !websocket => continue,
            "host" => saw_host = true,
            "x-forwarded-for" => {
                original_xff = Some(value.clone());
                continue;
            }
            _ => {}
        }
        if name.starts_with("sec-websocket-") && !websocket {
            continue;
        }
        out.push_str(&format!("{}: {}\r\n", name, value));
    }
    if !saw_host {
        let host = req.host();
        if !host.is_empty() {
            out.push_str(&format!("Host: {}\r\n", host));
        } else {
            out.push_str(&format!("Host: 127.0.0.1:{}\r\n", route.port));
        }
    }
    if websocket {
        out.push_str("Connection: Upgrade\r\n");
        out.push_str("Upgrade: websocket\r\n");
    } else {
        out.push_str("Connection: close\r\n");
    }
    let xff = match original_xff {
        Some(value) if !value.is_empty() => format!("{}, {}", value, client_ip),
        _ => client_ip.to_string(),
    };
    out.push_str(&format!("X-Forwarded-For: {}\r\n", xff));
    out.push_str(&format!("X-Real-IP: {}\r\n", client_ip));
    out.push_str(&format!("X-Forwarded-Proto: {}\r\n", proto));
    let host = req.host();
    if !host.is_empty() {
        out.push_str(&format!("X-Forwarded-Host: {}\r\n", host));
    }
    if route.strip {
        let prefix = route.path.trim_end_matches('/');
        out.push_str(&format!("X-Forwarded-Prefix: {}\r\n", prefix));
    }
    out.push_str("\r\n");
    out
}
