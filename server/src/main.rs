// sshkitd - dependency-free single-port router, SSH WebSocket bridge and CLI.
//
// Build:  rustc -O src/main.rs -o sshkitd
// or:     cargo build --release

mod config;
mod control;
mod crypto;
mod http;
mod portal;
mod proxy;
mod server;
mod ws;

use config::DEFAULT_CONFIG;
use std::env;
use std::fs;
use std::path::Path;

pub const VERSION: &str = "1.0.2";

fn main() {
    let code = match run() {
        Ok(()) => 0,
        Err(error) => {
            eprintln!("sshkitd: {}", error);
            1
        }
    };
    if code != 0 {
        std::process::exit(code);
    }
}

fn run() -> Result<(), String> {
    let mut args: Vec<String> = env::args().skip(1).collect();
    let mut config = DEFAULT_CONFIG.to_string();
    let mut index = 0;
    while index < args.len() {
        match args[index].as_str() {
            "--config" => {
                let value = args
                    .get(index + 1)
                    .ok_or_else(|| "--config needs a path".to_string())?;
                config = value.clone();
                args.drain(index..index + 2);
            }
            "--help" | "-h" => {
                print_help();
                return Ok(());
            }
            "--version" | "-V" | "version" => {
                println!("sshkitd {}", VERSION);
                return Ok(());
            }
            _ => index += 1,
        }
    }

    if args.is_empty() {
        print_help();
        return Err("missing command".to_string());
    }

    match args[0].as_str() {
        "serve" => {
            if args.len() > 1 {
                return Err(format!("unexpected argument: {}", args[1]));
            }
            server::serve(&config)
        }
        "route" => route_command(&config, &args[1..]),
        "token" => token_command(&config, &args[1..]),
        "status" => control::status(&config),
        "doctor" => {
            let mut public_url: Option<String> = None;
            let mut index = 1;
            while index < args.len() {
                match args[index].as_str() {
                    "--url" => {
                        public_url = Some(
                            args.get(index + 1)
                                .ok_or_else(|| "--url needs a value".to_string())?
                                .clone(),
                        );
                        index += 2;
                    }
                    other => return Err(format!("unknown doctor option: {}", other)),
                }
            }
            control::doctor(&config, public_url.as_deref())
        }
        "invite" => {
            let show_token = args.iter().any(|arg| arg == "--show-token");
            control::invite(&config, show_token)
        }
        "probe" => probe_command(&config, &args[1..]),
        "selftest" => selftest(),
        "help" => {
            print_help();
            Ok(())
        }
        other => Err(format!("unknown command: {} (try --help)", other)),
    }
}

fn route_command(config: &str, args: &[String]) -> Result<(), String> {
    if args.is_empty() {
        return Err("route needs: add | remove | list".to_string());
    }
    match args[0].as_str() {
        "add" => {
            let mut positional: Vec<String> = Vec::new();
            let mut path: Option<String> = None;
            let mut no_ws = false;
            let mut keep_prefix = false;
            let mut force = false;
            let mut index = 1;
            while index < args.len() {
                match args[index].as_str() {
                    "--path" => {
                        path = Some(
                            args.get(index + 1)
                                .ok_or_else(|| "--path needs a value".to_string())?
                                .clone(),
                        );
                        index += 2;
                    }
                    "--no-ws" => {
                        no_ws = true;
                        index += 1;
                    }
                    "--keep-prefix" => {
                        keep_prefix = true;
                        index += 1;
                    }
                    "--force" => {
                        force = true;
                        index += 1;
                    }
                    other if other.starts_with('-') => {
                        return Err(format!("unknown route option: {}", other))
                    }
                    other => {
                        positional.push(other.to_string());
                        index += 1;
                    }
                }
            }
            if positional.len() != 2 {
                return Err("usage: sshkitd route add NAME PORT [--path /r/NAME/] [--no-ws] [--keep-prefix] [--force]".to_string());
            }
            let port: u16 = positional[1]
                .parse()
                .map_err(|_| format!("invalid port: {}", positional[1]))?;
            control::route_add(config, &positional[0], port, path, no_ws, keep_prefix, force)
        }
        "remove" => {
            if args.len() != 2 {
                return Err("usage: sshkitd route remove NAME".to_string());
            }
            control::route_remove(config, &args[1])
        }
        "list" => control::route_list(config),
        other => Err(format!("unknown route action: {}", other)),
    }
}

