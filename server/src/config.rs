// Configuration and route table. Line-oriented, human editable, no JSON.

use crate::crypto::random_hex;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

pub const DEFAULT_CONFIG: &str = "/etc/sshkit/config.conf";
pub const MIN_PORT: u16 = 18080;
pub const ROUTE_MIN_PORT: u16 = 18082;

#[derive(Clone, Debug)]
pub struct Route {
    pub name: String,
    pub port: u16,
    pub path: String,
    pub ws: bool,
    pub strip: bool,
}

impl Route {
    pub fn parse(line: &str) -> Result<Route, String> {
        let fields: Vec<&str> = line.split_whitespace().collect();
        if fields.len() < 3 || fields.len() > 5 {
            return Err(format!(
                "route line needs: name port path [ws|nows] [strip|keep]: {}",
                line
            ));
        }
        let name = fields[0].to_string();
        validate_name(&name)?;
        let port: u16 = fields[1]
            .parse()
            .map_err(|_| format!("invalid route port: {}", fields[1]))?;
        if port < ROUTE_MIN_PORT {
            return Err(format!(
                "route port must be {} or higher",
                ROUTE_MIN_PORT
            ));
        }
        let path = fields[2].to_string();
        validate_path(&path)?;
        let mut ws = true;
        let mut strip = true;
        for extra in &fields[3..] {
            match extra.to_ascii_lowercase().as_str() {
                "ws" | "true" | "yes" | "on" => ws = true,
                "nows" | "false" | "no" | "off" => ws = false,
                "strip" => strip = true,
                "keep" | "keep-prefix" | "keepprefix" => strip = false,
                _ => return Err(format!("unknown route option: {}", extra)),
            }
        }
        Ok(Route {
            name,
            port,
            path,
            ws,
            strip,
        })
    }

    pub fn line(&self) -> String {
        format!(
            "{} {} {} {} {}",
            self.name,
            self.port,
            self.path,
            if self.ws { "ws" } else { "nows" },
            if self.strip { "strip" } else { "keep" }
        )
    }
}

pub fn validate_name(name: &str) -> Result<(), String> {
    if name.is_empty() || name.len() > 32 {
        return Err("route name must be 1..32 characters".to_string());
    }
    if !name
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return Err("route name may contain letters, digits, dash and underscore only".to_string());
    }
    Ok(())
}

pub fn validate_path(path: &str) -> Result<(), String> {
    if !path.starts_with("/r/") || !path.ends_with('/') {
        return Err("route path must start with /r/ and end with /".to_string());
    }
    if path.len() > 128 || path.contains("..") || path.chars().any(|c| c.is_whitespace()) {
        return Err("route path contains invalid characters".to_string());
    }
    if !path
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'/' || b == b'-' || b == b'_' || b == b'.' || b == b'~')
    {
        return Err("route path may contain letters, digits, / . _ ~ - only".to_string());
    }
    if path == "/r/" {
        return Err("reserved route path".to_string());
    }
    Ok(())
}

#[derive(Clone, Debug)]
pub struct Config {
    pub config_path: PathBuf,
    pub listen: String,
    pub public_url: String,
    pub routes_file: PathBuf,
    pub portal_title: String,
    pub auth_user: String,
    pub auth_pass: String,
    pub api_port: u16,
    pub verbose: bool,
    pub routes: Vec<Route>,
}

