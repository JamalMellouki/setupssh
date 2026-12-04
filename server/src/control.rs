// Server-side control commands. They edit files atomically; the running
// daemon watches mtimes and reloads without a restart.

use crate::config::{
    atomic_write, load_routes, read_token, render_routes, validate_name, validate_path, Config,
    Route,
};
use crate::crypto::random_hex;
use crate::http::local_get;
use std::fs;
use std::path::Path;
use std::process::Command;
use std::time::Duration;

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
    if port == 0 {
        return Err("port must be between 1 and 65535".to_string());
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

pub fn token_rotate(config_path: &str, quiet: bool) -> Result<(), String> {
    let config = Config::load(Path::new(config_path))?;
    let token = random_hex(32);
    atomic_write(&config.token_file, format!("{}\n", token).as_bytes(), 0o640)
        .map_err(|error| format!("cannot write {}: {}", config.token_file.display(), error))?;
    // The daemon runs as the unprivileged sshkit user and reads this file
    // through the sshkit group. Restore ownership after the atomic rename.
    let owner = Command::new("chown")
        .arg("root:sshkit")
        .arg(&config.token_file)
        .status();
    match owner {
        Ok(status) if status.success() => {}
        _ => eprintln!(
            "warning: could not set root:sshkit on {}; run: chown root:sshkit {}",
            config.token_file.display(),
            config.token_file.display()
        ),
    }
    if quiet {
        println!("websocket token rotated");
    } else {
        println!("websocket token rotated; existing WebSocket clients must reconnect");
        println!("new token (store it now):");
        println!("{}", token);
    }
    Ok(())
}

pub fn status(config_path: &str) -> Result<(), String> {
    let config = Config::load(Path::new(config_path))?;
    let port = listen_port(&config.listen)?;
    println!("config:      {}", config.config_path.display());
    println!("listen:      {}", config.listen);
    println!("public url:  {}", config.base_url());
    println!("ssh:         {}", config.ssh_url().unwrap_or_else(|| "(not configured)".to_string()));
    println!("websocket:   {}", config.ws_url());
    println!("token file:  {}", config.token_file.display());
    match fs::metadata(&config.token_file) {
        Ok(meta) => {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                println!("token mode:  {:o}", meta.permissions().mode() & 0o777);
            }
            #[cfg(not(unix))]
            println!("token size:  {} bytes", meta.len());
        }
        Err(error) => println!("token:       missing ({})", error),
    }
    println!("routes:      {}", config.routes.len());
    println!("service:     {}", service_state());
    match local_get("127.0.0.1", port, "/healthz", Duration::from_secs(3)) {
        Ok((200, _)) => println!("health:      ok (127.0.0.1:{}/healthz)", port),
        Ok((code, _)) => println!("health:      HTTP {}", code),
        Err(error) => println!("health:      fail ({})", error),
    }
    Ok(())
}

pub fn doctor(config_path: &str, public_url: Option<&str>) -> Result<(), String> {
    let config = Config::load(Path::new(config_path))?;
    let port = listen_port(&config.listen)?;
    let mut failures = 0usize;

    let ok = |label: &str, detail: &str| {
        println!("[ok]   {}{}", label, if detail.is_empty() { String::new() } else { format!("  {}", detail) });
    };
    let mut bad = |label: &str, detail: &str| {
        failures += 1;
        println!("[fail] {}{}", label, if detail.is_empty() { String::new() } else { format!("  {}", detail) });
    };

    match config.token() {
        Ok(token) => ok("token", &format!("{} characters", token.len())),
        Err(error) => bad("token", &error),
    }
    match fs::metadata(&config.token_file) {
        Ok(meta) => {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let mode = meta.permissions().mode() & 0o777;
                if mode & 0o007 != 0 {
                    bad("token permissions", &format!("{:o} (not world-readable)", mode));
                } else {
                    ok("token permissions", &format!("{:o}", mode));
                }
            }
            #[cfg(not(unix))]
            ok("token file", &format!("{} bytes", meta.len()));
        }
        Err(error) => bad("token file", &error.to_string()),
    }
    match local_get("127.0.0.1", port, "/healthz", Duration::from_secs(3)) {
        Ok((200, body)) => ok("health", &format!("{} ({})", String::from_utf8_lossy(&body).trim(), port)),
        Ok((code, _)) => bad("health", &format!("HTTP {}", code)),
        Err(error) => bad("health", &error.to_string()),
    }
    ok("routes", &format!("{} configured", config.routes.len()));
    let sshd = if service_active("ssh") {
        "ssh"
    } else if service_active("sshd") {
        "sshd"
    } else {
        ""
    };
    if sshd.is_empty() {
        bad("sshd", "service is not active");
    } else {
        ok("sshd", &format!("{} is active", sshd));
    }
    if let Some(url) = config.ssh_url() {
        ok("ssh link", &url);
    } else {
        eprintln!("[warn] ssh link  no ssh_public_host configured");
    }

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
            Ok(output) if output.status.success() => {
                ok("public", &format!("{} -> {}", check_url, String::from_utf8_lossy(&output.stdout).trim()))
            }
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

pub fn invite(config_path: &str, show_token: bool) -> Result<(), String> {
    let config = Config::load(Path::new(config_path))?;
    println!("direct SSH:");
    match config.ssh_url() {
        Some(url) => println!("  {}", url),
        None => println!("  not configured (set ssh_public_host in {})", config.config_path.display()),
    }
    println!("websocket fallback:");
    println!("  {}", config.ws_url());
    if show_token {
        let token = read_token(&config.token_file)?;
        println!("  token: {}", token);
    } else {
        println!("  token: hidden (add --show-token)");
    }
    if !config.auth_pass.is_empty() {
        println!("portal:");
        println!("  {} (user {})", config.base_url(), config.auth_user);
    }
    Ok(())
}

pub fn listen_port(listen: &str) -> Result<u16, String> {
    let port = if listen.starts_with('[') {
        listen
            .rsplit_once("]:")
            .map(|(_, port)| port)
            .ok_or_else(|| format!("invalid listen address: {}", listen))?
    } else {
        listen
            .rsplit_once(':')
            .map(|(_, port)| port)
            .ok_or_else(|| format!("invalid listen address: {}", listen))?
    };
    port.parse().map_err(|_| format!("invalid port: {}", port))
}

fn service_state() -> String {
    for name in ["sshkit", "ssh", "sshd"] {
        let state = Command::new("systemctl")
            .args(["is-active", name])
            .output()
            .ok()
            .map(|output| String::from_utf8_lossy(&output.stdout).trim().to_string())
            .unwrap_or_default();
        if !state.is_empty() && state != "inactive" {
            return format!("{}={}", name, state);
        }
    }
    "unknown".to_string()
}

fn service_active(name: &str) -> bool {
    Command::new("systemctl")
        .args(["is-active", name])
        .output()
        .map(|output| output.status.success())
        .unwrap_or(false)
}
