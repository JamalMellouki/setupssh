// Sub-node registry and remote control.
//
// The main node keeps a small tab-separated registry in /etc/sshkit/nodes.conf.
// Each sub-node runs the same sshkitd API; the main node talks to it through
// curl (the platform terminates TLS at its edge), so this crate stays
// dependency-free.

use crate::config::{atomic_write, validate_name};
use crate::crypto::{ct_eq, random_hex};
use std::env;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

pub const DEFAULT_NODES_FILE: &str = "/etc/sshkit/nodes.conf";
pub const DEFAULT_JOIN_TOKEN_FILE: &str = "/etc/sshkit/join.token";

#[derive(Clone, Debug)]
pub struct Node {
    pub name: String,
    pub url: String,
    pub key: String,
    pub added: u64,
}

impl Node {
    fn parse(line: &str) -> Result<Node, String> {
        let fields: Vec<&str> = line.split('\t').collect();
        if fields.len() != 4 {
            return Err("node line needs: name<TAB>url<TAB>key<TAB>added".to_string());
        }
        let name = fields[0].trim().to_string();
        validate_name(&name)?;
        let url = validate_url(fields[1].trim())?;
        let key = fields[2].trim().to_string();
        if !valid_key(&key) {
            return Err("node key must be exactly 256 printable characters".to_string());
        }
        let added = fields[3].trim().parse::<u64>().unwrap_or(0);
        Ok(Node {
            name,
            url,
            key,
            added,
        })
    }

    fn line(&self) -> String {
        format!("{}\t{}\t{}\t{}\n", self.name, self.url, self.key, self.added)
    }
}

pub fn registry_path() -> PathBuf {
    env::var_os("SSHKIT_NODES_FILE")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(DEFAULT_NODES_FILE))
}

pub fn token_path() -> PathBuf {
    env::var_os("SSHKIT_JOIN_TOKEN_FILE")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(DEFAULT_JOIN_TOKEN_FILE))
}

pub fn load(path: &Path) -> Result<Vec<Node>, String> {
    let text = match fs::read_to_string(path) {
        Ok(value) => value,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(format!("cannot read {}: {}", path.display(), error)),
    };
    let mut nodes: Vec<Node> = Vec::new();
    for (number, raw) in text.lines().enumerate() {
        let line = raw.trim_end_matches('\r');
        if line.trim().is_empty() || line.starts_with('#') {
            continue;
        }
        let node = Node::parse(line)
            .map_err(|error| format!("{}:{}: {}", path.display(), number + 1, error))?;
        if nodes.iter().any(|item| item.name == node.name) {
            return Err(format!("duplicate node name: {}", node.name));
        }
        if nodes.iter().any(|item| item.url == node.url) {
            return Err(format!("duplicate node url: {}", node.url));
        }
        nodes.push(node);
    }
    Ok(nodes)
}

pub fn save(path: &Path, nodes: &[Node]) -> Result<(), String> {
    let mut text = String::from("# sshkit nodes: name<TAB>url<TAB>key<TAB>added\n");
    for node in nodes {
        text.push_str(&node.line());
    }
    atomic_write(path, text.as_bytes(), 0o600)
        .map_err(|error| format!("cannot write {}: {}", path.display(), error))
}

