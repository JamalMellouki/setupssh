// Root HTTP control API. Bearer-only authentication, plain-text responses.
// Runs as root on 127.0.0.1 and is reached through the public router.

use crate::config::{atomic_write, Config};
use crate::crypto::{ct_eq, random_hex};
use crate::http::{self, Conn, Request};
use crate::nodes;
use std::collections::HashMap;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::net::{SocketAddr, TcpListener};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const MAX_UPLOAD: u64 = 1024 * 1024 * 1024;
const MAX_FORM: usize = 1024 * 1024;
const MAX_TIMEOUT: u64 = 600;
const DEFAULT_TIMEOUT: u64 = 60;
const LOG_RETENTION: u64 = 24 * 3600;

#[derive(Clone)]
struct Api {
    key: Arc<Vec<u8>>,
    config: Config,
    data_dir: PathBuf,
    audit: Arc<Audit>,
    secrets: Arc<Vec<String>>,
    nodes_file: PathBuf,
    join_token: Arc<Option<Vec<u8>>>,
}

struct Audit {
    path: PathBuf,
    inner: Mutex<Instant>,
}

impl Audit {
    fn new(path: PathBuf) -> Result<Audit, String> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)
                .map_err(|error| format!("cannot create {}: {}", parent.display(), error))?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = fs::set_permissions(parent, fs::Permissions::from_mode(0o700));
            }
        }
        let file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .map_err(|error| format!("cannot open {}: {}", path.display(), error))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = file.set_permissions(fs::Permissions::from_mode(0o600));
        }
        drop(file);
        let audit = Audit {
            path,
            inner: Mutex::new(Instant::now() - Duration::from_secs(LOG_RETENTION)),
        };
        audit.prune();
        Ok(audit)
    }

    fn record(&self, peer: &str, method: &str, path: &str, status: u16, exit: i32, millis: u128, command: Option<&str>) {
        let mut last = match self.inner.lock() {
            Ok(value) => value,
            Err(poisoned) => poisoned.into_inner(),
        };
        let now = epoch();
        let line = format!(
            "{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\n",
            now,
            peer,
            method,
            path,
            status,
            exit,
            millis,
            command.map(escape_field).unwrap_or_default()
        );
        if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(&self.path) {
            let _ = file.write_all(line.as_bytes());
            let _ = file.flush();
        }
        if last.elapsed() >= Duration::from_secs(3600) {
            self.prune();
            *last = Instant::now();
        }
    }

    fn prune(&self) {
        let text = match fs::read_to_string(&self.path) {
            Ok(value) => value,
            Err(_) => return,
        };
        let cutoff = epoch().saturating_sub(LOG_RETENTION);
        let mut kept = String::with_capacity(text.len());
        for line in text.lines() {
            let stamp = line
                .split('\t')
                .next()
                .and_then(|value| value.parse::<u64>().ok())
                .unwrap_or(0);
            if stamp >= cutoff {
                kept.push_str(line);
                kept.push('\n');
            }
        }
        let _ = atomic_write(&self.path, kept.as_bytes(), 0o600);
    }
}

fn epoch() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|value| value.as_secs())
        .unwrap_or(0)
}

fn escape_field(value: &str) -> String {
    value
        .replace('\\', "\\\\")
        .replace('\t', "\\t")
        .replace('\n', "\\n")
        .replace('\r', "\\r")
}

fn read_key(path: &Path) -> Result<Vec<u8>, String> {
    let text = fs::read_to_string(path)
        .map_err(|error| format!("cannot read API key {}: {}", path.display(), error))?;
    let key = text.trim().as_bytes().to_vec();
    if key.len() != 256 {
        return Err(format!(
            "API key in {} must be exactly 256 characters (found {})",
            path.display(),
            key.len()
        ));
    }
    if !key.iter().all(|byte| byte.is_ascii_graphic()) {
        return Err(format!("API key in {} has invalid characters", path.display()));
    }
    Ok(key)
}

pub fn serve(
    config_path: &str,
    bind: &str,
    key_file: &Path,
    data_dir: &Path,
    log_file: &Path,
) -> Result<(), String> {
    let config = Config::load(Path::new(config_path))?;
    let key = read_key(key_file)?;
    let temp_dir = data_dir.join("tmp");
    fs::create_dir_all(&temp_dir)
        .map_err(|error| format!("cannot create {}: {}", temp_dir.display(), error))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(data_dir, fs::Permissions::from_mode(0o700));
        let _ = fs::set_permissions(&temp_dir, fs::Permissions::from_mode(0o700));
    }
    let audit = Audit::new(log_file.to_path_buf())?;
    let base_dir = Path::new(config_path)
        .parent()
        .unwrap_or_else(|| Path::new("/etc/sshkit"))
        .to_path_buf();
    let nodes_file = std::env::var_os("SSHKIT_NODES_FILE")
        .map(PathBuf::from)
        .unwrap_or_else(|| base_dir.join("nodes.conf"));
    let join_file = std::env::var_os("SSHKIT_JOIN_TOKEN_FILE")
        .map(PathBuf::from)
        .unwrap_or_else(|| base_dir.join("join.token"));
    let join_token = fs::read_to_string(&join_file)
        .ok()
        .map(|value| value.trim().to_string())
        .filter(|value| nodes::valid_token(value))
        .map(|value| value.into_bytes());
    let mut secrets = vec![
        String::from_utf8_lossy(&key).to_string(),
        config.auth_pass.clone(),
    ];
    if let Some(value) = &join_token {
        secrets.push(String::from_utf8_lossy(value).to_string());
    }
    if let Ok(registered) = nodes::load(&nodes_file) {
        for node in registered {
            secrets.push(node.key);
        }
    }
    secrets.retain(|value| !value.is_empty());
    let api = Arc::new(Api {
        key: Arc::new(key),
        config,
        data_dir: data_dir.to_path_buf(),
        audit: Arc::new(audit),
        secrets: Arc::new(secrets),
        nodes_file,
        join_token: Arc::new(join_token),
    });
    let listener = TcpListener::bind(bind)
        .map_err(|error| format!("cannot listen on {}: {}", bind, error))?;
    println!(
        "sshkit-api {} listening on {} (key {} characters)",
        crate::VERSION,
        bind,
        api.key.len()
    );
    for incoming in listener.incoming() {
        match incoming {
            Ok(stream) => {
                let api = api.clone();
                thread::spawn(move || handle(stream, api));
            }
            Err(error) => {
                eprintln!("sshkit-api: accept error: {}", error);
                thread::sleep(Duration::from_millis(250));
            }
        }
    }
    Ok(())
}

