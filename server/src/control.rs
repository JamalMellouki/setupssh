// Server-side control commands. They edit files atomically; the running
// daemon watches mtimes and reloads without a restart.

use crate::config::{
    atomic_write, load_routes, port_of, render_routes, validate_name, validate_path, Config,
    Route, ROUTE_MIN_PORT,
};
use crate::http::local_get;
use std::fs;
use std::net::{SocketAddr, TcpStream};
use std::path::Path;
use std::process::Command;
use std::time::Duration;

const API_KEY_FILE: &str = "/etc/sshkit/api.key";

pub fn route_add(
    config_path: &str,
    name: &str,
    port: u16,
    path: Option<String>,
    no_ws: bool,
    keep_prefix: bool,
    force: bool,
) -> Result<(), String> {
    let config = Config::load(Path::new(config_path))?;
    validate_name(name)?;
    if port < ROUTE_MIN_PORT {
        return Err(format!(
            "route port must be {} or higher (18080/18081 are reserved)",
            ROUTE_MIN_PORT
        ));
    }
    let path = path.unwrap_or_else(|| format!("/r/{}/", name));
    validate_path(&path)?;
    let mut routes = load_routes(&config.routes_file)?;
    if let Some(existing) = routes.iter().find(|route| route.name == name) {
        if !force {
            return Err(format!(
                "route '{}' already exists (use --force to replace)",
                existing.name
            ));
        }
    }
    if routes
        .iter()
        .any(|route| route.path == path && route.name != name)
    {
        return Err(format!("path '{}' is already used by another route", path));
    }
    let route = Route {
        name: name.to_string(),
        port,
        path: path.clone(),
        ws: !no_ws,
        strip: !keep_prefix,
    };
    match routes.iter().position(|item| item.name == name) {
        Some(index) => routes[index] = route,
        None => routes.push(route),
    }
    routes.sort_by(|a, b| b.path.len().cmp(&a.path.len()).then(a.name.cmp(&b.name)));
    atomic_write(
        &config.routes_file,
        render_routes(&routes).as_bytes(),
        0o644,
    )
    .map_err(|error| format!("cannot write {}: {}", config.routes_file.display(), error))?;
    println!("route added: {}", name);
    println!("  url:  {}{}", config.base_url(), path);
    println!("  port: 127.0.0.1:{}", port);
    println!(
        "  websocket: {}  prefix: {}",
        if no_ws { "no" } else { "yes" },
        if keep_prefix { "kept" } else { "stripped" }
    );
    println!("  the running daemon will reload automatically");
    Ok(())
}

pub fn route_remove(config_path: &str, name: &str) -> Result<(), String> {
    let config = Config::load(Path::new(config_path))?;
    let mut routes = load_routes(&config.routes_file)?;
    let before = routes.len();
    routes.retain(|route| route.name != name);
    if routes.len() == before {
        return Err(format!("route '{}' not found", name));
    }
    atomic_write(
        &config.routes_file,
        render_routes(&routes).as_bytes(),
        0o644,
    )
    .map_err(|error| format!("cannot write {}: {}", config.routes_file.display(), error))?;
    println!("route removed: {}", name);
    Ok(())
}

pub fn route_list(config_path: &str) -> Result<(), String> {
    let config = Config::load(Path::new(config_path))?;
    if config.routes.is_empty() {
        println!("no routes");
        return Ok(());
    }
    println!(
        "{:<18} {:<7} {:<24} {:<4} {}",
        "NAME", "PORT", "PATH", "WS", "PREFIX"
    );
    for route in &config.routes {
        println!(
            "{:<18} {:<7} {:<24} {:<4} {}",
            route.name,
            route.port,
            route.path,
            if route.ws { "yes" } else { "no" },
            if route.strip { "strip" } else { "keep" }
        );
    }
    Ok(())
}

pub fn status(config_path: &str) -> Result<(), String> {
    let config = Config::load(Path::new(config_path))?;
    let port = port_of(&config.listen)?;
    println!("config:      {}", config.config_path.display());
    println!("listen:      {}", config.listen);
    println!("public url:  {}", config.base_url());
    println!("control api: 127.0.0.1:{}", config.api_port);
    println!("api key:     {}", API_KEY_FILE);
    match fs::metadata(API_KEY_FILE) {
        Ok(meta) => {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                println!("key mode:    {:o}", meta.permissions().mode() & 0o777);
            }
            #[cfg(not(unix))]
            println!("key size:    {} bytes", meta.len());
        }
        Err(error) => println!("api key:     missing ({})", error),
    }
    println!("routes:      {}", config.routes.len());
    println!("services:    {}", service_state());
    match local_get("127.0.0.1", port, "/healthz", Duration::from_secs(3)) {
        Ok((200, _)) => println!("router:      ok (127.0.0.1:{}/healthz)", port),
        Ok((code, _)) => println!("router:      HTTP {}", code),
        Err(error) => println!("router:      fail ({})", error),
    }
    if port_open("127.0.0.1", config.api_port) {
        println!("api port:    ok (127.0.0.1:{})", config.api_port);
    } else {
        println!("api port:    fail (127.0.0.1:{})", config.api_port);
    }
    Ok(())
}