pub fn validate_url(value: &str) -> Result<String, String> {
    let mut url = value.trim().trim_end_matches('/').to_string();
    if url.len() < 8 || url.len() > 300 {
        return Err("node url must be 8..300 characters".to_string());
    }
    if url.chars().any(|ch| ch.is_whitespace() || ch.is_control()) {
        return Err("node url must not contain spaces or control characters".to_string());
    }
    let rest = if let Some(rest) = url.strip_prefix("https://") {
        rest
    } else if let Some(rest) = url.strip_prefix("http://") {
        if !(rest.starts_with("127.0.0.1") || rest.starts_with("localhost") || rest.starts_with("[::1]")) {
            return Err("http:// is allowed only for loopback; use https:// for a public node".to_string());
        }
        rest
    } else {
        return Err("node url must start with https://".to_string());
    };
    if rest.is_empty() {
        return Err("node url has no host".to_string());
    }
    if rest.contains('/') || rest.contains('?') || rest.contains('#') || rest.contains('@') {
        return Err("node url must be an origin such as https://node.example.net".to_string());
    }
    if let Some((host, port)) = rest.rsplit_once(':') {
        if !host.is_empty() && !host.ends_with(']') && !host.contains(':') {
            if port.is_empty() || !port.bytes().all(|byte| byte.is_ascii_digit()) {
                return Err("node url has an invalid port".to_string());
            }
            if port.parse::<u16>().map(|value| value == 0).unwrap_or(true) {
                return Err("node url port must be 1..65535".to_string());
            }
        }
    }
    url = url.trim_end_matches('/').to_string();
    Ok(url)
}

pub fn valid_key(key: &str) -> bool {
    key.len() == 256 && key.bytes().all(|byte| byte.is_ascii_graphic())
}

pub fn valid_token(token: &str) -> bool {
    token.len() >= 32
        && token.len() <= 256
        && token.bytes().all(|byte| byte.is_ascii_graphic())
}

fn stored_token(path: &Path) -> Option<String> {
    fs::read_to_string(path)
        .ok()
        .map(|text| text.trim().to_string())
        .filter(|value| valid_token(value))
}

pub fn token(path: &Path) -> Result<String, String> {
    match stored_token(path) {
        Some(value) => Ok(value),
        None => rotate_token(path),
    }
}

pub fn rotate_token(path: &Path) -> Result<String, String> {
    let value = random_hex(32);
    atomic_write(path, format!("{}\n", value).as_bytes(), 0o600)
        .map_err(|error| format!("cannot write {}: {}", path.display(), error))?;
    Ok(value)
}

pub fn add(path: &Path, name: &str, url: &str, key: &str, force: bool) -> Result<Node, String> {
    validate_name(name)?;
    let url = validate_url(url)?;
    if !valid_key(key) {
        return Err("node key must be exactly 256 printable characters".to_string());
    }
    let mut nodes = load(path)?;
    let added = epoch();
    if let Some(other) = nodes
        .iter()
        .position(|item| item.url == url && item.name != name)
    {
        if !force {
            return Err(format!(
                "url is already registered as node '{}' (use force to replace)",
                nodes[other].name
            ));
        }
        nodes.remove(other);
    }
    if let Some(index) = nodes.iter().position(|item| item.name == name) {
        if nodes[index].url != url && !force {
            return Err(format!(
                "node '{}' already points to {} (use force to replace)",
                name, nodes[index].url
            ));
        }
        nodes[index].url = url;
        nodes[index].key = key.to_string();
        let node = nodes[index].clone();
        save(path, &nodes)?;
        return Ok(node);
    }
    let node = Node {
        name: name.to_string(),
        url,
        key: key.to_string(),
        added,
    };
    nodes.push(node.clone());
    nodes.sort_by(|a, b| a.name.cmp(&b.name));
    save(path, &nodes)?;
    Ok(node)
}

pub fn remove(path: &Path, name: &str) -> Result<(), String> {
    let mut nodes = load(path)?;
    let before = nodes.len();
    nodes.retain(|node| node.name != name);
    if nodes.len() == before {
        return Err(format!("node '{}' not found", name));
    }
    save(path, &nodes)
}

fn epoch() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|value| value.as_secs())
        .unwrap_or(0)
}

struct Reply {
    status: u16,
    body: String,
}