fn handle(stream: std::net::TcpStream, api: Arc<Api>) {
    let peer = stream
        .peer_addr()
        .map(|addr: SocketAddr| addr.ip().to_string())
        .unwrap_or_default();
    stream.set_read_timeout(Some(Duration::from_secs(3600))).ok();
    stream.set_write_timeout(Some(Duration::from_secs(3600))).ok();
    stream.set_nodelay(true).ok();
    let mut conn = Conn::new(stream);
    let head = match conn.read_head(http::MAX_HEAD) {
        Ok(Some(value)) => value,
        _ => return,
    };
    let req = match Request::parse(&head) {
        Ok(value) => value,
        Err(error) => {
            let _ = send_text(&mut conn, 400, &format!("bad request: {}\n", error));
            return;
        }
    };
    let started = Instant::now();
    let authorized = req
        .bearer_token()
        .map(|value| ct_eq(value.as_bytes(), &api.key))
        .unwrap_or(false);
    let join_authorized = req.path == "/api/join"
        && api
            .join_token
            .as_ref()
            .as_ref()
            .map(|token| {
                req.header("x-join-token")
                    .map(|value| nodes::check_join_token(value, token))
                    .unwrap_or(false)
            })
            .unwrap_or(false);
    let (status, exit, command) = if authorized {
        dispatch(&mut conn, &req, &api)
    } else if req.path == "/api/join" {
        if join_authorized {
            dispatch(&mut conn, &req, &api)
        } else {
            let _ = send_text(
                &mut conn,
                401,
                "unauthorized: X-Join-Token is missing or invalid\n",
            );
            (401, -1, None)
        }
    } else {
        let _ = send_text(&mut conn, 401, "unauthorized: Authorization: Bearer <key>\n");
        (401, -1, None)
    };
    api.audit.record(
        &peer,
        &req.method,
        &req.path,
        status,
        exit,
        started.elapsed().as_millis(),
        command.as_deref(),
    );
}

fn send_text(conn: &mut Conn, status: u16, text: &str) -> io::Result<()> {
    let response = http::text_response(status, http::reason(status), text);
    conn.write_all(&response)?;
    conn.flush()
}

fn dispatch(conn: &mut Conn, req: &Request, api: &Api) -> (u16, i32, Option<String>) {
    match req.path.as_str() {
        "/api/help" => {
            if req.method != "GET" {
                return method_not_allowed(conn, "GET");
            }
            let body = help_text(api.config.base_url());
            let _ = send_text(conn, 200, &body);
            (200, 0, None)
        }
        "/api/status" => {
            if req.method != "GET" {
                return method_not_allowed(conn, "GET");
            }
            handle_status(conn)
        }
        "/api/nodes" => {
            if req.method != "GET" {
                return method_not_allowed(conn, "GET");
            }
            handle_nodes(conn, api)
        }
        "/api/join" => {
            if req.method != "POST" {
                return method_not_allowed(conn, "POST");
            }
            handle_join(conn, req, api)
        }
        "/api/node" => {
            if req.method != "POST" {
                return method_not_allowed(conn, "POST");
            }
            handle_node_exec(conn, req, api)
        }
        "/api/exec" => {
            if req.method != "POST" {
                return method_not_allowed(conn, "POST");
            }
            handle_exec(conn, req, api)
        }
        "/api/services" => {
            if req.method != "GET" {
                return method_not_allowed(conn, "GET");
            }
            handle_services_list(conn)
        }
        "/api/service" => {
            if req.method != "POST" {
                return method_not_allowed(conn, "POST");
            }
            handle_service(conn, req)
        }
        "/api/logs" => {
            if req.method != "GET" {
                return method_not_allowed(conn, "GET");
            }
            handle_logs(conn, req, api)
        }
        "/api/files" => {
            if req.method != "GET" {
                return method_not_allowed(conn, "GET");
            }
            handle_files(conn, req)
        }
        "/api/download" => {
            if req.method != "GET" {
                return method_not_allowed(conn, "GET");
            }
            handle_download(conn, req)
        }
        "/api/upload" => {
            if req.method != "POST" {
                return method_not_allowed(conn, "POST");
            }
            handle_upload(conn, req, api)
        }
        "/api/processes" => {
            if req.method != "GET" {
                return method_not_allowed(conn, "GET");
            }
            handle_processes(conn)
        }
        "/api/kill" => {
            if req.method != "POST" {
                return method_not_allowed(conn, "POST");
            }
            handle_kill(conn, req)
        }
        "/api/docker" => match req.method.as_str() {
            "GET" => handle_docker_list(conn),
            "POST" => handle_docker(conn, req),
            _ => method_not_allowed(conn, "GET, POST"),
        },
        _ => {
            let _ = send_text(conn, 404, "not found\n");
            (404, -1, None)
        }
    }
}

fn method_not_allowed(conn: &mut Conn, allowed: &str) -> (u16, i32, Option<String>) {
    let body = format!("method not allowed; use {}\n", allowed);
    let response = http::response(
        405,
        http::reason(405),
        "text/plain; charset=utf-8",
        body.as_bytes(),
        &[("Allow", allowed)],
    );
    let _ = conn.write_all(&response);
    let _ = conn.flush();
    (405, -1, None)
}

fn confirmed(req: &Request) -> bool {
    req.header("confirm")
        .map(|value| value.eq_ignore_ascii_case("yes"))
        .unwrap_or(false)
}

