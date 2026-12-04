// WebSocket (RFC 6455) server side and a tiny client used by probes.
// No TLS here: the platform terminates TLS and forwards plain HTTP.

use crate::crypto::{b64_encode, random_bytes, sha1};
use crate::http::{Conn, Request};
use std::io::{self, Read, Write};
use std::net::{Shutdown, TcpStream, ToSocketAddrs};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

const WS_GUID: &str = "258EAFA5-E914-47DA-95CA-C5AB0DC85B11";
const MAX_MESSAGE: usize = 4 * 1024 * 1024;

pub fn accept_key(key: &str) -> String {
    let mut input = String::with_capacity(key.len() + WS_GUID.len());
    input.push_str(key);
    input.push_str(WS_GUID);
    b64_encode(&sha1(input.as_bytes()))
}

pub fn handshake(conn: &mut Conn, req: &Request) -> io::Result<()> {
    let version = req.header("sec-websocket-version").unwrap_or("");
    if version != "13" {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "unsupported websocket version",
        ));
    }
    let key = req
        .header("sec-websocket-key")
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "missing websocket key"))?;
    if key.len() > 128 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid websocket key",
        ));
    }
    let accept = accept_key(key);
    let response = format!(
        "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {}\r\n\r\n",
        accept
    );
    conn.write_all(response.as_bytes())?;
    conn.flush()?;
    Ok(())
}

#[derive(Debug)]
pub enum Message {
    Data(Vec<u8>),
    Ping(Vec<u8>),
    Pong,
    Close(Vec<u8>),
    Eof,
}

pub struct WsReader {
    partial: Vec<u8>,
    partial_opcode: Option<u8>,
    require_mask: bool,
}

impl WsReader {
    pub fn new(require_mask: bool) -> WsReader {
        WsReader {
            partial: Vec::new(),
            partial_opcode: None,
            require_mask,
        }
    }

    pub fn next(&mut self, conn: &mut Conn) -> io::Result<Message> {
        loop {
            let frame = match read_frame(conn, self.require_mask, MAX_MESSAGE)? {
                Some(frame) => frame,
                None => return Ok(Message::Eof),
            };
            match frame.opcode {
                0x8 => return Ok(Message::Close(frame.payload)),
                0x9 => return Ok(Message::Ping(frame.payload)),
                0xA => return Ok(Message::Pong),
                0x1 | 0x2 => {
                    if self.partial_opcode.is_some() {
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidData,
                            "new data frame while fragmented message is open",
                        ));
                    }
                    if frame.fin {
                        return Ok(Message::Data(frame.payload));
                    }
                    self.partial_opcode = Some(frame.opcode);
                    self.partial = frame.payload;
                }
                0x0 => {
                    if self.partial_opcode.is_none() {
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidData,
                            "unexpected continuation frame",
                        ));
                    }
                    if self.partial.len() + frame.payload.len() > MAX_MESSAGE {
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidData,
                            "websocket message too large",
                        ));
                    }
                    self.partial.extend_from_slice(&frame.payload);
                    if frame.fin {
                        let payload = std::mem::take(&mut self.partial);
                        self.partial_opcode = None;
                        return Ok(Message::Data(payload));
                    }
                }
                _ => {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "unsupported websocket opcode",
                    ))
                }
            }
        }
    }
}

struct Frame {
    fin: bool,
    opcode: u8,
    payload: Vec<u8>,
}

fn read_frame(conn: &mut Conn, require_mask: bool, max: usize) -> io::Result<Option<Frame>> {
    let first_two = match read_exact_or_eof(conn, 2)? {
        Some(value) => value,
        None => return Ok(None),
    };
    let first = first_two[0];
    let second = first_two[1];
    let fin = first & 0x80 != 0;
    if first & 0x70 != 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "websocket extensions are not supported",
        ));
    }
    let opcode = first & 0x0F;
    let masked = second & 0x80 != 0;
    if require_mask && !masked {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "client websocket frame is not masked",
        ));
    }
    let mut length = (second & 0x7F) as usize;
    if length == 126 {
        let bytes = read_exact_or_eof(conn, 2)?.ok_or_else(|| {
            io::Error::new(io::ErrorKind::UnexpectedEof, "missing websocket length")
        })?;
        length = u16::from_be_bytes([bytes[0], bytes[1]]) as usize;
    } else if length == 127 {
        let bytes = read_exact_or_eof(conn, 8)?.ok_or_else(|| {
            io::Error::new(io::ErrorKind::UnexpectedEof, "missing websocket length")
        })?;
        let value = u64::from_be_bytes([
            bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
        ]);
        if value > max as u64 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "websocket frame too large",
            ));
        }
        length = value as usize;
    }
    if length > max {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "websocket frame too large",
        ));
    }
    if opcode >= 0x8 && (length > 125 || !fin) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid websocket control frame",
        ));
    }
    let mask_key = if masked {
        read_exact_or_eof(conn, 4)?.ok_or_else(|| {
            io::Error::new(io::ErrorKind::UnexpectedEof, "missing websocket mask")
        })?
    } else {
        Vec::new()
    };
    let mut payload = if length == 0 {
        Vec::new()
    } else {
        read_exact_or_eof(conn, length)?.ok_or_else(|| {
            io::Error::new(io::ErrorKind::UnexpectedEof, "missing websocket payload")
        })?
    };
    if masked {
        for (index, byte) in payload.iter_mut().enumerate() {
            *byte ^= mask_key[index & 3];
        }
    }
    Ok(Some(Frame {
        fin,
        opcode,
        payload,
    }))
}