fn request(
    node: &Node,
    method: &str,
    path: &str,
    form: &[(String, String)],
    confirm: bool,
    timeout: u64,
) -> Result<Reply, String> {
    let url = format!("{}{}", node.url, path);
    let max_time = timeout.saturating_add(20).to_string();
    let mut command = Command::new("curl");
    command.args([
        "-sS",
        "--max-time",
        &max_time,
        "-X",
        method,
        "-H",
        &format!("Authorization: Bearer {}", node.key),
        "-H",
        "Expect:",
        "-w",
        "\n%{http_code}",
    ]);
    if confirm {
        command.args(["-H", "Confirm: yes"]);
    }
    if method.eq_ignore_ascii_case("GET") && !form.is_empty() {
        command.arg("-G");
    }
    for (key, value) in form {
        command
            .arg("--data-urlencode")
            .arg(format!("{}={}", key, value));
    }
    command.arg(&url);
    let output = command
        .output()
        .map_err(|error| format!("cannot run curl: {}", error))?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
    if !output.status.success() && stdout.trim().is_empty() {
        return Err(if stderr.is_empty() {
            format!("curl failed for {}", url)
        } else {
            format!("{}", stderr)
        });
    }
    let (body, code) = stdout
        .rsplit_once('\n')
        .ok_or_else(|| format!("invalid curl response from {}", url))?;
    let status = code
        .trim()
        .parse::<u16>()
        .map_err(|_| format!("invalid HTTP status from {}: {}", url, code.trim()))?;
    Ok(Reply {
        status,
        body: body.to_string(),
    })
}

pub fn verify(url: &str, key: &str) -> Result<(), String> {
    let url = validate_url(url)?;
    if !valid_key(key) {
        return Err("node key must be exactly 256 printable characters".to_string());
    }
    let node = Node {
        name: "probe".to_string(),
        url,
        key: key.to_string(),
        added: 0,
    };
    let reply = request(&node, "GET", "/api/status", &[], false, 15)?;
    if reply.status == 200 && reply.body.contains("host:") {
        Ok(())
    } else {
        Err(format!(
            "node API returned HTTP {}: {}",
            reply.status,
            first_lines(&reply.body, 3)
        ))
    }
}

pub fn join(
    path: &Path,
    name: &str,
    url: &str,
    key: &str,
    force: bool,
) -> Result<Node, String> {
    verify(url, key)?;
    add(path, name, url, key, force)
}

fn first_lines(text: &str, count: usize) -> String {
    text.lines().take(count).collect::<Vec<_>>().join(" ").trim().to_string()
}

fn print_body(reply: &Reply) {
    print!("{}", reply.body);
    if !reply.body.ends_with('\n') {
        println!();
    }
}

fn ensure_ok(reply: &Reply) -> Result<(), String> {
    if reply.status >= 400 {
        Err(format!("node returned HTTP {}", reply.status))
    } else {
        Ok(())
    }
}

fn show(reply: Reply) -> Result<(), String> {
    print_body(&reply);
    ensure_ok(&reply)
}

fn find_node(path: &Path, name: &str) -> Result<Node, String> {
    let nodes = load(path)?;
    nodes
        .into_iter()
        .find(|node| node.name == name)
        .ok_or_else(|| format!("node '{}' not found (try: sshkit node list)", name))
}

fn date_of(stamp: u64) -> String {
    if stamp == 0 {
        return "-".to_string();
    }
    let output = Command::new("date")
        .args(["-u", "-d", &format!("@{}", stamp), "+%Y-%m-%d %H:%M"])
        .output();
    match output {
        Ok(value) if value.status.success() => {
            String::from_utf8_lossy(&value.stdout).trim().to_string()
        }
        _ => stamp.to_string(),
    }
}

fn percent_encode(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~' | b'/') {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{:02X}", byte));
        }
    }
    out
}

fn shell_quote(value: &str) -> String {
    if !value.is_empty()
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"-._/:@%+=".contains(&byte))
    {
        return value.to_string();
    }
    format!("'{}'", value.replace('\'', "'\\''"))
}

fn parse_exit(body: &str) -> i32 {
    let mut code = 0;
    for line in body.lines() {
        if let Some(rest) = line.trim().strip_prefix("[exit code: ") {
            if let Some(number) = rest.split(']').next() {
                code = number.trim().parse::<i32>().unwrap_or(0);
            }
        }
    }
    code
}