fn handle_exec(conn: &mut Conn, req: &Request, api: &Api) -> (u16, i32, Option<String>) {
    let form = match body_form(conn, req) {
        Ok(value) => value,
        Err((status, message)) => {
            let _ = send_text(conn, status, &format!("{}\n", message));
            return (status, -1, None);
        }
    };
    let command = form.get("cmd").cloned().unwrap_or_default();
    if command.trim().is_empty() {
        let _ = send_text(conn, 400, "missing cmd\n");
        return (400, -1, None);
    }
    let timeout = match form.get("timeout") {
        Some(value) => match value.parse::<u64>() {
            Ok(number) if number >= 1 && number <= MAX_TIMEOUT => number,
            _ => {
                let _ = send_text(conn, 400, "timeout must be 1..600 seconds\n");
                return (400, -1, Some(command));
            }
        },
        None => DEFAULT_TIMEOUT,
    };
    match execute_to_file(&command, timeout, &api.data_dir) {
        Ok((path, code)) => {
            let _ = stream_file_and_remove(conn, &path, "text/plain; charset=utf-8", None);
            (200, code, Some(command))
        }
        Err(error) => {
            let _ = send_text(conn, 500, &format!("exec failed: {}\n", error));
            (500, -1, Some(command))
        }
    }
}

fn execute_to_file(command: &str, timeout: u64, data_dir: &Path) -> Result<(PathBuf, i32), String> {
    let path = data_dir
        .join("tmp")
        .join(format!("exec-{}.out", random_hex(10)));
    let file = OpenOptions::new()
        .create_new(true)
        .read(true)
        .write(true)
        .open(&path)
        .map_err(|error| format!("cannot create {}: {}", path.display(), error))?;
    let errors = file
        .try_clone()
        .map_err(|error| format!("cannot clone output file: {}", error))?;
    let seconds = timeout.to_string();
    let mut child = Command::new("timeout")
        .args(["-k", "5", &seconds, "bash", "-lc", command])
        .stdin(Stdio::null())
        .stdout(Stdio::from(file))
        .stderr(Stdio::from(errors))
        .spawn()
        .map_err(|error| {
            let _ = fs::remove_file(&path);
            format!("cannot start timeout: {}", error)
        })?;
    let status = child.wait().map_err(|error| {
        let _ = fs::remove_file(&path);
        format!("cannot wait for command: {}", error)
    })?;
    let code = status.code().unwrap_or(-1);
    let note = if code == 124 || code == 137 {
        format!(" (timeout after {}s)", timeout)
    } else {
        String::new()
    };
    let mut writer = OpenOptions::new()
        .append(true)
        .open(&path)
        .map_err(|error| format!("cannot append to {}: {}", path.display(), error))?;
    writeln!(writer, "\n[exit code: {}]{}", code, note)
        .map_err(|error| format!("cannot write output: {}", error))?;
    let _ = writer.flush();
    Ok((path, code))
}

fn stream_file_and_remove(
    conn: &mut Conn,
    path: &Path,
    content_type: &str,
    download_name: Option<&str>,
) -> io::Result<()> {
    let result = (|| {
        let file = File::open(path)?;
        let length = file.metadata()?.len();
        stream_open_file(conn, file, length, content_type, download_name)
    })();
    let _ = fs::remove_file(path);
    result
}

fn stream_open_file(
    conn: &mut Conn,
    mut file: File,
    length: u64,
    content_type: &str,
    download_name: Option<&str>,
) -> io::Result<()> {
    let mut head = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: {}\r\nContent-Length: {}\r\nConnection: close\r\nX-Content-Type-Options: nosniff\r\nCache-Control: no-store\r\n",
        content_type, length
    );
    if let Some(name) = download_name {
        let safe = name.replace('"', "_").replace('\r', "_").replace('\n', "_");
        head.push_str(&format!(
            "Content-Disposition: attachment; filename=\"{}\"\r\n",
            safe
        ));
    }
    head.push_str("\r\n");
    conn.write_all(head.as_bytes())?;
    io::copy(&mut file, &mut conn.stream)?;
    conn.flush()
}

fn handle_status(conn: &mut Conn) -> (u16, i32, Option<String>) {
    let script = "echo \"host: $(hostname)\"; \
echo \"date: $(date -Is)\"; \
echo \"kernel: $(uname -srmo)\"; \
echo \"uptime: $(uptime -p 2>/dev/null || uptime)\"; \
echo \"load: $(cat /proc/loadavg)\"; \
echo; echo '[memory]'; free -h 2>/dev/null || true; \
echo; echo '[disk]'; df -h / 2>/dev/null || true; \
echo; echo '[systemd]'; systemctl is-system-running 2>&1 || true";
    let (output, code) = capture_shell(script, 15);
    let status = if code == 0 { 200 } else { 500 };
    let _ = send_text(conn, status, &output);
    (status, code, Some("status".to_string()))
}

fn handle_nodes(conn: &mut Conn, api: &Api) -> (u16, i32, Option<String>) {
    let nodes = match nodes::load(&api.nodes_file) {
        Ok(value) => value,
        Err(error) => {
            let _ = send_text(conn, 500, &format!("cannot read nodes: {}\n", error));
            return (500, -1, None);
        }
    };
    let mut body = String::from("NAME\tURL\tADDED\n");
    for node in &nodes {
        body.push_str(&format!("{}\t{}\t{}\n", node.name, node.url, node.added));
    }
    body.push_str(&format!("[total: {}]\n", nodes.len()));
    let _ = send_text(conn, 200, &body);
    (200, 0, Some("nodes".to_string()))
}

