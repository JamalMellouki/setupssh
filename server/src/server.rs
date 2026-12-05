// Listener, connection dispatch, hot reload and graceful shutdown.

use crate::config::{Config, Route};
use crate::http::{self, Conn, Request};
use crate::portal;
use crate::proxy;
use std::fs;
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

static STOP: AtomicBool = AtomicBool::new(false);
static RELOAD: AtomicBool = AtomicBool::new(false);

#[cfg(unix)]
mod signals {
    use super::{RELOAD, STOP};
    use std::sync::atomic::Ordering;

    pub const SIGHUP: i32 = 1;
    pub const SIGINT: i32 = 2;
    pub const SIGTERM: i32 = 15;

    extern "C" {
        fn signal(signum: i32, handler: usize) -> usize;
    }

    extern "C" fn on_hup(_: i32) {
        RELOAD.store(true, Ordering::SeqCst);
    }

    extern "C" fn on_stop(_: i32) {
        STOP.store(true, Ordering::SeqCst);
    }

    pub fn install() {
        unsafe {
            signal(SIGHUP, on_hup as usize);
            signal(SIGINT, on_stop as usize);
            signal(SIGTERM, on_stop as usize);
        }
    }
}

#[cfg(not(unix))]
mod signals {
    pub fn install() {}
}

#[derive(Clone)]
struct State {
    config: Config,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Watch {
    config: Option<SystemTime>,
    routes: Option<SystemTime>,
}

pub fn serve(config_path: &str) -> Result<(), String> {
    signals::install();
    let config = Config::load(Path::new(config_path))?;
    let listen = config.listen.clone();
    let listener = TcpListener::bind(&listen).map_err(|error| {
        format!(
            "cannot listen on {}: {} (is another app using the port?)",
            listen, error
        )
    })?;
    listener
        .set_nonblocking(true)
        .map_err(|error| format!("cannot configure listener: {}", error))?;
    let state = Arc::new(RwLock::new(State { config }));
    let mut watch = current_watch(Path::new(config_path), &state.read().unwrap().config);
    let mut last_check = Instant::now();
    let mut last_reload_error: Option<String> = None;

    {
        let state = state.read().unwrap();
        println!(
            "sshkitd {} listening on {} -> api 127.0.0.1:{}",
            crate::VERSION,
            state.config.listen,
            state.config.api_port
        );
        println!(
            "public {}  routes: {}  concurrency: unlimited",
            state.config.base_url(),
            state.config.routes.len()
        );
    }

    while !STOP.load(Ordering::SeqCst) {
        match listener.accept() {
            Ok((stream, peer)) => {
                let state_snapshot = state.read().unwrap().clone();
                thread::spawn(move || handle_client(stream, peer, state_snapshot));
            }
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                thread::sleep(Duration::from_millis(50));
            }
            Err(error) => {
                eprintln!("sshkitd: accept error: {}", error);
                thread::sleep(Duration::from_millis(250));
            }
        }

        let force_reload = RELOAD.swap(false, Ordering::SeqCst);
        if force_reload || last_check.elapsed() >= Duration::from_secs(1) {
            last_check = Instant::now();
            let current = current_watch(Path::new(config_path), &state.read().unwrap().config);
            if force_reload || current != watch {
                match reload(config_path) {
                    Ok(new_state) => {
                        watch = current_watch(Path::new(config_path), &new_state.config);
                        let routes = new_state.config.routes.len();
                        *state.write().unwrap() = new_state;
                        last_reload_error = None;
                        eprintln!("sshkitd: config reloaded ({} routes)", routes);
                    }
                    Err(error) => {
                        if last_reload_error.as_deref() != Some(error.as_str()) {
                            eprintln!("sshkitd: reload failed: {}", error);
                            last_reload_error = Some(error);
                        }
                    }
                }
            }
        }
    }

    eprintln!("sshkitd: stopping");
    Ok(())
}

fn reload(config_path: &str) -> Result<State, String> {
    let config = Config::load(Path::new(config_path))?;
    Ok(State { config })
}

fn current_watch(config_path: &Path, config: &Config) -> Watch {
    Watch {
        config: mtime(config_path),
        routes: mtime(&config.routes_file),
    }
}

fn mtime(path: &Path) -> Option<SystemTime> {
    fs::metadata(path).and_then(|meta| meta.modified()).ok()
}