pub fn doctor(config_path: &str, public_url: Option<&str>) -> Result<(), String> {
    let config = Config::load(Path::new(config_path))?;
    let port = port_of(&config.listen)?;
    let mut failures = 0usize;

    let ok = |label: &str, detail: &str| {
        println!(
            "[ok]   {}{}",
            label,
            if detail.is_empty() {
                String::new()
            } else {
                format!("  {}", detail)
            }
        );
    };
    let mut bad = |label: &str, detail: &str| {
        failures += 1;
        println!(
            "[fail] {}{}",
            label,
            if detail.is_empty() {
                String::new()
            } else {
                format!("  {}", detail)
            }
        );
    };

    match fs::metadata(API_KEY_FILE) {
        Ok(meta) => {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let mode = meta.permissions().mode() & 0o777;
                if mode != 0o600 {
                    bad("api key permissions", &format!("{:o} (expected 600)", mode));
                } else {
                    ok("api key permissions", &format!("{:o}", mode));
                }
            }
            #[cfg(not(unix))]
            ok("api key file", &format!("{} bytes", meta.len()));
        }
        Err(error) => bad("api key file", &error.to_string()),
    }
    match fs::read_to_string(API_KEY_FILE) {
        Ok(text) if text.trim().len() == 256 => {
            ok("api key length", "256 characters")
        }
        Ok(text) => bad(
            "api key length",
            &format!("{} characters (expected 256)", text.trim().len()),
        ),
        Err(error) => bad("api key", &error.to_string()),
    }
    match local_get("127.0.0.1", port, "/healthz", Duration::from_secs(3)) {
        Ok((200, body)) => ok(
            "router health",
            &format!("{} ({})", String::from_utf8_lossy(&body).trim(), port),
        ),
        Ok((code, _)) => bad("router health", &format!("HTTP {}", code)),
        Err(error) => bad("router health", &error.to_string()),
    }
    if service_active("sshkit") {
        ok("router service", "sshkit is active");
    } else {
        bad("router service", "sshkit is not active");
    }
    if service_active("sshkit-api") {
        ok("api service", "sshkit-api is active");
    } else {
        bad("api service", "sshkit-api is not active");
    }
    if port_open("127.0.0.1", config.api_port) {
        ok("api port", &format!("127.0.0.1:{}", config.api_port));
    } else {
        bad("api port", &format!("127.0.0.1:{} is closed", config.api_port));
    }
    ok("routes", &format!("{} configured", config.routes.len()));

    let check_url = public_url
        .map(|value| value.to_string())
        .unwrap_or_else(|| format!("{}/healthz", config.base_url()));
    if check_url.contains("0.0.0.0") || check_url.contains("127.0.0.1") {
        eprintln!("[warn] public     skipped (local url)");
    } else {
        match Command::new("curl")
            .args(["-fsS", "--max-time", "10", &check_url])
            .output()
        {
            Ok(output) if output.status.success() => ok(
                "public",
                &format!(
                    "{} -> {}",
                    check_url,
                    String::from_utf8_lossy(&output.stdout).trim()
                ),
            ),
            Ok(output) => bad(
                "public",
                &format!(
                    "{} -> {}",
                    check_url,
                    String::from_utf8_lossy(&output.stderr).trim()
                ),
            ),
            Err(error) => bad("public", &error.to_string()),
        }
    }

    println!();
    if failures > 0 {
        Err(format!("{} check(s) failed", failures))
    } else {
        println!("doctor: all checks passed");
        Ok(())
    }
}

fn port_open(host: &str, port: u16) -> bool {
    let addr: SocketAddr = match format!("{}:{}", host, port).parse() {
        Ok(value) => value,
        Err(_) => return false,
    };
    TcpStream::connect_timeout(&addr, Duration::from_secs(2)).is_ok()
}

fn service_state() -> String {
    let mut states = Vec::new();
    for name in ["sshkit", "sshkit-api"] {
        let state = Command::new("systemctl")
            .args(["is-active", name])
            .output()
            .ok()
            .map(|output| String::from_utf8_lossy(&output.stdout).trim().to_string())
            .unwrap_or_default();
        states.push(format!(
            "{}={}",
            name,
            if state.is_empty() { "unknown" } else { &state }
        ));
    }
    states.join(" ")
}

fn service_active(name: &str) -> bool {
    Command::new("systemctl")
        .args(["is-active", name])
        .output()
        .map(|output| output.status.success())
        .unwrap_or(false)
}