fn handle_node_exec(
    conn: &mut Conn,
    req: &Request,
    api: &Api,
) -> (u16, i32, Option<String>) {
    let form = match body_form(conn, req) {
        Ok(value) => value,
        Err((status, message)) => {
            let _ = send_text(conn, status, &format!("{}\n", message));
            return (status, -1, None);
        }
    };
    let name = form.get("name").cloned().unwrap_or_default();
    let command = form.get("cmd").cloned().unwrap_or_default();
    if let Err(error) = crate::config::validate_name(&name) {
        let _ = send_text(conn, 400, &format!("invalid name: {}\n", error));
        return (400, -1, None);
    }
    if command.trim().is_empty() {
        let _ = send_text(conn, 400, "missing cmd\n");
        return (400, -1, Some(format!("node exec {}", name)));
    }
    let timeout = match form.get("timeout") {
        Some(value) => match value.parse::<u64>() {
            Ok(number) if number >= 1 && number <= MAX_TIMEOUT => number,
            _ => {
                let _ = send_text(conn, 400, "timeout must be 1..600 seconds\n");
                return (400, -1, Some(format!("node exec {}", name)));
            }
        },
        None => DEFAULT_TIMEOUT,
    };
    match nodes::exec_capture(&api.nodes_file, &name, &command, timeout, confirmed(req)) {
        Ok(body) => {
            let _ = send_text(conn, 200, &body);
            (200, 0, Some(format!("node exec {}", name)))
        }
        Err(error) => {
            let _ = send_text(conn, 502, &format!("node exec failed: {}\n", error));
            (502, -1, Some(format!("node exec {}", name)))
        }
    }
}

fn handle_join(conn: &mut Conn, req: &Request, api: &Api) -> (u16, i32, Option<String>) {
    let form = match body_form(conn, req) {
        Ok(value) => value,
        Err((status, message)) => {
            let _ = send_text(conn, status, &format!("{}\n", message));
            return (status, -1, None);
        }
    };
    let name = form.get("name").cloned().unwrap_or_default();
    let url = form.get("url").cloned().unwrap_or_default();
    let key = form.get("key").cloned().unwrap_or_default();
    let force = form
        .get("force")
        .map(|value| matches!(value.as_str(), "1" | "yes" | "true"))
        .unwrap_or(false);
    if let Err(error) = crate::config::validate_name(&name) {
        let _ = send_text(conn, 400, &format!("invalid name: {}\n", error));
        return (400, -1, None);
    }
    let url = match nodes::validate_url(&url) {
        Ok(value) => value,
        Err(error) => {
            let _ = send_text(conn, 400, &format!("invalid url: {}\n", error));
            return (400, -1, None);
        }
    };
    if !nodes::valid_key(&key) {
        let _ = send_text(conn, 400, "invalid key: expected 256 printable characters\n");
        return (400, -1, None);
    }
    if let Err(error) = nodes::verify(&url, &key) {
        let _ = send_text(
            conn,
            502,
            &format!("node did not answer its control API: {}\n", error),
        );
        return (502, -1, Some(format!("join {}", name)));
    }
    match nodes::add(&api.nodes_file, &name, &url, &key, force) {
        Ok(node) => {
            let body = format!(
                "joined {}\nurl: {}\nmain will now use this node's API key.\n",
                node.name, node.url
            );
            let _ = send_text(conn, 200, &body);
            (200, 0, Some(format!("join {}", node.name)))
        }
        Err(error) => {
            let _ = send_text(conn, 409, &format!("join failed: {}\n", error));
            (409, -1, Some(format!("join {}", name)))
        }
    }
}

fn capture_shell(script: &str, timeout: u64) -> (String, i32) {
    let seconds = timeout.to_string();
    run_program(
        "timeout",
        &["-k", "5", &seconds, "bash", "-lc", script],
    )
}

fn handle_services_list(conn: &mut Conn) -> (u16, i32, Option<String>) {
    let (output, code) = run_program(
        "systemctl",
        &[
            "list-units",
            "--type=service",
            "--all",
            "--no-pager",
            "--no-legend",
            "--plain",
        ],
    );
    let status = if code == 0 { 200 } else { 500 };
    let body = format!("{}\n[exit code: {}]\n", output.trim_end(), code);
    let _ = send_text(conn, status, &body);
    (status, code, Some("services".to_string()))
}

fn handle_service(conn: &mut Conn, req: &Request) -> (u16, i32, Option<String>) {
    let form = match body_form(conn, req) {
        Ok(value) => value,
        Err((status, message)) => {
            let _ = send_text(conn, status, &format!("{}\n", message));
            return (status, -1, None);
        }
    };
    let unit = form.get("unit").cloned().unwrap_or_default();
    let action = form
        .get("action")
        .cloned()
        .unwrap_or_default()
        .to_ascii_lowercase();
    if !valid_unit(&unit) {
        let _ = send_text(conn, 400, "invalid unit\n");
        return (400, -1, None);
    }
    if !valid_action(&action) {
        let _ = send_text(conn, 400, "invalid action\n");
        return (400, -1, None);
    }
    if matches!(
        action.as_str(),
        "stop" | "disable" | "mask" | "kill" | "isolate" | "poweroff" | "reboot"
    ) && !confirmed(req)
    {
        let _ = send_text(conn, 409, "confirmation required: Confirm: yes\n");
        return (409, -1, Some(format!("systemctl {} {}", action, unit)));
    }
    let (output, code) = run_program("systemctl", &[&action, &unit]);
    let status = if code == 0 { 200 } else { 500 };
    let body = format!("{}\n[exit code: {}]\n", output.trim_end(), code);
    let _ = send_text(conn, status, &body);
    (status, code, Some(format!("systemctl {} {}", action, unit)))
}

fn valid_unit(unit: &str) -> bool {
    !unit.is_empty()
        && unit.len() <= 256
        && unit
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.@:\\".contains(&b))
}

fn valid_action(action: &str) -> bool {
    !action.is_empty()
        && action.len() <= 64
        && action
            .bytes()
            .next()
            .map(|b| b.is_ascii_lowercase())
            .unwrap_or(false)
        && action
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
}

fn run_program(program: &str, args: &[&str]) -> (String, i32) {
    match Command::new(program).args(args).output() {
        Ok(output) => {
            let mut text = String::from_utf8_lossy(&output.stdout).to_string();
            let errors = String::from_utf8_lossy(&output.stderr).to_string();
            if !errors.is_empty() {
                if !text.is_empty() && !text.ends_with('\n') {
                    text.push('\n');
                }
                text.push_str(&errors);
            }
            (text, output.status.code().unwrap_or(-1))
        }
        Err(error) => (format!("cannot run {}: {}\n", program, error), -1),
    }
}