fn handle_client(stream: TcpStream, peer: SocketAddr, state: State) {
    stream.set_nodelay(true).ok();
    stream.set_read_timeout(Some(Duration::from_secs(20))).ok();
    stream.set_write_timeout(Some(Duration::from_secs(60))).ok();
    let mut conn = Conn::new(stream);
    let head = match conn.read_head(http::MAX_HEAD) {
        Ok(Some(value)) => value,
        Ok(None) => return,
        Err(error) => {
            if state.config.verbose {
                eprintln!("sshkitd: {}: bad request: {}", peer, error);
            }
            return;
        }
    };
    let req = match Request::parse(&head) {
        Ok(value) => value,
        Err(error) => {
            let _ = write_text(&mut conn, 400, &format!("bad request: {}\n", error));
            return;
        }
    };
    if state.config.verbose {
        eprintln!("sshkitd: {} {} {}", peer, req.method, req.target);
    }

    if req.path == "/healthz" {
        let _ = write_text(&mut conn, 200, "ok\n");
        return;
    }

    if req.path == "/api" || req.path.starts_with("/api/") {
        handle_api(conn, req, state, peer);
        return;
    }

    if req.path == "/" || req.path == "/index.html" {
        if !http::basic_auth_ok(&req, &state.config.auth_user, &state.config.auth_pass) {
            let _ = write_unauthorized(&mut conn);
            return;
        }
        if req.method != "GET" && req.method != "HEAD" {
            let _ = write_text(&mut conn, 405, "method not allowed\n");
            return;
        }
        let body = portal::render(&state.config);
        let response = http::response(
            200,
            "OK",
            "text/html; charset=utf-8",
            body.as_bytes(),
            &[],
        );
        let payload = if req.method == "HEAD" {
            head_only(&response)
        } else {
            &response[..]
        };
        let _ = conn.write_all(payload);
        let _ = conn.flush();
        return;
    }

    if let Some((route, upstream_path)) = state.config.match_route(&req.path) {
        if !http::basic_auth_ok(&req, &state.config.auth_user, &state.config.auth_pass) {
            let _ = write_unauthorized(&mut conn);
            return;
        }
        if req.is_websocket() && !route.ws {
            let _ = write_text(&mut conn, 426, "this route does not allow websockets\n");
            return;
        }
        if req.method == "CONNECT" {
            let _ = write_text(&mut conn, 405, "CONNECT is not supported\n");
            return;
        }
        let route = route.clone();
        let upstream = match proxy::connect(&route) {
            Ok(value) => value,
            Err(error) => {
                let _ = write_text(
                    &mut conn,
                    502,
                    &format!("bad gateway: 127.0.0.1:{} ({})\n", route.port, error),
                );
                return;
            }
        };
        let proto = if state.config.base_url().starts_with("https://") {
            "https"
        } else {
            "http"
        };
        let ip = peer.ip().to_string();
        if let Err(error) =
            proxy::proxy(conn, &req, &route, &upstream_path, upstream, &ip, proto, false)
        {
            if state.config.verbose {
                eprintln!("sshkitd: proxy {}: {}", route.name, error);
            }
        }
        return;
    }

    if let Some(target) = state.config.redirect_path(&req.path) {
        if !http::basic_auth_ok(&req, &state.config.auth_user, &state.config.auth_pass) {
            let _ = write_unauthorized(&mut conn);
            return;
        }
        let location = req.target_with_query(&target);
        let body = format!("moved to {}\n", location);
        let response = http::response(
            301,
            http::reason(301),
            "text/plain; charset=utf-8",
            body.as_bytes(),
            &[("Location", &location)],
        );
        let _ = conn.write_all(&response);
        let _ = conn.flush();
        return;
    }

    let _ = write_text(&mut conn, 404, "not found\n");
}

fn handle_api(mut conn: Conn, req: Request, state: State, peer: SocketAddr) {
    if req.method == "CONNECT" {
        let _ = write_text(&mut conn, 405, "CONNECT is not supported\n");
        return;
    }
    if req.is_websocket() {
        let _ = write_text(&mut conn, 426, "the API does not accept websockets\n");
        return;
    }
    let route = Route {
        name: "api".to_string(),
        port: state.config.api_port,
        path: "/api/".to_string(),
        ws: false,
        strip: false,
    };
    let upstream = match proxy::connect(&route) {
        Ok(value) => value,
        Err(error) => {
            let _ = write_text(
                &mut conn,
                502,
                &format!("control API unavailable: 127.0.0.1:{} ({})\n", route.port, error),
            );
            return;
        }
    };
    let proto = if state.config.base_url().starts_with("https://") {
        "https"
    } else {
        "http"
    };
    let ip = peer.ip().to_string();
    if let Err(error) = proxy::proxy(conn, &req, &route, &req.path, upstream, &ip, proto, true) {
        if state.config.verbose {
            eprintln!("sshkitd: proxy api: {}", error);
        }
    }
}

fn write_text(conn: &mut Conn, code: u16, text: &str) -> std::io::Result<()> {
    let response = http::text_response(code, http::reason(code), text);
    conn.write_all(&response)?;
    conn.flush()
}

fn write_unauthorized(conn: &mut Conn) -> std::io::Result<()> {
    let response = http::response(
        401,
        http::reason(401),
        "text/plain; charset=utf-8",
        b"authentication required\n",
        &[("WWW-Authenticate", "Basic realm=\"sshkit\", charset=\"UTF-8\"")],
    );
    conn.write_all(&response)?;
    conn.flush()
}

fn head_only(response: &[u8]) -> &[u8] {
    match http::find_subslice(response, b"\r\n\r\n") {
        Some(pos) => &response[..pos + 4],
        None => response,
    }
}