impl Config {
    pub fn load(path: &Path) -> Result<Config, String> {
        let text = fs::read_to_string(path)
            .map_err(|error| format!("cannot read {}: {}", path.display(), error))?;
        let mut config = Config {
            config_path: path.to_path_buf(),
            listen: "0.0.0.0:18080".to_string(),
            public_url: String::new(),
            routes_file: PathBuf::from("/etc/sshkit/routes.conf"),
            portal_title: "sshkit".to_string(),
            auth_user: "admin".to_string(),
            auth_pass: String::new(),
            api_port: 18081,
            verbose: false,
            routes: Vec::new(),
        };

        for (number, raw) in text.lines().enumerate() {
            let line = raw.trim();
            if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
                continue;
            }
            let (key, value) = match line.split_once('=') {
                Some(pair) => (pair.0.trim(), pair.1.trim()),
                None => {
                    return Err(format!(
                        "{}:{}: expected key = value",
                        path.display(),
                        number + 1
                    ))
                }
            };
            let value = unquote(value);
            match key.to_ascii_lowercase().as_str() {
                "listen" => config.listen = value,
                "public_url" => config.public_url = value,
                "routes_file" => config.routes_file = PathBuf::from(value),
                "portal_title" => config.portal_title = value,
                "auth_user" => config.auth_user = value,
                "auth_pass" => config.auth_pass = value,
                "api_port" => {
                    config.api_port = value
                        .parse()
                        .map_err(|_| format!("invalid api_port: {}", value))?
                }
                "verbose" => config.verbose = parse_bool(&value),
                "max_conns" | "token_file" | "ssh_path" | "ssh_target" | "ssh_user"
                | "ssh_public_host" | "ssh_public_port" => {
                    eprintln!("sshkit: warning: obsolete config key '{}' ignored", key);
                }
                other => eprintln!("sshkit: warning: unknown config key '{}'", other),
            }
        }

        config.public_url = config.public_url.trim_end_matches('/').to_string();
        if config.public_url.is_empty() {
            config.public_url = format!("http://{}", config.listen);
        }
        if config.auth_user.is_empty() {
            config.auth_user = "admin".to_string();
        }
        if config.auth_pass.is_empty() {
            return Err("auth_pass must not be empty (Basic auth is required)".to_string());
        }
        if config.api_port < MIN_PORT {
            return Err(format!("api_port must be {} or higher", MIN_PORT));
        }
        validate_host_port(&config.listen)?;
        let listen_port = port_of(&config.listen)?;
        if listen_port < MIN_PORT {
            return Err(format!("listen port must be {} or higher", MIN_PORT));
        }
        if listen_port == config.api_port {
            return Err("api_port must differ from the router listen port".to_string());
        }

        config.routes = load_routes(&config.routes_file)?;
        Ok(config)
    }

    pub fn base_url(&self) -> &str {
        self.public_url.trim_end_matches('/')
    }

    pub fn api_url(&self) -> String {
        format!("{}/api/help", self.base_url())
    }

    /// Find a route and return the path that should be sent upstream.
    pub fn match_route(&self, path: &str) -> Option<(&Route, String)> {
        for route in &self.routes {
            if path == route.path {
                let upstream = if route.strip {
                    "/".to_string()
                } else {
                    path.to_string()
                };
                return Some((route, upstream));
            }
            if path.starts_with(&route.path) {
                let rest = &path[route.path.len()..];
                let upstream = if route.strip {
                    if rest.is_empty() {
                        "/".to_string()
                    } else {
                        format!("/{}", rest)
                    }
                } else {
                    path.to_string()
                };
                return Some((route, upstream));
            }
        }
        None
    }

    /// /r/name -> /r/name/ redirect target, if it exists.
    pub fn redirect_path(&self, path: &str) -> Option<String> {
        if path.ends_with('/') {
            return None;
        }
        let with_slash = format!("{}/", path);
        if self.routes.iter().any(|route| route.path == with_slash) {
            Some(with_slash)
        } else {
            None
        }
    }
}

fn unquote(value: &str) -> String {
    if value.len() >= 2
        && ((value.starts_with('"') && value.ends_with('"'))
            || (value.starts_with('\'') && value.ends_with('\'')))
    {
        value[1..value.len() - 1].to_string()
    } else {
        value.to_string()
    }
}

fn parse_bool(value: &str) -> bool {
    matches!(
        value.to_ascii_lowercase().as_str(),
        "1" | "true" | "yes" | "on"
    )
}

pub fn validate_host_port(value: &str) -> Result<(), String> {
    let port_text = if value.starts_with('[') {
        match value.rsplit_once("]:") {
            Some((_, port)) => port,
            None => return Err(format!("expected [host]:port, got {}", value)),
        }
    } else {
        match value.rsplit_once(':') {
            Some((_, port)) => port,
            None => return Err(format!("expected host:port, got {}", value)),
        }
    };
    let port: u16 = port_text
        .parse()
        .map_err(|_| format!("invalid port in {}", value))?;
    if port == 0 {
        return Err("port must not be zero".to_string());
    }
    Ok(())
}