fn handle_logs(conn: &mut Conn, req: &Request, api: &Api) -> (u16, i32, Option<String>) {
    let query = query_map(req);
    let lines = query
        .get("lines")
        .and_then(|value| value.parse::<u32>().ok())
        .unwrap_or(200)
        .clamp(1, 5000);
    let unit = query.get("unit").cloned().unwrap_or_default();
    if !unit.is_empty() && !valid_unit(&unit) {
        let _ = send_text(conn, 400, "invalid unit\n");
        return (400, -1, None);
    }
    let count = lines.to_string();
    let mut args = vec!["--no-pager", "-o", "short-iso", "-n", count.as_str()];
    if !unit.is_empty() {
        args.push("-u");
        args.push(&unit);
    }
    let (output, code) = run_program("journalctl", &args);
    let body = redact(&output, &api.secrets);
    let status = if code == 0 { 200 } else { 500 };
    let _ = send_text(conn, status, &body);
    let command = if unit.is_empty() {
        "journalctl".to_string()
    } else {
        format!("journalctl -u {}", unit)
    };
    (status, code, Some(command))
}

fn handle_files(conn: &mut Conn, req: &Request) -> (u16, i32, Option<String>) {
    let query = query_map(req);
    let path = query
        .get("path")
        .cloned()
        .unwrap_or_else(|| "/".to_string());
    let meta = match fs::metadata(&path) {
        Ok(value) => value,
        Err(error) => {
            let _ = send_text(conn, 404, &format!("cannot stat {}: {}\n", path, error));
            return (404, -1, None);
        }
    };
    if meta.is_dir() {
        let mut entries: Vec<(String, fs::Metadata, bool)> = Vec::new();
        match fs::read_dir(&path) {
            Ok(reader) => {
                for entry in reader.flatten() {
                    let name = entry.file_name().to_string_lossy().to_string();
                    let is_link = entry.file_type().map(|kind| kind.is_symlink()).unwrap_or(false);
                    match entry.metadata() {
                        Ok(info) => entries.push((name, info, is_link)),
                        Err(_) => continue,
                    }
                }
            }
            Err(error) => {
                let _ = send_text(conn, 500, &format!("cannot list {}: {}\n", path, error));
                return (500, -1, None);
            }
        }
        entries.sort_by(|a, b| a.0.cmp(&b.0));
        let mut body = String::from("TYPE MODE          SIZE MTIME         NAME\n");
        for (name, info, is_link) in entries {
            body.push_str(&format!(
                "{:<4} {:04o} {:>12} {:>12} {}\n",
                kind_of(&info, is_link),
                mode_of(&info),
                info.len(),
                mtime_of(&info),
                name
            ));
        }
        let _ = send_text(conn, 200, &body);
        (200, 0, Some(format!("files {}", path)))
    } else {
        let body = format!(
            "TYPE MODE          SIZE MTIME         NAME\n{:<4} {:04o} {:>12} {:>12} {}\n",
            kind_of(&meta, false),
            mode_of(&meta),
            meta.len(),
            mtime_of(&meta),
            path
        );
        let _ = send_text(conn, 200, &body);
        (200, 0, Some(format!("files {}", path)))
    }
}

fn handle_download(conn: &mut Conn, req: &Request) -> (u16, i32, Option<String>) {
    let query = query_map(req);
    let path = match query.get("path") {
        Some(value) if !value.is_empty() => value.clone(),
        _ => {
            let _ = send_text(conn, 400, "missing path\n");
            return (400, -1, None);
        }
    };
    let meta = match fs::metadata(&path) {
        Ok(value) => value,
        Err(error) => {
            let _ = send_text(conn, 404, &format!("cannot stat {}: {}\n", path, error));
            return (404, -1, None);
        }
    };
    if meta.is_dir() {
        let _ = send_text(conn, 400, "path is a directory\n");
        return (400, -1, None);
    }
    if meta.len() > MAX_UPLOAD {
        let _ = send_text(conn, 413, "file is larger than 1 GiB\n");
        return (413, -1, None);
    }
    let file = match File::open(&path) {
        Ok(value) => value,
        Err(error) => {
            let _ = send_text(conn, 404, &format!("cannot open {}: {}\n", path, error));
            return (404, -1, None);
        }
    };
    let name = Path::new(&path)
        .file_name()
        .map(|value| value.to_string_lossy().to_string())
        .unwrap_or_else(|| "download".to_string());
    match stream_open_file(
        conn,
        file,
        meta.len(),
        "application/octet-stream",
        Some(&name),
    ) {
        Ok(()) => (200, 0, Some(format!("download {}", path))),
        Err(error) => {
            let _ = send_text(conn, 500, &format!("download failed: {}\n", error));
            (500, -1, Some(format!("download {}", path)))
        }
    }
}