fn read_exact_or_eof(conn: &mut Conn, size: usize) -> io::Result<Option<Vec<u8>>> {
    let mut out = vec![0u8; size];
    let mut filled = 0;
    while filled < size {
        let got = conn.read_some(&mut out[filled..])?;
        if got == 0 {
            if filled == 0 {
                return Ok(None);
            }
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "connection closed inside websocket frame",
            ));
        }
        filled += got;
    }
    Ok(Some(out))
}

pub fn write_frame<W: Write>(stream: &mut W, opcode: u8, payload: &[u8], mask: bool) -> io::Result<()> {
    let length = payload.len();
    let mut out = Vec::with_capacity(length + 14);
    out.push(0x80 | (opcode & 0x0F));
    let mask_bit = if mask { 0x80 } else { 0 };
    if length < 126 {
        out.push(mask_bit | length as u8);
    } else if length <= 0xFFFF {
        out.push(mask_bit | 126);
        out.extend_from_slice(&(length as u16).to_be_bytes());
    } else {
        out.push(mask_bit | 127);
        out.extend_from_slice(&(length as u64).to_be_bytes());
    }
    if mask {
        let key = random_bytes(4);
        out.extend_from_slice(&key);
        for (index, byte) in payload.iter().enumerate() {
            out.push(byte ^ key[index & 3]);
        }
    } else {
        out.extend_from_slice(payload);
    }
    stream.write_all(&out)
}

fn send_shared(
    writer: &Arc<Mutex<TcpStream>>,
    opcode: u8,
    payload: &[u8],
    mask: bool,
) -> io::Result<()> {
    let mut stream = writer
        .lock()
        .map_err(|_| io::Error::new(io::ErrorKind::Other, "websocket writer poisoned"))?;
    write_frame(&mut *stream, opcode, payload, mask)
}

pub fn connect_target(addr: &str, timeout: Duration) -> io::Result<TcpStream> {
    let mut last_error = io::Error::new(io::ErrorKind::NotFound, "no address resolved");
    for socket in addr.to_socket_addrs()? {
        match TcpStream::connect_timeout(&socket, timeout) {
            Ok(stream) => return Ok(stream),
            Err(error) => last_error = error,
        }
    }
    Err(last_error)
}

/// Pump one WebSocket connection to one raw TCP connection (sshd).
/// The caller has already completed the WebSocket handshake.
pub fn run_tunnel(mut conn: Conn, target: TcpStream, stop: Arc<AtomicBool>) -> io::Result<()> {
    conn.stream.set_nodelay(true).ok();
    target.set_nodelay(true).ok();
    conn.set_read_timeout(Some(Duration::from_secs(3600)))?;
    conn.set_write_timeout(Some(Duration::from_secs(60)))?;
    target.set_read_timeout(Some(Duration::from_secs(3600)))?;
    target.set_write_timeout(Some(Duration::from_secs(60)))?;

    let client_writer = Arc::new(Mutex::new(conn.stream.try_clone()?));
    let client_shutdown = conn.stream.try_clone()?;
    let tcp_writer = target.try_clone()?;
    let tcp_shutdown = target.try_clone()?;

    let ping_writer = client_writer.clone();
    let ping_stop = stop.clone();
    thread::spawn(move || {
        let mut last = Instant::now();
        while !ping_stop.load(Ordering::Relaxed) {
            thread::sleep(Duration::from_secs(5));
            if last.elapsed() >= Duration::from_secs(25) {
                if send_shared(&ping_writer, 0x9, b"", false).is_err() {
                    ping_stop.store(true, Ordering::Relaxed);
                    break;
                }
                last = Instant::now();
            }
        }
    });

    let up_writer = client_writer.clone();
    let up_client_shutdown = client_shutdown.try_clone()?;
    let up_stop = stop.clone();
    let up = thread::spawn(move || {
        let mut reader = WsReader::new(true);
        let mut tcp = tcp_writer;
        loop {
            if up_stop.load(Ordering::Relaxed) {
                break;
            }
            match reader.next(&mut conn) {
                Ok(Message::Data(data)) => {
                    if tcp.write_all(&data).is_err() {
                        break;
                    }
                }
                Ok(Message::Ping(data)) => {
                    if send_shared(&up_writer, 0xA, &data, false).is_err() {
                        break;
                    }
                }
                Ok(Message::Pong) => {}
                Ok(Message::Close(data)) => {
                    let take = std::cmp::min(data.len(), 125);
                    let _ = send_shared(&up_writer, 0x8, &data[..take], false);
                    break;
                }
                Ok(Message::Eof) => break,
                Err(_) => break,
            }
        }
        let _ = tcp.shutdown(Shutdown::Both);
        up_stop.store(true, Ordering::Relaxed);
        let _ = up_client_shutdown.shutdown(Shutdown::Both);
    });

    let mut tcp_reader = target;
    let mut buffer = [0u8; 32 * 1024];
    loop {
        if stop.load(Ordering::Relaxed) {
            break;
        }
        match tcp_reader.read(&mut buffer) {
            Ok(0) => {
                let _ = send_shared(&client_writer, 0x8, &[0x03, 0xE8], false);
                break;
            }
            Ok(n) => {
                if send_shared(&client_writer, 0x2, &buffer[..n], false).is_err() {
                    break;
                }
            }
            Err(error)
                if error.kind() == io::ErrorKind::WouldBlock
                    || error.kind() == io::ErrorKind::TimedOut =>
            {
                continue;
            }
            Err(_) => break,
        }
    }

    stop.store(true, Ordering::Relaxed);
    let _ = client_shutdown.shutdown(Shutdown::Both);
    let _ = tcp_reader.shutdown(Shutdown::Both);
    let _ = tcp_shutdown.shutdown(Shutdown::Both);
    let _ = up.join();
    Ok(())
}