fn exec_on_node(node: &Node, command: &str, timeout: u64, confirm: bool) -> Result<(), String> {
    let reply = exec_request(node, command, timeout, confirm)?;
    print_body(&reply);
    ensure_ok(&reply)?;
    let code = parse_exit(&reply.body);
    if code != 0 {
        return Err(format!("node command exited with {}", code));
    }
    Ok(())
}

fn exec_request(
    node: &Node,
    command: &str,
    timeout: u64,
    confirm: bool,
) -> Result<Reply, String> {
    request(
        node,
        "POST",
        "/api/exec",
        &[
            ("cmd".to_string(), command.to_string()),
            ("timeout".to_string(), timeout.to_string()),
        ],
        confirm,
        timeout,
    )
}

// Used by the main API's POST /api/node: it keeps node keys on the main host
// and returns the node's output to an API client.
pub fn exec_capture(
    path: &Path,
    name: &str,
    command: &str,
    timeout: u64,
    confirm: bool,
) -> Result<String, String> {
    let node = find_node(path, name)?;
    let reply = exec_request(&node, command, timeout, confirm)?;
    if reply.status != 200 {
        return Err(format!(
            "node returned HTTP {}: {}",
            reply.status,
            first_lines(&reply.body, 3)
        ));
    }
    Ok(reply.body)
}

fn token_command(args: &[String]) -> Result<(), String> {
    let mut rotate = false;
    for arg in args {
        match arg.as_str() {
            "--rotate" => rotate = true,
            other => return Err(format!("unknown node token option: {}", other)),
        }
    }
    let path = token_path();
    let existed = stored_token(&path).is_some();
    let value = if rotate {
        let value = rotate_token(&path)?;
        reload_api();
        value
    } else {
        let value = token(&path)?;
        if !existed {
            reload_api();
        }
        value
    };
    println!("{}", value);
    println!("file: {}", path.display());
    println!("use it on a new node with JOIN='<token>'");
    Ok(())
}

// The running API reads the join token once at startup, so a rotated token
// only takes effect after the service restarts. Outside systemd (tests,
// containers) there is nothing to restart.
fn reload_api() {
    let active = Command::new("systemctl")
        .args(["is-active", "--quiet", "sshkit-api"])
        .status()
        .map(|status| status.success())
        .unwrap_or(false);
    if !active {
        return;
    }
    match Command::new("systemctl")
        .args(["restart", "sshkit-api"])
        .status()
    {
        Ok(status) if status.success() => println!("sshkit-api restarted to use the new token"),
        _ => eprintln!("[warn] restart sshkit-api so the new join token takes effect"),
    }
}

fn list_command(args: &[String]) -> Result<(), String> {
    let mut check = false;
    for arg in args {
        match arg.as_str() {
            "--check" => check = true,
            other => return Err(format!("unknown node list option: {}", other)),
        }
    }
    let nodes = load(&registry_path())?;
    if nodes.is_empty() {
        println!("no nodes");
        println!("add one with: sshkit node token   (then run the node installer)");
        return Ok(());
    }
    println!(
        "{:<20} {:<44} {:<18} {}",
        "NAME", "URL", "ADDED", "STATE"
    );
    for node in &nodes {
        let state = if check {
            match verify(&node.url, &node.key) {
                Ok(()) => "ok".to_string(),
                Err(_) => "fail".to_string(),
            }
        } else {
            "-".to_string()
        };
        println!(
            "{:<20} {:<44} {:<18} {}",
            node.name,
            node.url,
            date_of(node.added),
            state
        );
    }
    Ok(())
}

fn add_command(args: &[String]) -> Result<(), String> {
    let mut force = false;
    let mut positional: Vec<String> = Vec::new();
    for arg in args {
        match arg.as_str() {
            "--force" => force = true,
            other => positional.push(other.to_string()),
        }
    }
    if positional.len() != 3 {
        return Err("usage: sshkit node add NAME URL KEY [--force]".to_string());
    }
    let node = join(
        &registry_path(),
        &positional[0],
        &positional[1],
        &positional[2],
        force,
    )?;
    println!("node added: {}", node.name);
    println!("  url: {}", node.url);
    Ok(())
}