fn handle_upload(conn: &mut Conn, req: &Request, api: &Api) -> (u16, i32, Option<String>) {
    let query = query_map(req);
    let path = match query.get("path") {
        Some(value) if !value.is_empty() => value.clone(),
        _ => {
            let _ = send_text(conn, 400, "missing path\n");
            return (400, -1, None);
        }
    };
    let dest = PathBuf::from(&path);
    if !dest.is_absolute() {
        let _ = send_text(conn, 400, "path must be absolute\n");
        return (400, -1, None);
    }
    if dest.is_dir() {
        let _ = send_text(conn, 400, "path is a directory\n");
        return (400, -1, None);
    }
    let overwrite = matches!(
        query.get("overwrite").map(|value| value.as_str()),
        Some("1") | Some("yes") | Some("true")
    );
    let length = match content_length(req) {
        Ok(value) => value,
        Err(error) => {
            let _ = send_text(conn, 411, &format!("{}\n", error));
            return (411, -1, None);
        }
    };
    if length > MAX_UPLOAD {
        let _ = send_text(conn, 413, "upload is larger than 1 GiB\n");
        return (413, -1, Some(format!("upload {}", path)));
    }
    let existing = fs::metadata(&dest).ok();
    if existing.is_some() && !overwrite {
        let _ = send_text(conn, 409, "file exists; pass overwrite=1 to replace it\n");
        return (409, -1, Some(format!("upload {}", path)));
    }
    if req
        .header("expect")
        .map(|value| value.eq_ignore_ascii_case("100-continue"))
        .unwrap_or(false)
    {
        if conn.write_all(b"HTTP/1.1 100 Continue\r\n\r\n").is_err() || conn.flush().is_err() {
            return (499, -1, Some(format!("upload {}", path)));
        }
    }
    let parent = match dest.parent() {
        Some(value) => value,
        None => {
            let _ = send_text(conn, 400, "path has no parent directory\n");
            return (400, -1, None);
        }
    };
    let name = dest
        .file_name()
        .map(|value| value.to_string_lossy().to_string())
        .unwrap_or_else(|| "upload".to_string());
    let temp = parent.join(format!(".{}.part.{}", name, random_hex(8)));
    let mut file = match OpenOptions::new().create_new(true).write(true).open(&temp) {
        Ok(value) => value,
        Err(error) => {
            let _ = send_text(conn, 500, &format!("cannot create {}: {}\n", temp.display(), error));
            return (500, -1, Some(format!("upload {}", path)));
        }
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = existing
            .as_ref()
            .map(|info| info.permissions().mode() & 0o7777)
            .unwrap_or(0o644);
        let _ = file.set_permissions(fs::Permissions::from_mode(mode));
    }
    if let Err(error) = copy_body(conn, &mut file, length) {
        drop(file);
        let _ = fs::remove_file(&temp);
        let _ = send_text(conn, 400, &format!("upload interrupted: {}\n", error));
        return (400, -1, Some(format!("upload {}", path)));
    }
    if let Err(error) = file.sync_all() {
        drop(file);
        let _ = fs::remove_file(&temp);
        let _ = send_text(conn, 500, &format!("cannot sync upload: {}\n", error));
        return (500, -1, Some(format!("upload {}", path)));
    }
    drop(file);
    if dest.exists() && !overwrite {
        let _ = fs::remove_file(&temp);
        let _ = send_text(conn, 409, "file appeared while uploading; not overwritten\n");
        return (409, -1, Some(format!("upload {}", path)));
    }
    if let Err(error) = fs::rename(&temp, &dest) {
        let _ = fs::remove_file(&temp);
        let _ = send_text(conn, 500, &format!("cannot install upload: {}\n", error));
        return (500, -1, Some(format!("upload {}", path)));
    }
    let _ = api;
    let body = format!("uploaded {} bytes to {}\n", length, dest.display());
    let _ = send_text(conn, 200, &body);
    (200, 0, Some(format!("upload {}", path)))
}

fn copy_body(conn: &mut Conn, file: &mut File, length: u64) -> io::Result<()> {
    let mut remaining = length;
    if !conn.buf.is_empty() {
        let take = std::cmp::min(conn.buf.len() as u64, remaining) as usize;
        file.write_all(&conn.buf[..take])?;
        conn.buf.drain(..take);
        remaining -= take as u64;
    }
    let mut buffer = [0u8; 64 * 1024];
    while remaining > 0 {
        let read = conn.stream.read(&mut buffer)?;
        if read == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "client closed before sending the full body",
            ));
        }
        let take = std::cmp::min(read as u64, remaining) as usize;
        file.write_all(&buffer[..take])?;
        remaining -= take as u64;
    }
    file.flush()
}

fn kind_of(meta: &fs::Metadata, is_link: bool) -> char {
    if is_link {
        'l'
    } else if meta.is_dir() {
        'd'
    } else if meta.is_file() {
        'f'
    } else {
        '?'
    }
}

#[cfg(unix)]
fn mode_of(meta: &fs::Metadata) -> u32 {
    use std::os::unix::fs::PermissionsExt;
    meta.permissions().mode() & 0o7777
}

#[cfg(not(unix))]
fn mode_of(_meta: &fs::Metadata) -> u32 {
    0
}

fn mtime_of(meta: &fs::Metadata) -> u64 {
    meta.modified()
        .ok()
        .and_then(|value| value.duration_since(UNIX_EPOCH).ok())
        .map(|value| value.as_secs())
        .unwrap_or(0)
}

fn handle_processes(conn: &mut Conn) -> (u16, i32, Option<String>) {
    let (output, code) = run_program(
        "ps",
        &["-eo", "pid,ppid,user,stat,etime,args", "--sort=pid"],
    );
    let status = if code == 0 { 200 } else { 500 };
    let _ = send_text(conn, status, &output);
    (status, code, Some("processes".to_string()))
}

fn handle_kill(conn: &mut Conn, req: &Request) -> (u16, i32, Option<String>) {
    let form = match body_form(conn, req) {
        Ok(value) => value,
        Err((status, message)) => {
            let _ = send_text(conn, status, &format!("{}\n", message));
            return (status, -1, None);
        }
    };
    let pid = match form.get("pid").and_then(|value| value.parse::<u32>().ok()) {
        Some(value) if value > 0 => value,
        _ => {
            let _ = send_text(conn, 400, "invalid pid\n");
            return (400, -1, None);
        }
    };
    let signal = form
        .get("signal")
        .cloned()
        .unwrap_or_else(|| "TERM".to_string())
        .to_ascii_uppercase();
    let allowed = ["TERM", "KILL", "INT", "HUP", "QUIT", "STOP", "CONT"];
    if !allowed.contains(&signal.as_str()) {
        let _ = send_text(conn, 400, "invalid signal\n");
        return (400, -1, None);
    }
    if !confirmed(req) {
        let _ = send_text(conn, 409, "confirmation required: Confirm: yes\n");
        return (409, -1, Some(format!("kill -{} {}", signal, pid)));
    }
    let pid_text = pid.to_string();
    let (output, code) = run_program("kill", &["-s", &signal, &pid_text]);
    let status = if code == 0 { 200 } else { 500 };
    let body = format!("{}\n[exit code: {}]\n", output.trim_end(), code);
    let _ = send_text(conn, status, &body);
    (status, code, Some(format!("kill -{} {}", signal, pid)))
}