pub fn port_of(value: &str) -> Result<u16, String> {
    validate_host_port(value)?;
    let port_text = if value.starts_with('[') {
        value
            .rsplit_once("]:")
            .map(|(_, port)| port)
            .ok_or_else(|| format!("invalid address: {}", value))?
    } else {
        value
            .rsplit_once(':')
            .map(|(_, port)| port)
            .ok_or_else(|| format!("invalid address: {}", value))?
    };
    port_text
        .parse()
        .map_err(|_| format!("invalid port in {}", value))
}

pub fn load_routes(path: &Path) -> Result<Vec<Route>, String> {
    let text = match fs::read_to_string(path) {
        Ok(value) => value,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(format!("cannot read {}: {}", path.display(), error)),
    };
    let mut routes: Vec<Route> = Vec::new();
    for (number, raw) in text.lines().enumerate() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        let route = Route::parse(line)
            .map_err(|error| format!("{}:{}: {}", path.display(), number + 1, error))?;
        if routes.iter().any(|item| item.name == route.name) {
            return Err(format!("duplicate route name: {}", route.name));
        }
        if routes.iter().any(|item| item.path == route.path) {
            return Err(format!("duplicate route path: {}", route.path));
        }
        routes.push(route);
    }
    routes.sort_by(|a, b| b.path.len().cmp(&a.path.len()).then(a.name.cmp(&b.name)));
    Ok(routes)
}

pub fn render_routes(routes: &[Route]) -> String {
    let mut out = String::from("# sshkit routes: name port path ws strip\n");
    for route in routes {
        out.push_str(&route.line());
        out.push('\n');
    }
    out
}

pub fn atomic_write(path: &Path, content: &[u8], mode: u32) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)?;
        }
    }
    let suffix = random_hex(6);
    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("sshkit");
    let tmp = path.with_file_name(format!(".{}.tmp.{}", file_name, suffix));
    {
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            file.set_permissions(fs::Permissions::from_mode(mode))?;
        }
        #[cfg(not(unix))]
        {
            let _ = mode;
        }
        file.write_all(content)?;
        file.flush()?;
        let _ = file.sync_all();
    }
    match fs::rename(&tmp, path) {
        Ok(()) => Ok(()),
        Err(error) => {
            let _ = fs::remove_file(&tmp);
            Err(error)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_config(route: Route) -> Config {
        Config {
            config_path: PathBuf::new(),
            listen: "0.0.0.0:18080".to_string(),
            public_url: "https://example.test".to_string(),
            routes_file: PathBuf::new(),
            portal_title: "sshkit".to_string(),
            auth_user: "admin".to_string(),
            auth_pass: "secret".to_string(),
            api_port: 18081,
            verbose: false,
            routes: vec![route],
        }
    }

    #[test]
    fn route_match() {
        let route = Route::parse("files 18082 /r/files/ ws strip").unwrap();
        assert_eq!(route.name, "files");
        assert_eq!(route.port, 18082);
        assert!(route.ws);
        assert!(route.strip);
        let config = test_config(route);
        assert_eq!(config.match_route("/r/files/").unwrap().1, "/");
        assert_eq!(config.match_route("/r/files/a/b").unwrap().1, "/a/b");
        assert_eq!(config.match_route("/r/other/").is_none(), true);
        assert_eq!(config.redirect_path("/r/files"), Some("/r/files/".to_string()));
    }

    #[test]
    fn bad_routes() {
        assert!(Route::parse("x 0 /r/x/").is_err());
        assert!(Route::parse("x 80 /x/").is_err());
        assert!(Route::parse("x 18080 /x/").is_err());
        assert!(Route::parse("x 18080 /r/x/ ws bad-option").is_err());
    }

    #[test]
    fn ports() {
        assert_eq!(port_of("0.0.0.0:18080").unwrap(), 18080);
        assert!(port_of("0.0.0.0:80").is_ok());
        assert!(port_of("bad").is_err());
    }
}