fn remove_command(args: &[String]) -> Result<(), String> {
    let mut yes = false;
    let mut name = String::new();
    for arg in args {
        match arg.as_str() {
            "--yes" | "-y" => yes = true,
            other => name = other.to_string(),
        }
    }
    if name.is_empty() {
        return Err("usage: sshkit node remove NAME [--yes]".to_string());
    }
    if !yes {
        print!("remove node '{}' from the registry? [y/N] ", name);
        io::stdout().flush().ok();
        let mut answer = String::new();
        io::stdin()
            .read_line(&mut answer)
            .map_err(|error| format!("cannot read answer: {}", error))?;
        if !matches!(answer.trim(), "y" | "Y" | "yes" | "YES") {
            return Err("cancelled".to_string());
        }
    }
    remove(&registry_path(), &name)?;
    println!("node removed: {}", name);
    Ok(())
}

fn status_command(args: &[String]) -> Result<(), String> {
    let mut full = false;
    let mut names: Vec<String> = Vec::new();
    for arg in args {
        match arg.as_str() {
            "--full" => full = true,
            other if other.starts_with('-') => {
                return Err(format!("unknown node status option: {}", other))
            }
            other => names.push(other.to_string()),
        }
    }
    let path = registry_path();
    let nodes = if names.is_empty() {
        load(&path)?
    } else {
        let mut selected = Vec::new();
        for name in names {
            selected.push(find_node(&path, &name)?);
        }
        selected
    };
    if nodes.is_empty() {
        println!("no nodes");
        return Ok(());
    }
    let mut failures = 0usize;
    for node in &nodes {
        match request(node, "GET", "/api/status", &[], false, 15) {
            Ok(reply) if reply.status == 200 => {
                let host = status_field(&reply.body, "host").unwrap_or_else(|| "-".to_string());
                let load = status_field(&reply.body, "load").unwrap_or_else(|| "-".to_string());
                println!("{}  ok  host={}  load={}", node.name, host, load);
                if full || nodes.len() == 1 {
                    print_body(&reply);
                }
            }
            Ok(reply) => {
                failures += 1;
                println!("{}  fail  HTTP {}", node.name, reply.status);
                if full {
                    print_body(&reply);
                }
            }
            Err(error) => {
                failures += 1;
                println!("{}  fail  {}", node.name, error);
            }
        }
    }
    if failures > 0 {
        Err(format!("{} node(s) unreachable", failures))
    } else {
        Ok(())
    }
}

fn status_field(body: &str, key: &str) -> Option<String> {
    let prefix = format!("{}: ", key);
    body.lines()
        .find_map(|line| line.trim().strip_prefix(&prefix).map(|value| value.trim().to_string()))
}

fn services_command(args: &[String]) -> Result<(), String> {
    let name = args
        .first()
        .ok_or_else(|| "usage: sshkit node services NAME".to_string())?;
    let node = find_node(&registry_path(), name)?;
    show(request(&node, "GET", "/api/services", &[], false, 20)?)
}

fn logs_command(args: &[String]) -> Result<(), String> {
    let name = args
        .first()
        .ok_or_else(|| "usage: sshkit node logs NAME [--unit UNIT] [--lines N]".to_string())?;
    let mut form: Vec<(String, String)> = Vec::new();
    let mut index = 1;
    while index < args.len() {
        match args[index].as_str() {
            "--unit" => {
                let value = args
                    .get(index + 1)
                    .ok_or_else(|| "--unit needs a value".to_string())?;
                form.push(("unit".to_string(), value.clone()));
                index += 2;
            }
            "--lines" => {
                let value = args
                    .get(index + 1)
                    .ok_or_else(|| "--lines needs a value".to_string())?;
                form.push(("lines".to_string(), value.clone()));
                index += 2;
            }
            other => return Err(format!("unknown node logs option: {}", other)),
        }
    }
    let node = find_node(&registry_path(), name)?;
    show(request(&node, "GET", "/api/logs", &form, false, 20)?)
}