fn handle_docker_list(conn: &mut Conn) -> (u16, i32, Option<String>) {
    let (containers, code) = run_program("docker", &["ps", "-a", "--no-trunc"]);
    if code != 0 {
        let status = 500;
        let _ = send_text(conn, status, &containers);
        return (status, code, Some("docker ps".to_string()));
    }
    let (images, _) = run_program("docker", &["images", "--no-trunc"]);
    let body = format!("[containers]\n{}\n[images]\n{}", containers.trim_end(), images);
    let _ = send_text(conn, 200, &body);
    (200, 0, Some("docker ps".to_string()))
}

fn handle_docker(conn: &mut Conn, req: &Request) -> (u16, i32, Option<String>) {
    let form = match body_form(conn, req) {
        Ok(value) => value,
        Err((status, message)) => {
            let _ = send_text(conn, status, &format!("{}\n", message));
            return (status, -1, None);
        }
    };
    let action = form
        .get("action")
        .cloned()
        .unwrap_or_default()
        .to_ascii_lowercase();
    let target = form.get("target").cloned().unwrap_or_default();
    let command = form.get("cmd").cloned().unwrap_or_default();
    if !valid_action(&action) {
        let _ = send_text(conn, 400, "invalid action\n");
        return (400, -1, None);
    }
    if action != "prune" && !valid_target(&target) {
        let _ = send_text(conn, 400, "invalid target\n");
        return (400, -1, None);
    }
    if matches!(action.as_str(), "rm" | "prune") && !confirmed(req) {
        let _ = send_text(conn, 409, "confirmation required: Confirm: yes\n");
        return (409, -1, Some(format!("docker {}", action)));
    }
    let (output, code) = match action.as_str() {
        "start" | "stop" | "restart" | "pause" | "unpause" | "kill" => {
            run_program("docker", &[&action, &target])
        }
        "rm" => run_program("docker", &["rm", "-f", &target]),
        "prune" => run_program("docker", &["system", "prune", "-af"]),
        "logs" => run_program("docker", &["logs", "--tail", "500", &target]),
        "inspect" => run_program("docker", &["inspect", &target]),
        "stats" => run_program("docker", &["stats", "--no-stream", &target]),
        "top" => run_program("docker", &["top", &target]),
        "port" => run_program("docker", &["port", &target]),
        "exec" => {
            if command.trim().is_empty() {
                let _ = send_text(conn, 400, "missing cmd for docker exec\n");
                return (400, -1, None);
            }
            run_program("docker", &["exec", &target, "sh", "-lc", &command])
        }
        _ => {
            let _ = send_text(conn, 400, "invalid action\n");
            return (400, -1, None);
        }
    };
    let status = if code == 0 { 200 } else { 500 };
    let body = format!("{}\n[exit code: {}]\n", output.trim_end(), code);
    let _ = send_text(conn, status, &body);
    (status, code, Some(format!("docker {}", action)))
}

fn valid_target(target: &str) -> bool {
    !target.is_empty()
        && target.len() <= 128
        && target
            .bytes()
            .next()
            .map(|byte| byte.is_ascii_alphanumeric())
            .unwrap_or(false)
        && target
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'.' || byte == b'-')
}

fn help_text(base_url: &str) -> String {
    format!(
        "sshkit control API {}\n\
\n\
Authentication: Authorization: Bearer <256-character key>\n\
Public base:    {}\n\
All requests are plain text. Sensitive values are redacted from logs.\n\
\n\
POST /api/exec          cmd=COMMAND [timeout=1..600]   (default 60s)\n\
GET  /api/status        host, kernel, load, memory, disk\n\
GET  /api/nodes         registered sub-nodes (keys are never returned)\n\
POST /api/join          X-Join-Token: TOKEN name=... url=... key=...\n\
                        (the node installer calls this once)\n\
POST /api/node          name=NAME cmd=COMMAND [timeout=1..600]\n\
                        (runs a command on a registered sub-node)\n\
GET  /api/services      all systemd services\n\
POST /api/service       unit=NAME action=VERB          (any systemctl verb)\n\
GET  /api/logs          [lines=1..5000] [unit=NAME]    (default 200 lines)\n\
GET  /api/files         path=/absolute/path            (directory listing)\n\
GET  /api/download      path=/absolute/file            (max 1 GiB)\n\
POST /api/upload        path=/absolute/file [overwrite=1] (max 1 GiB, raw body)\n\
GET  /api/processes     ps output\n\
POST /api/kill          pid=NUMBER [signal=TERM]        (Confirm: yes required)\n\
GET  /api/docker        containers and images\n\
POST /api/docker        action=start|stop|restart|pause|unpause|kill|rm|logs|\n\
                        inspect|stats|top|port|exec|prune target=NAME [cmd=COMMAND]\n\
GET  /api/help          this text\n\
\n\
Dangerous actions (service stop/disable/mask/kill/isolate/poweroff/reboot,\n\
process kill, docker rm/prune) require:\n\
  Confirm: yes\n\
\n\
Examples:\n\
  curl -sS -H 'Authorization: Bearer $KEY' \\\n\
    --data-urlencode 'cmd=hostname; uptime' {}/api/exec\n\
  curl -sS -H 'Authorization: Bearer $KEY' \\\n\
    --data-urlencode 'cmd=docker ps' {}/api/exec\n\
  curl -sS -H 'Authorization: Bearer $KEY' \\\n\
    --data-binary @backup.tar \\\n\
    '{}/api/upload?path=/tmp/backup.tar&overwrite=1'\n\
\n\
Sub-node control on the main node:\n\
  sshkit node list --check\n\
  sshkit node exec NAME -- docker ps\n\
  sshkit node route NAME add app 18082\n\
  sshkit node docker NAME list\n\
\n\
The key is stored in /etc/sshkit/api.key (mode 600) and is never logged.\n",
        crate::VERSION, base_url, base_url, base_url, base_url
    )
}