fn token_command(config: &str, args: &[String]) -> Result<(), String> {
    if args.is_empty() {
        return Err("token needs: rotate".to_string());
    }
    match args[0].as_str() {
        "rotate" => {
            let quiet = args.iter().any(|arg| arg == "--quiet");
            control::token_rotate(config, quiet)
        }
        other => Err(format!("unknown token action: {}", other)),
    }
}

fn probe_command(config: &str, args: &[String]) -> Result<(), String> {
    let mut host = "127.0.0.1".to_string();
    let mut port = 18080u16;
    let mut path: Option<String> = None;
    let mut token: Option<String> = None;
    let mut timeout = 10.0f64;
    let mut index = 0;
    while index < args.len() {
        match args[index].as_str() {
            "--host" => {
                host = args
                    .get(index + 1)
                    .ok_or_else(|| "--host needs a value".to_string())?
                    .clone();
                index += 2;
            }
            "--port" => {
                port = args
                    .get(index + 1)
                    .ok_or_else(|| "--port needs a value".to_string())?
                    .parse()
                    .map_err(|_| "invalid --port".to_string())?;
                index += 2;
            }
            "--path" => {
                path = Some(
                    args.get(index + 1)
                        .ok_or_else(|| "--path needs a value".to_string())?
                        .clone(),
                );
                index += 2;
            }
            "--token" => {
                token = Some(
                    args.get(index + 1)
                        .ok_or_else(|| "--token needs a value".to_string())?
                        .clone(),
                );
                index += 2;
            }
            "--timeout" => {
                timeout = args
                    .get(index + 1)
                    .ok_or_else(|| "--timeout needs a value".to_string())?
                    .parse()
                    .map_err(|_| "invalid --timeout".to_string())?;
                index += 2;
            }
            other => return Err(format!("unknown probe option: {}", other)),
        }
    }
    if token.is_none() || path.is_none() {
        let config = config::Config::load(Path::new(config))?;
        if token.is_none() {
            token = Some(config.token()?);
        }
        if path.is_none() {
            path = Some(config.ssh_path.clone());
        }
    }
    let banner = ws::probe_ssh(
        &host,
        port,
        path.as_deref().unwrap_or("/ssh"),
        token.as_deref().unwrap_or(""),
        std::time::Duration::from_secs_f64(timeout),
    )?;
    println!("ok: {}:{} {} -> {}", host, port, path.unwrap_or_else(|| "/ssh".to_string()), banner);
    Ok(())
}

fn check(condition: bool, label: &str) -> Result<(), String> {
    if condition {
        Ok(())
    } else {
        Err(format!("selftest failed: {}", label))
    }
}