fn files_command(args: &[String]) -> Result<(), String> {
    if args.len() != 2 {
        return Err("usage: sshkit node files NAME /absolute/path".to_string());
    }
    let node = find_node(&registry_path(), &args[0])?;
    let form = vec![("path".to_string(), args[1].clone())];
    show(request(&node, "GET", "/api/files", &form, false, 20)?)
}

fn exec_command(args: &[String]) -> Result<(), String> {
    if args.is_empty() {
        return Err("usage: sshkit node exec NAME [--timeout N] [--confirm] -- COMMAND".to_string());
    }
    let name = args[0].clone();
    let mut timeout = 60u64;
    let mut confirm = false;
    let mut index = 1;
    while index < args.len() {
        match args[index].as_str() {
            "--timeout" => {
                let value = args
                    .get(index + 1)
                    .ok_or_else(|| "--timeout needs a value".to_string())?;
                timeout = value
                    .parse::<u64>()
                    .map_err(|_| format!("invalid timeout: {}", value))?;
                if timeout < 1 || timeout > 600 {
                    return Err("timeout must be 1..600 seconds".to_string());
                }
                index += 2;
            }
            "--confirm" => {
                confirm = true;
                index += 1;
            }
            "--" => {
                index += 1;
                break;
            }
            other if other.starts_with('-') => {
                return Err(format!("unknown node exec option: {}", other))
            }
            _ => break,
        }
    }
    let command = args[index..].join(" ");
    if command.trim().is_empty() {
        return Err("missing command".to_string());
    }
    let node = find_node(&registry_path(), &name)?;
    exec_on_node(&node, &command, timeout, confirm)
}

fn docker_command(args: &[String]) -> Result<(), String> {
    if args.len() < 2 {
        return Err("usage: sshkit node docker NAME list | ACTION [TARGET] [--yes]".to_string());
    }
    let node = find_node(&registry_path(), &args[0])?;
    let action = args[1].as_str();
    if action == "list" {
        return show(request(&node, "GET", "/api/docker", &[], false, 30)?);
    }
    let mut yes = false;
    let mut positional: Vec<String> = Vec::new();
    for arg in &args[2..] {
        match arg.as_str() {
            "--yes" | "-y" => yes = true,
            other => positional.push(other.to_string()),
        }
    }
    let target = positional.first().cloned().unwrap_or_default();
    let command = positional.iter().skip(1).cloned().collect::<Vec<_>>().join(" ");
    if action != "prune" && target.is_empty() {
        return Err(format!("docker {} needs a target", action));
    }
    if matches!(action, "rm" | "prune") && !yes {
        return Err("confirmation required: add --yes".to_string());
    }
    let form = vec![
        ("action".to_string(), action.to_string()),
        ("target".to_string(), target),
        ("cmd".to_string(), command),
    ];
    show(request(&node, "POST", "/api/docker", &form, yes, 60)?)
}

fn route_command(args: &[String]) -> Result<(), String> {
    if args.len() < 2 {
        return Err("usage: sshkit node route NAME add|remove|list ...".to_string());
    }
    let node = find_node(&registry_path(), &args[0])?;
    let action = args[1].as_str();
    if !matches!(action, "add" | "remove" | "list") {
        return Err(format!("unknown route action: {}", action));
    }
    let mut command = format!("sshkit route {}", action);
    for value in &args[2..] {
        command.push(' ');
        command.push_str(&shell_quote(value));
    }
    exec_on_node(&node, &command, 60, false)
}