fn redact(text: &str, secrets: &[String]) -> String {
    let mut out = String::with_capacity(text.len());
    for line in text.lines() {
        let mut value = line.to_string();
        for secret in secrets {
            if !secret.is_empty() {
                value = value.replace(secret, "[REDACTED]");
            }
        }
        value = redact_line(&value);
        out.push_str(&value);
        out.push('\n');
    }
    if !text.ends_with('\n') && out.ends_with('\n') {
        out.pop();
    }
    out
}

fn redact_line(line: &str) -> String {
    let mut out = line.to_string();
    for key in [
        "password",
        "passwd",
        "token",
        "secret",
        "api_key",
        "apikey",
        "authorization",
    ] {
        if let Some(position) = out.to_ascii_lowercase().find(key) {
            let after = position + key.len();
            if let Some(relative) = out[after..].find(['=', ':']) {
                let mut start = after + relative + 1;
                let (start, end) = {
                    let bytes = out.as_bytes();
                    while start < bytes.len()
                        && matches!(bytes[start], b' ' | b'\t' | b'"' | b'\'')
                    {
                        start += 1;
                    }
                    let mut end = start;
                    while end < bytes.len()
                        && !bytes[end].is_ascii_whitespace()
                        && bytes[end] != b'"'
                        && bytes[end] != b'\''
                        && bytes[end] != b','
                    {
                        end += 1;
                    }
                    (start, end)
                };
                if end > start {
                    out.replace_range(start..end, "[REDACTED]");
                }
            }
        }
    }
    out
}

fn body_form(conn: &mut Conn, req: &Request) -> Result<HashMap<String, String>, (u16, String)> {
    let length = content_length(req).map_err(|error| (411, error))?;
    if length > MAX_FORM as u64 {
        return Err((413, "form body is larger than 1 MiB".to_string()));
    }
    let body = read_body(conn, length as usize)
        .map_err(|error| (400, format!("cannot read body: {}", error)))?;
    Ok(parse_pairs(&String::from_utf8_lossy(&body)))
}

fn content_length(req: &Request) -> Result<u64, String> {
    if let Some(value) = req.header("content-length") {
        return value
            .parse::<u64>()
            .map_err(|_| format!("invalid Content-Length: {}", value));
    }
    if req.header("transfer-encoding").is_some() {
        return Err("Transfer-Encoding is not supported; send Content-Length".to_string());
    }
    Err("Content-Length is required".to_string())
}

fn read_body(conn: &mut Conn, length: usize) -> io::Result<Vec<u8>> {
    let mut body = Vec::with_capacity(std::cmp::min(length, 64 * 1024));
    let mut remaining = length;
    if !conn.buf.is_empty() {
        let take = std::cmp::min(conn.buf.len(), remaining);
        body.extend_from_slice(&conn.buf[..take]);
        conn.buf.drain(..take);
        remaining -= take;
    }
    let mut buffer = [0u8; 16 * 1024];
    while remaining > 0 {
        let read = conn.stream.read(&mut buffer)?;
        if read == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "client closed before sending the full body",
            ));
        }
        let take = std::cmp::min(read, remaining);
        body.extend_from_slice(&buffer[..take]);
        remaining -= take;
    }
    Ok(body)
}

fn query_map(req: &Request) -> HashMap<String, String> {
    req.query
        .as_deref()
        .map(parse_pairs)
        .unwrap_or_default()
}

fn parse_pairs(text: &str) -> HashMap<String, String> {
    let mut map = HashMap::new();
    for pair in text.split('&') {
        if pair.is_empty() {
            continue;
        }
        let (key, value) = match pair.split_once('=') {
            Some((key, value)) => (key, value),
            None => (pair, ""),
        };
        map.insert(percent_decode(key), percent_decode(value));
    }
    map
}

fn percent_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        match bytes[index] {
            b'+' => {
                out.push(b' ');
                index += 1;
            }
            b'%' if index + 2 < bytes.len() => {
                match (hex_value(bytes[index + 1]), hex_value(bytes[index + 2])) {
                    (Some(high), Some(low)) => {
                        out.push(high * 16 + low);
                        index += 3;
                    }
                    _ => {
                        out.push(bytes[index]);
                        index += 1;
                    }
                }
            }
            byte => {
                out.push(byte);
                index += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_value(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

pub fn selftest() -> Result<(), String> {
    let form = parse_pairs("cmd=hostname+%26+uptime&timeout=60");
    if form.get("cmd").map(|value| value.as_str()) != Some("hostname & uptime") {
        return Err("api: form decoding failed".to_string());
    }
    let text = redact(
        "password=hunter2 token=abc Authorization: Bearer verysecret",
        &["verysecret".to_string()],
    );
    if text.contains("hunter2") || text.contains("abc") || text.contains("verysecret") {
        return Err(format!("api: redaction failed: {}", text));
    }
    let help = help_text("https://example.test");
    if !help.contains("/api/exec") || !help.contains("/api/join") || !help.contains("/api/node")
    {
        return Err("api: help text is incomplete".to_string());
    }
    if !nodes::check_join_token("secret-token", b"secret-token")
        || nodes::check_join_token("wrong", b"secret-token")
    {
        return Err("api: join token comparison failed".to_string());
    }
    if !valid_unit("nginx.service") || valid_unit("../etc/passwd") {
        return Err("api: unit validation failed".to_string());
    }
    if !valid_target("web-1") || valid_target("-bad") {
        return Err("api: target validation failed".to_string());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn form_and_redaction() {
        assert_eq!(percent_decode("a+b%2Fc"), "a b/c");
        let form = parse_pairs("unit=nginx.service&action=restart");
        assert_eq!(form.get("action").unwrap(), "restart");
        let text = redact("password=secret123 token=abc", &["abc".to_string()]);
        assert!(!text.contains("secret123"));
        assert!(!text.contains("abc"));
        assert!(text.contains("[REDACTED]"));
    }

    #[test]
    fn validation() {
        assert!(valid_unit("sshkit-api.service"));
        assert!(!valid_unit("nginx.service; rm -rf /"));
        assert!(valid_target("container-1"));
        assert!(!valid_target("../etc"));
    }
}
