//! macOS dynamic system proxy synchronization and reachability diagnostics.
use std::process::Command;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ProxyStatus {
    /// macOS system proxy is enabled and its local TCP port is reachable.
    Active { url: String, addr: String },
    /// macOS system proxy is enabled, but the configured TCP port cannot be reached.
    Unreachable { addr: String },
    /// System proxy is disabled; process environment provides a proxy URL.
    EnvOnly { url: String, reachable: bool },
    /// No system proxy or proxy environment variable is active.
    None,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct ScutilProxy {
    pub http_enable: bool,
    pub http_host: String,
    pub http_port: u16,
    pub https_enable: bool,
    pub https_host: String,
    pub https_port: u16,
    pub socks_enable: bool,
    pub socks_host: String,
    pub socks_port: u16,
}

pub(crate) fn parse_scutil_proxy(raw: &str) -> ScutilProxy {
    let mut out = ScutilProxy::default();
    for line in raw.lines() {
        let mut parts = line.split_whitespace();
        let Some(key) = parts.next() else { continue };
        let Some(":") = parts.next() else { continue };
        let Some(val) = parts.next() else { continue };
        match key {
            "HTTPEnable" => out.http_enable = val == "1",
            "HTTPProxy" => out.http_host = val.to_owned(),
            "HTTPPort" => out.http_port = val.parse().unwrap_or(0),
            "HTTPSEnable" => out.https_enable = val == "1",
            "HTTPSProxy" => out.https_host = val.to_owned(),
            "HTTPSPort" => out.https_port = val.parse().unwrap_or(0),
            "SOCKSEnable" => out.socks_enable = val == "1",
            "SOCKSProxy" => out.socks_host = val.to_owned(),
            "SOCKSPort" => out.socks_port = val.parse().unwrap_or(0),
            _ => {}
        }
    }
    out
}

pub(crate) fn parse_proxy_url_host_port(url: &str) -> Option<(String, u16)> {
    let trimmed = url.trim();
    if trimmed.is_empty() {
        return None;
    }
    let rest = trimmed
        .split_once("://")
        .map(|(_, r)| r)
        .unwrap_or(trimmed);
    let authority = rest.split('/').next()?;
    let host_port = authority.rsplit('@').next()?;
    if let Some(bracket_end) = host_port.strip_prefix('[').and_then(|s| s.find(']')) {
        let host = &host_port[1..1 + bracket_end];
        let port_str = host_port[2 + bracket_end..].strip_prefix(':')?;
        let port: u16 = port_str.parse().ok()?;
        if host.is_empty() || port == 0 {
            return None;
        }
        return Some((host.to_owned(), port));
    }
    let (host, port_str) = host_port.rsplit_once(':')?;
    let port: u16 = port_str.parse().ok()?;
    if host.is_empty() || port == 0 {
        return None;
    }
    Some((host.to_owned(), port))
}

#[cfg(target_os = "macos")]
fn tcp_reachable(host: &str, port: u16) -> bool {
    use std::net::{TcpStream, ToSocketAddrs};
    use std::time::Duration;
    if host.is_empty() || port == 0 {
        return false;
    }
    let Ok(addrs) = (host, port).to_socket_addrs() else {
        return false;
    };
    for addr in addrs {
        if TcpStream::connect_timeout(&addr, Duration::from_millis(400)).is_ok() {
            return true;
        }
    }
    false
}

#[cfg(target_os = "macos")]
const PROXY_KEYS: [&str; 6] = [
    "HTTP_PROXY",
    "http_proxy",
    "HTTPS_PROXY",
    "https_proxy",
    "ALL_PROXY",
    "all_proxy",
];

#[cfg(target_os = "macos")]
const NO_PROXY_VAL: &str =
    "localhost,127.0.0.1,::1,10.0.0.0/8,172.16.0.0/12,192.168.0.0/16,*.local";

#[cfg(target_os = "macos")]
fn read_env_proxy() -> Option<String> {
    for key in [
        "HTTPS_PROXY",
        "https_proxy",
        "HTTP_PROXY",
        "http_proxy",
        "ALL_PROXY",
        "all_proxy",
    ] {
        if let Ok(val) = std::env::var(key) {
            let trimmed = val.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_owned());
            }
        }
    }
    None
}

#[cfg(target_os = "macos")]
pub fn detect() -> ProxyStatus {
    let raw = Command::new("/usr/sbin/scutil")
        .arg("--proxy")
        .output()
        .ok()
        .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
        .unwrap_or_default();
    let cfg = parse_scutil_proxy(&raw);

    // Priority: HTTPS -> HTTP -> SOCKS5 (prefer HTTP CONNECT URL for broad CLI compatibility)
    let candidates = [
        (cfg.https_enable, cfg.https_host.as_str(), cfg.https_port, "http"),
        (cfg.http_enable, cfg.http_host.as_str(), cfg.http_port, "http"),
        (cfg.socks_enable, cfg.socks_host.as_str(), cfg.socks_port, "socks5"),
    ];

    let mut first_unreachable: Option<String> = None;
    for (enabled, host, port, scheme) in candidates {
        if !enabled || host.is_empty() || port == 0 {
            continue;
        }
        let addr = format!("{host}:{port}");
        if tcp_reachable(host, port) {
            let url = format!("{scheme}://{addr}");
            return ProxyStatus::Active { url, addr };
        }
        if first_unreachable.is_none() {
            first_unreachable = Some(addr);
        }
    }

    if let Some(addr) = first_unreachable {
        return ProxyStatus::Unreachable { addr };
    }

    if let Some(url) = read_env_proxy() {
        let reachable = parse_proxy_url_host_port(&url)
            .map(|(h, p)| tcp_reachable(&h, p))
            .unwrap_or(false);
        return ProxyStatus::EnvOnly { url, reachable };
    }

    ProxyStatus::None
}