fn api_command(args: &[String]) -> Result<(), String> {
    if args.len() < 3 {
        return Err("usage: sshkit node api NAME METHOD PATH [--data k=v] [--confirm] [--output FILE] [--timeout N]".to_string());
    }
    let name = args[0].clone();
    let method = args[1].to_ascii_uppercase();
    let path = args[2].clone();
    if !path.starts_with('/') {
        return Err("path must start with /".to_string());
    }
    let mut form: Vec<(String, String)> = Vec::new();
    let mut confirm = false;
    let mut output: Option<String> = None;
    let mut timeout = 60u64;
    let mut index = 3;
    while index < args.len() {
        match args[index].as_str() {
            "--data" => {
                let value = args
                    .get(index + 1)
                    .ok_or_else(|| "--data needs k=v".to_string())?;
                let (key, value) = value
                    .split_once('=')
                    .ok_or_else(|| "--data needs k=v".to_string())?;
                form.push((key.to_string(), value.to_string()));
                index += 2;
            }
            "--confirm" => {
                confirm = true;
                index += 1;
            }
            "--output" => {
                output = Some(
                    args.get(index + 1)
                        .ok_or_else(|| "--output needs a file".to_string())?
                        .clone(),
                );
                index += 2;
            }
            "--timeout" => {
                let value = args
                    .get(index + 1)
                    .ok_or_else(|| "--timeout needs a value".to_string())?;
                timeout = value
                    .parse::<u64>()
                    .map_err(|_| format!("invalid timeout: {}", value))?;
                index += 2;
            }
            other => return Err(format!("unknown node api option: {}", other)),
        }
    }
    let node = find_node(&registry_path(), &name)?;
    let reply = request(&node, &method, &path, &form, confirm, timeout)?;
    match output {
        Some(file) => {
            fs::write(&file, reply.body.as_bytes())
                .map_err(|error| format!("cannot write {}: {}", file, error))?;
            println!("wrote {} bytes to {}", reply.body.len(), file);
            ensure_ok(&reply)
        }
        None => show(reply),
    }
}

fn download_command(args: &[String]) -> Result<(), String> {
    if args.len() != 3 {
        return Err("usage: sshkit node download NAME /remote/path /local/path".to_string());
    }
    let node = find_node(&registry_path(), &args[0])?;
    let url = format!(
        "{}/api/download?path={}",
        node.url,
        percent_encode(&args[1])
    );
    let part = format!("{}.sshkit-part-{}", args[2], std::process::id());
    let output = Command::new("curl")
        .args([
            "-sS",
            "--max-time",
            "600",
            "-H",
            &format!("Authorization: Bearer {}", node.key),
            "-o",
            &part,
            "-w",
            "%{http_code}",
            &url,
        ])
        .output()
        .map_err(|error| format!("cannot run curl: {}", error))?;
    let code = String::from_utf8_lossy(&output.stdout)
        .trim()
        .parse::<u16>()
        .unwrap_or(0);
    if !output.status.success() || !(200..300).contains(&code) {
        let _ = fs::remove_file(&part);
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        return Err(if stderr.is_empty() {
            format!("download failed: HTTP {}", code)
        } else {
            stderr
        });
    }
    fs::rename(&part, &args[2])
        .map_err(|error| format!("cannot write {}: {}", args[2], error))?;
    let size = fs::metadata(&args[2]).map(|meta| meta.len()).unwrap_or(0);
    println!("downloaded {} bytes to {}", size, args[2]);
    Ok(())
}

fn upload_command(args: &[String]) -> Result<(), String> {
    if args.len() != 3 {
        return Err("usage: sshkit node upload NAME /local/path /remote/path".to_string());
    }
    let node = find_node(&registry_path(), &args[0])?;
    fs::metadata(&args[1])
        .map_err(|error| format!("cannot read {}: {}", args[1], error))?;
    let url = format!(
        "{}/api/upload?path={}&overwrite=1",
        node.url,
        percent_encode(&args[2])
    );
    let output = Command::new("curl")
        .args([
            "-sS",
            "--max-time",
            "600",
            "-H",
            &format!("Authorization: Bearer {}", node.key),
            "-H",
            "Expect:",
            "--data-binary",
            &format!("@{}", args[1]),
            "-w",
            "\n%{http_code}",
            &url,
        ])
        .output()
        .map_err(|error| format!("cannot run curl: {}", error))?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    let (body, code) = stdout
        .rsplit_once('\n')
        .map(|(body, code)| (body, code.trim().parse::<u16>().unwrap_or(0)))
        .unwrap_or((stdout.as_ref(), 0));
    if !body.trim().is_empty() {
        println!("{}", body.trim_end());
    }
    if !output.status.success() || !(200..300).contains(&code) {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        return Err(if stderr.is_empty() {
            format!("upload failed: HTTP {}", code)
        } else {
            stderr
        });
    }
    Ok(())
}

