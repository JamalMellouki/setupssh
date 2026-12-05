// sshkitd - dependency-free single-port router and root HTTP control API.
//
// Build:  rustc -O src/main.rs -o sshkitd
// or:     cargo build --release

mod api;
mod config;
mod control;
mod crypto;
mod http;
mod nodes;
mod portal;
mod proxy;
mod server;

use config::DEFAULT_CONFIG;
use std::env;
use std::fs;
use std::path::Path;

pub const VERSION: &str = "1.1.0";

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
        "api" => api_command(&config, &args[1..]),
        "route" => route_command(&config, &args[1..]),
        "node" => nodes::command(&args[1..]),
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
        "selftest" => selftest(),
        "help" => {
            print_help();
            Ok(())
        }
        other => Err(format!("unknown command: {} (try --help)", other)),
    }
}

fn api_command(config: &str, args: &[String]) -> Result<(), String> {
    let mut bind = "127.0.0.1:18081".to_string();
    let mut key_file = "/etc/sshkit/api.key".to_string();
    let mut data_dir = "/var/lib/sshkit".to_string();
    let mut log_file = "/var/log/sshkit/api.log".to_string();
    let mut index = 0;
    while index < args.len() {
        match args[index].as_str() {
            "--bind" => {
                bind = args
                    .get(index + 1)
                    .ok_or_else(|| "--bind needs a value".to_string())?
                    .clone();
                index += 2;
            }
            "--key-file" => {
                key_file = args
                    .get(index + 1)
                    .ok_or_else(|| "--key-file needs a value".to_string())?
                    .clone();
                index += 2;
            }
            "--data-dir" => {
                data_dir = args
                    .get(index + 1)
                    .ok_or_else(|| "--data-dir needs a value".to_string())?
                    .clone();
                index += 2;
            }
            "--log-file" => {
                log_file = args
                    .get(index + 1)
                    .ok_or_else(|| "--log-file needs a value".to_string())?
                    .clone();
                index += 2;
            }
            other => return Err(format!("unknown api option: {}", other)),
        }
    }
    api::serve(
        config,
        &bind,
        Path::new(&key_file),
        Path::new(&data_dir),
        Path::new(&log_file),
    )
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
            control::route_add(
                config,
                &positional[0],
                port,
                path,
                no_ws,
                keep_prefix,
                force,
            )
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

fn check(condition: bool, label: &str) -> Result<(), String> {
    if condition {
        Ok(())
    } else {
        Err(format!("selftest failed: {}", label))
    }
}

fn selftest() -> Result<(), String> {
    use crypto::{b64_decode, b64_encode, ct_eq};
    let mut count = 0;

    check(b64_encode(b"hello") == "aGVsbG8=", "base64 encode")?;
    check(
        b64_decode("aGVsbG8=").as_deref() == Some(&b"hello"[..]),
        "base64 decode",
    )?;
    check(ct_eq(b"secret", b"secret"), "constant-time equal")?;
    check(!ct_eq(b"secret", b"other!"), "constant-time different")?;
    count += 4;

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
    check(
        http::basic_auth_ok(&auth, "admin", "secret"),
        "basic auth accept",
    )?;
    check(!http::basic_auth_ok(&auth, "admin", "wrong"), "basic auth reject")?;
    count += 2;

    let bearer = http::Request::parse(
        b"POST /api/exec HTTP/1.1\r\nHost: example\r\nAuthorization: Bearer abc123\r\n\r\n",
    )?;
    check(bearer.bearer_token() == Some("abc123"), "bearer token")?;
    count += 1;

    let route = config::Route::parse("files 18082 /r/files/ ws strip")?;
    check(route.name == "files" && route.port == 18082, "route parse")?;
    let mut cfg = config::Config {
        config_path: Path::new("/tmp/sshkit-selftest").to_path_buf(),
        listen: "0.0.0.0:18080".to_string(),
        public_url: "https://example.test".to_string(),
        routes_file: Path::new("/tmp/sshkit-selftest-routes").to_path_buf(),
        portal_title: "sshkit test".to_string(),
        auth_user: "admin".to_string(),
        auth_pass: "secret".to_string(),
        api_port: 18081,
        verbose: false,
        routes: vec![route],
    };
    check(
        cfg.match_route("/r/files/").map(|item| item.1) == Some("/".to_string()),
        "route strip root",
    )?;
    check(
        cfg.match_route("/r/files/a/b").map(|item| item.1) == Some("/a/b".to_string()),
        "route strip nested",
    )?;
    check(
        cfg.redirect_path("/r/files").as_deref() == Some("/r/files/"),
        "route redirect",
    )?;
    check(cfg.api_url() == "https://example.test/api/help", "api url")?;
    count += 5;
    cfg.routes.clear();
    let page = portal::render(&cfg);
    check(page.contains("sshkit test"), "portal title")?;
    check(page.contains("/api/help"), "portal api link")?;
    count += 2;

    let temp = env::temp_dir().join(format!("sshkit-selftest-{}", crypto::random_hex(6)));
    fs::create_dir_all(&temp).map_err(|error| error.to_string())?;
    let routes_path = temp.join("routes.conf");
    let config_path = temp.join("config.conf");
    config::atomic_write(&routes_path, b"files 18082 /r/files/ ws strip\n", 0o644)
        .map_err(|error| error.to_string())?;
    let config_text = format!(
        "listen = 127.0.0.1:18080\npublic_url = https://example.test\nroutes_file = {}\nportal_title = sshkit test\nauth_user = admin\nauth_pass = secret\napi_port = 18081\n",
        routes_path.display()
    );
    config::atomic_write(&config_path, config_text.as_bytes(), 0o600)
        .map_err(|error| error.to_string())?;
    let loaded = config::Config::load(&config_path)?;
    check(loaded.routes.len() == 1, "config routes load")?;
    check(loaded.api_port == 18081, "config api port")?;
    check(loaded.auth_pass == "secret", "config auth pass")?;
    count += 3;
    let _ = fs::remove_dir_all(&temp);

    api::selftest()?;
    nodes::selftest()?;
    count += 2;

    println!("selftest: ok ({} checks)", count);
    Ok(())
}

fn print_help() {
    println!(
        "sshkitd {} - single-port router and root HTTP control API\n\
\n\
usage:\n\
  sshkitd serve [--config PATH]\n\
  sshkitd api [--bind 127.0.0.1:18081] [--key-file PATH] [--data-dir PATH] [--log-file PATH]\n\
  sshkitd route add NAME PORT [--path /r/NAME/] [--no-ws] [--keep-prefix] [--force]\n\
  sshkitd route remove NAME\n\
  sshkitd route list\n\
  sshkitd node token [--rotate]\n\
  sshkitd node list [--check]\n\
  sshkitd node add NAME URL KEY [--force]\n\
  sshkitd node remove NAME [--yes]\n\
  sshkitd node status [NAME] [--full]\n\
  sshkitd node exec NAME [--timeout N] [--confirm] -- COMMAND\n\
  sshkitd node services NAME\n\
  sshkitd node logs NAME [--unit UNIT] [--lines N]\n\
  sshkitd node files NAME PATH\n\
  sshkitd node docker NAME list | ACTION [TARGET] [--yes]\n\
  sshkitd node route NAME add|remove|list ...\n\
  sshkitd node api NAME METHOD PATH [--data k=v] [--confirm] [--output FILE]\n\
  sshkitd node download NAME REMOTE LOCAL\n\
  sshkitd node upload NAME LOCAL REMOTE\n\
  sshkitd node doctor\n\
  sshkitd status\n\
  sshkitd doctor [--url https://host/healthz]\n\
  sshkitd selftest\n\
\n\
The default config is {}.\n\
HTTP routes live in the routes file and are reloaded automatically.\n\
Ports: router 18080, control API 18081, internal services 18082 and up.\n\
The API is Bearer-only and runs as root; the router terminates nothing and\n\
is intended to sit behind the platform HTTPS proxy.",
        VERSION, DEFAULT_CONFIG
    );
}