/// Plain ws:// probe used by `sshkitd probe` and `doctor`.
pub fn probe_ssh(
    host: &str,
    port: u16,
    path: &str,
    token: &str,
    timeout: Duration,
) -> Result<String, String> {
    let addr = format!("{}:{}", host, port);
    let stream = connect_target(&addr, timeout).map_err(|error| error.to_string())?;
    stream.set_read_timeout(Some(timeout)).map_err(|e| e.to_string())?;
    stream.set_write_timeout(Some(timeout)).map_err(|e| e.to_string())?;
    let mut conn = Conn::new(stream);
    let key = b64_encode(&random_bytes(16));
    let request = format!(
        "GET {} HTTP/1.1\r\nHost: {}:{}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: {}\r\nSec-WebSocket-Version: 13\r\nX-SSHKit-Token: {}\r\nUser-Agent: sshkitd\r\n\r\n",
        path, host, port, key, token
    );
    conn.write_all(request.as_bytes()).map_err(|e| e.to_string())?;
    conn.flush().map_err(|e| e.to_string())?;
    let head = conn
        .read_head(64 * 1024)
        .map_err(|e| e.to_string())?
        .ok_or_else(|| "connection closed during websocket handshake".to_string())?;
    let text = String::from_utf8_lossy(&head);
    let status = text
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .and_then(|value| value.parse::<u16>().ok())
        .unwrap_or(0);
    if status != 101 {
        return Err(format!("websocket upgrade failed (HTTP {})", status));
    }
    let expected = accept_key(&key);
    if !text
        .to_ascii_lowercase()
        .contains(&format!("sec-websocket-accept: {}", expected.to_ascii_lowercase()))
    {
        return Err("invalid websocket accept value".to_string());
    }
    let mut reader = WsReader::new(false);
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        match reader.next(&mut conn) {
            Ok(Message::Data(data)) => {
                if data.starts_with(b"SSH-") {
                    let banner = String::from_utf8_lossy(&data)
                        .lines()
                        .next()
                        .unwrap_or("")
                        .trim()
                        .to_string();
                    return Ok(banner);
                }
                if !data.is_empty() {
                    return Err(format!("unexpected data: {:?}", &data[..std::cmp::min(data.len(), 80)]));
                }
            }
            Ok(Message::Ping(data)) => {
                // The probe only reads; a server ping is harmless.
                let _ = data;
            }
            Ok(Message::Close(_)) | Ok(Message::Eof) => {
                return Err("websocket closed before SSH banner".to_string())
            }
            Ok(Message::Pong) => {}
            Err(error) => return Err(error.to_string()),
        }
    }
    Err("timeout waiting for SSH banner".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rfc_accept() {
        assert_eq!(
            accept_key("dGhlIHNhbXBsZSBub25jZQ=="),
            "s3pPLMBiTxaQ9kYGzzhZRbK+xOo="
        );
    }

    #[test]
    fn frame_roundtrip() {
        use std::io::Read;
        use std::os::unix::net::UnixStream;
        let (mut left, mut right) = UnixStream::pair().unwrap();
        write_frame(&mut left, 0x2, b"hello", true).unwrap();
        // Read directly from the raw socket via a TcpStream-like shim is not
        // possible here, so just check the header bytes.
        let mut header = [0u8; 2];
        right.read_exact(&mut header).unwrap();
        assert_eq!(header[0], 0x82);
        assert_eq!(header[1] & 0x80, 0x80);
        assert_eq!(header[1] & 0x7F, 5);
    }
}