fn doctor_command(_args: &[String]) -> Result<(), String> {
    let nodes = load(&registry_path())?;
    if nodes.is_empty() {
        println!("no nodes");
        return Ok(());
    }
    let mut failures = 0usize;
    for node in &nodes {
        match verify(&node.url, &node.key) {
            Ok(()) => println!("[ok]   {}  {}", node.name, node.url),
            Err(error) => {
                failures += 1;
                println!("[fail] {}  {} ({})", node.name, node.url, error);
            }
        }
    }
    if failures > 0 {
        Err(format!("{} node(s) failed", failures))
    } else {
        println!("node doctor: all checks passed");
        Ok(())
    }
}

pub fn command(args: &[String]) -> Result<(), String> {
    if args.is_empty() {
        return Err("node needs: token | list | add | remove | status | exec | services | logs | files | docker | route | api | download | upload | doctor".to_string());
    }
    match args[0].as_str() {
        "token" => token_command(&args[1..]),
        "list" => list_command(&args[1..]),
        "add" => add_command(&args[1..]),
        "remove" => remove_command(&args[1..]),
        "status" => status_command(&args[1..]),
        "exec" => exec_command(&args[1..]),
        "services" => services_command(&args[1..]),
        "logs" => logs_command(&args[1..]),
        "files" => files_command(&args[1..]),
        "docker" => docker_command(&args[1..]),
        "route" => route_command(&args[1..]),
        "api" => api_command(&args[1..]),
        "download" => download_command(&args[1..]),
        "upload" => upload_command(&args[1..]),
        "doctor" => doctor_command(&args[1..]),
        other => Err(format!("unknown node action: {}", other)),
    }
}

pub fn check_join_token(provided: &str, expected: &[u8]) -> bool {
    ct_eq(provided.as_bytes(), expected)
}

pub fn selftest() -> Result<(), String> {
    let key = "a".repeat(256);
    let node = Node::parse(&format!("node-1\thttps://node.example.net\t{}\t123", key))?;
    if node.name != "node-1" || node.url != "https://node.example.net" {
        return Err("nodes: parse failed".to_string());
    }
    if validate_url("http://example.com").is_ok() {
        return Err("nodes: public http must be rejected".to_string());
    }
    if validate_url("https://node.example.net/").unwrap() != "https://node.example.net" {
        return Err("nodes: url normalization failed".to_string());
    }
    if valid_key("short") || !valid_key(&key) {
        return Err("nodes: key validation failed".to_string());
    }
    if shell_quote("a b") != "'a b'" || percent_encode("a b") != "a%20b" {
        return Err("nodes: quoting failed".to_string());
    }
    if parse_exit("work\n[exit code: 7]") != 7 {
        return Err("nodes: exit parsing failed".to_string());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls() {
        assert!(validate_url("https://node.example.net").is_ok());
        assert!(validate_url("https://node.example.net:8443").is_ok());
        assert!(validate_url("http://127.0.0.1:18080").is_ok());
        assert!(validate_url("http://example.com").is_err());
        assert!(validate_url("https://node.example.net/path").is_err());
    }

    #[test]
    fn lines() {
        let key = "b".repeat(256);
        let line = format!("n1\thttps://n1.example.net\t{}\t10", key);
        let node = Node::parse(&line).unwrap();
        assert_eq!(node.added, 10);
        assert_eq!(node.line(), format!("{}\n", line));
    }
}