#[cfg(not(target_os = "macos"))]
pub fn detect() -> ProxyStatus {
    ProxyStatus::None
}

#[cfg(target_os = "macos")]
fn enriched_path() -> String {
    let mut parts: Vec<String> = Vec::new();
    let mut push_unique = |item: String| {
        if !item.is_empty() && !parts.iter().any(|p| p == &item) {
            parts.push(item);
        }
    };
    if let Some(cur) = std::env::var_os("PATH") {
        for p in std::env::split_paths(&cur) {
            push_unique(p.to_string_lossy().into_owned());
        }
    }
    push_unique("/usr/local/bin".into());
    push_unique("/opt/homebrew/bin".into());
    if let Some(home) = std::env::var_os("HOME") {
        let h = std::path::PathBuf::from(home);
        push_unique(h.join(".local/bin").to_string_lossy().into_owned());
        push_unique(h.join(".agy/bin").to_string_lossy().into_owned());
    }
    push_unique("/usr/bin".into());
    push_unique("/bin".into());
    push_unique("/usr/sbin".into());
    push_unique("/sbin".into());
    parts.join(":")
}

#[cfg(target_os = "macos")]
pub(crate) fn apply_child_env(cmd: &mut Command) {
    cmd.env("PATH", enriched_path());
    match detect() {
        ProxyStatus::Active { url, .. } => {
            for k in PROXY_KEYS {
                cmd.env(k, &url);
            }
            cmd.env("NO_PROXY", NO_PROXY_VAL);
            cmd.env("no_proxy", NO_PROXY_VAL);
        }
        ProxyStatus::EnvOnly { url, reachable: true } => {
            for k in PROXY_KEYS {
                cmd.env(k, &url);
            }
            cmd.env("NO_PROXY", NO_PROXY_VAL);
            cmd.env("no_proxy", NO_PROXY_VAL);
        }
        ProxyStatus::Unreachable { .. }
        | ProxyStatus::EnvOnly { reachable: false, .. }
        | ProxyStatus::None => {
            for k in PROXY_KEYS {
                cmd.env_remove(k);
            }
        }
    }
}

#[cfg(not(target_os = "macos"))]
pub(crate) fn apply_child_env(_cmd: &mut Command) {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_scutil_http_and_https() {
        let sample = r#"
<dictionary> {
  ExceptionsList : <array> {
    0 : 127.0.0.1
  }
  HTTPEnable : 1
  HTTPPort : 7897
  HTTPProxy : 127.0.0.1
  HTTPSEnable : 1
  HTTPSPort : 7897
  HTTPSProxy : 127.0.0.1
  SOCKSEnable : 1
  SOCKSPort : 7898
  SOCKSProxy : 127.0.0.1
}
"#;
        let cfg = parse_scutil_proxy(sample);
        assert!(cfg.http_enable);
        assert_eq!(cfg.http_host, "127.0.0.1");
        assert_eq!(cfg.http_port, 7897);
        assert!(cfg.https_enable);
        assert_eq!(cfg.https_host, "127.0.0.1");
        assert_eq!(cfg.https_port, 7897);
        assert!(cfg.socks_enable);
        assert_eq!(cfg.socks_port, 7898);
    }

    #[test]
    fn parse_scutil_socks_only_and_disabled() {
        let socks_only = "HTTPEnable : 0\nHTTPSEnable : 0\nSOCKSEnable : 1\nSOCKSProxy : 127.0.0.1\nSOCKSPort : 1082\n";
        let cfg = parse_scutil_proxy(socks_only);
        assert!(!cfg.http_enable);
        assert!(!cfg.https_enable);
        assert!(cfg.socks_enable);
        assert_eq!(cfg.socks_host, "127.0.0.1");
        assert_eq!(cfg.socks_port, 1082);

        let disabled = "HTTPEnable : 0\nHTTPSEnable : 0\nSOCKSEnable : 0\n";
        let off = parse_scutil_proxy(disabled);
        assert!(!off.http_enable && !off.https_enable && !off.socks_enable);
    }

    #[test]
    fn parse_scutil_malformed_text_is_safe() {
        let junk = "not a dict\nHTTPPort : abc\nHTTPEnable :\n: 123\n";
        let cfg = parse_scutil_proxy(junk);
        assert!(!cfg.http_enable);
        assert_eq!(cfg.http_port, 0);
        assert!(cfg.http_host.is_empty());
    }

    #[test]
    fn parse_proxy_url_extracts_host_and_port() {
        assert_eq!(
            parse_proxy_url_host_port("http://127.0.0.1:7897"),
            Some(("127.0.0.1".into(), 7897))
        );
        assert_eq!(
            parse_proxy_url_host_port("socks5://user:pass@localhost:1082/path"),
            Some(("localhost".into(), 1082))
        );
        assert_eq!(
            parse_proxy_url_host_port("http://[::1]:7890"),
            Some(("::1".into(), 7890))
        );
        assert_eq!(parse_proxy_url_host_port("http://127.0.0.1"), None);
        assert_eq!(parse_proxy_url_host_port(""), None);
    }
}