fn selftest() -> Result<(), String> {
    use crypto::{b64_decode, b64_encode, sha1};
    let mut count = 0;

    let digest = sha1(b"abc");
    let expected = [
        0xa9, 0x99, 0x3e, 0x36, 0x47, 0x06, 0x81, 0x6a, 0xba, 0x3e, 0x25, 0x71, 0x78, 0x50,
        0xc2, 0x6c, 0x9c, 0xd0, 0xd8, 0x9d,
    ];
    check(digest == expected, "SHA-1 vector")?;
    count += 1;
    check(b64_encode(b"hello") == "aGVsbG8=", "base64 encode")?;
    check(b64_decode("aGVsbG8=").as_deref() == Some(&b"hello"[..]), "base64 decode")?;
    count += 2;
    check(
        ws::accept_key("dGhlIHNhbXBsZSBub25jZQ==") == "s3pPLMBiTxaQ9kYGzzhZRbK+xOo=",
        "websocket accept",
    )?;
    count += 1;

    let request = http::Request::parse(
        b"GET /r/files/a?x=1 HTTP/1.1\r\nHost: example.test\r\nConnection: Upgrade\r\nUpgrade: websocket\r\n\r\n",
    )?;
    check(request.path == "/r/files/a", "request path")?;
    check(request.query.as_deref() == Some("x=1"), "request query")?;
    check(request.target_with_query("/a") == "/a?x=1", "request target rewrite")?;
    check(request.is_websocket(), "websocket detection")?;
    count += 4;

    let auth = http::Request::parse(
        b"GET / HTTP/1.1\r\nHost: example\r\nAuthorization: Basic YWRtaW46c2VjcmV0\r\n\r\n",
    )?;
    check(http::basic_auth_ok(&auth, "admin", "secret"), "basic auth accept")?;
    check(!http::basic_auth_ok(&auth, "admin", "wrong"), "basic auth reject")?;
    count += 2;

    let route = config::Route::parse("files 8081 /r/files/ ws strip")?;
    check(route.name == "files" && route.port == 8081, "route parse")?;
    let mut cfg = config::Config {
        config_path: Path::new("/tmp/sshkit-selftest").to_path_buf(),
        listen: "127.0.0.1:18080".to_string(),
        public_url: "https://example.test".to_string(),
        token_file: Path::new("/tmp/sshkit-selftest-token").to_path_buf(),
        routes_file: Path::new("/tmp/sshkit-selftest-routes").to_path_buf(),
        portal_title: "sshkit test".to_string(),
        auth_user: "admin".to_string(),
        auth_pass: String::new(),
        ssh_path: "/ssh".to_string(),
        ssh_target: "127.0.0.1:22".to_string(),
        ssh_user: "root".to_string(),
        ssh_public_host: "example.test".to_string(),
        ssh_public_port: 22,
        max_conns: 16,
        verbose: false,
        routes: vec![route],
    };
    check(cfg.match_route("/r/files/").map(|item| item.1) == Some("/".to_string()), "route strip root")?;
    check(cfg.match_route("/r/files/a/b").map(|item| item.1) == Some("/a/b".to_string()), "route strip nested")?;
    check(cfg.redirect_path("/r/files").as_deref() == Some("/r/files/"), "route redirect")?;
    check(cfg.ws_url() == "wss://example.test/ssh", "ws url")?;
    check(cfg.ssh_url().as_deref() == Some("ssh://root@example.test:22"), "ssh url")?;
    count += 5;
    cfg.routes.clear();
    let page = portal::render(&cfg);
    check(page.contains("sshkit test"), "portal title")?;
    count += 1;

    let temp = env::temp_dir().join(format!("sshkit-selftest-{}", crypto::random_hex(6)));
    fs::create_dir_all(&temp).map_err(|error| error.to_string())?;
    let routes_path = temp.join("routes.conf");
    let config_path = temp.join("config.conf");
    let token_path = temp.join("ws.token");
    config::atomic_write(&routes_path, b"files 8081 /r/files/ ws strip\n", 0o644)
        .map_err(|error| error.to_string())?;
    let config_text = format!(
        "listen = 127.0.0.1:18080\npublic_url = https://example.test\ntoken_file = {}\nroutes_file = {}\nportal_title = sshkit test\nssh_public_host = example.test\n",
        token_path.display(),
        routes_path.display()
    );
    config::atomic_write(&config_path, config_text.as_bytes(), 0o600)
        .map_err(|error| error.to_string())?;
    config::atomic_write(&token_path, b"0123456789abcdef0123456789abcdef\n", 0o600)
        .map_err(|error| error.to_string())?;
    let loaded = config::Config::load(&config_path)?;
    check(loaded.routes.len() == 1, "config routes load")?;
    check(loaded.token()? == "0123456789abcdef0123456789abcdef", "config token load")?;
    count += 2;
    let _ = fs::remove_dir_all(&temp);

    println!("selftest: ok ({} checks)", count);
    Ok(())
}

fn print_help() {
    println!(
        "sshkitd {} - single-port SSH/HTTP router\n\
\n\
usage:\n\
  sshkitd serve [--config PATH]\n\
  sshkitd route add NAME PORT [--path /r/NAME/] [--no-ws] [--keep-prefix] [--force]\n\
  sshkitd route remove NAME\n\
  sshkitd route list\n\
  sshkitd token rotate [--quiet]\n\
  sshkitd status\n\
  sshkitd doctor [--url https://host/healthz]\n\
  sshkitd invite [--show-token]\n\
  sshkitd probe [--host 127.0.0.1] [--port 18080] [--path /ssh] [--token TOKEN]\n\
  sshkitd selftest\n\
\n\
The default config is {}.\n\
HTTP routes live in the routes file and are reloaded automatically.\n\
SSH itself is provided by OpenSSH, not by this daemon; the WebSocket\n\
endpoint /ssh is only a fallback transport.",
        VERSION, DEFAULT_CONFIG
    );
}
