// Self-contained portal page. No template engine, no asset files.

use crate::config::Config;
use crate::http::html_escape;

pub fn render(config: &Config) -> String {
    let title = html_escape(&config.portal_title);
    let public = html_escape(config.base_url());
    let ws = html_escape(&config.ws_url());
    let ssh_card = match config.ssh_url() {
        Some(url) => format!(
            "<div class=\"card ssh\"><span class=\"kicker\">SSH</span><span class=\"value\">{}</span><span class=\"hint\">OpenSSH, key authentication only</span></div>",
            html_escape(&url)
        ),
        None => "<div class=\"card ssh\"><span class=\"kicker\">SSH</span><span class=\"value\">ssh://user@host:22</span><span class=\"hint\">Use the link printed by setup.sh</span></div>".to_string(),
    };

    let mut cards = String::new();
    for route in &config.routes {
        let name = html_escape(&route.name);
        let path = html_escape(&route.path);
        let port = route.port;
        let ws_label = if route.ws { "WebSocket" } else { "HTTP" };
        let strip_label = if route.strip { "prefix stripped" } else { "prefix kept" };
        cards.push_str(&format!(
            "<a class=\"card route\" href=\"{path}\"><span class=\"kicker\">SERVICE</span><span class=\"name\">{name}</span><span class=\"meta\">127.0.0.1:{port} · {ws_label} · {strip_label}</span><span class=\"path\">{path}</span></a>"
        ));
    }
    if cards.is_empty() {
        cards.push_str(
            "<div class=\"empty\"><strong>No routes yet.</strong><br>From an SSH shell run:<br><code>sshkit route add files 8081</code><br>Then open <code>/r/files/</code>.</div>",
        );
    }

    let auth = if config.auth_pass.is_empty() {
        "open portal".to_string()
    } else {
        format!("Basic auth · user <code>{}</code>", html_escape(&config.auth_user))
    };

    format!(
        r#"<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<meta name="color-scheme" content="dark">
<title>{title}</title>
<style>
:root{{--bg:#0a0e13;--panel:#101821;--line:#1e2a38;--text:#e6edf3;--muted:#8b98a5;--blue:#4c9aff;--green:#3fb950}}
*{{box-sizing:border-box}}
body{{margin:0;font-family:ui-sans-serif,system-ui,-apple-system,"Segoe UI",Roboto,sans-serif;background:radial-gradient(1200px 600px at 20% -10%,#12233a 0%,var(--bg) 55%);color:var(--text);min-height:100vh}}
main{{max-width:1040px;margin:0 auto;padding:52px 20px 72px}}
header{{display:flex;align-items:center;gap:14px;margin-bottom:8px}}
.logo{{width:42px;height:42px;border-radius:12px;background:linear-gradient(135deg,#2f81f7,#1f9d6b);box-shadow:0 8px 30px #2f81f733}}
h1{{font-size:26px;line-height:1.1;margin:0;letter-spacing:-.02em}}
.sub{{color:var(--muted);font-size:15px;line-height:1.6;margin:4px 0 30px}}
.grid{{display:grid;grid-template-columns:repeat(auto-fill,minmax(250px,1fr));gap:14px}}
.card{{display:flex;flex-direction:column;gap:7px;padding:18px;border:1px solid var(--line);border-radius:16px;background:linear-gradient(180deg,#111a24,#0e151d);color:inherit;text-decoration:none;transition:border-color .15s,transform .15s}}
.card:hover{{border-color:#3d6ea8;transform:translateY(-2px)}}
.card.ssh{{grid-column:1/-1;background:linear-gradient(120deg,#10251c,#0e151d 60%);border-color:#1f5138}}
.kicker{{font-size:11px;letter-spacing:.12em;color:var(--muted);font-weight:700}}
.name{{font-size:18px;font-weight:650}}
.value{{font-family:ui-monospace,SFMono-Regular,Menlo,monospace;font-size:15px;color:#b7f7cf;overflow-wrap:anywhere}}
.meta,.hint{{color:var(--muted);font-size:13px;line-height:1.5}}
.path{{font-family:ui-monospace,SFMono-Regular,Menlo,monospace;font-size:12px;color:var(--blue)}}
.empty{{grid-column:1/-1;padding:26px;border:1px dashed #2a3a4c;border-radius:16px;color:var(--muted);line-height:1.9}}
code{{background:#0b1118;border:1px solid #1c2836;padding:2px 6px;border-radius:6px;color:#d7e3ee;font-size:13px}}
footer{{margin-top:38px;padding-top:18px;border-top:1px solid var(--line);color:#6f7d8b;font-size:13px;line-height:1.8}}
footer code{{font-size:12px}}
</style>
</head>
<body>
<main>
<header><div class="logo"></div><h1>{title}</h1></header>
<p class="sub">One public HTTPS port. SSH for control. Internal services by path.</p>
<div class="grid">
{ssh_card}
{cards}
</div>
<footer>
Public URL: <code>{public}</code><br>
SSH over WebSocket (fallback): <code>{ws}</code><br>
Portal: {auth} · routes are reloaded automatically when the config changes.
</footer>
</main>
</body>
</html>
"#
    )
}
