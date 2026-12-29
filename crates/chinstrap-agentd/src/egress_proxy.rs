//! Host-enforced HTTP/CONNECT egress allowlist proxy with per-sandbox auth and SSRF defense.

use crate::registry::SandboxRegistry;
use anyhow::{Context, Result};
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use base64::Engine;
use serde::Deserialize;
use std::collections::HashMap;
use std::fmt;
use std::net::{IpAddr, SocketAddr};
use std::path::Path;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio_util::sync::CancellationToken;
use tracing::{debug, info, warn};

/// Default system-wide egress policy configuration path inside the OS image.
pub const DEFAULT_SYSTEM_EGRESS_CONFIG: &str = "/usr/share/chinstrap/egress.default.toml";

/// Default egress profile applied when a sandbox does not specify one.
pub const DEFAULT_EGRESS_PROFILE: &str = "dev-default";

/// Embedded fallback copy of `egress.default.toml`.
pub const EMBEDDED_DEFAULT_EGRESS_TOML: &str =
    include_str!("../../../system_files/usr/share/chinstrap/egress.default.toml");

/// Maximum HTTP request header size accepted from a proxy client (64 KiB).
const MAX_HEADER_BYTES: usize = 64 * 1024;

/// Timeout for dialing upstream targets.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// Policy enforcement mode for an egress profile.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EgressMode {
    /// Only allow hosts matching `allow_domains` (and never private/loopback IPs).
    Allowlist,
    /// Deny all external hosts.
    DenyAll,
    /// Allow all public hosts while blocking RFC1918/loopback/link-local SSRF targets.
    AllowPublic,
}

/// Definition of a single named egress policy profile.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct EgressProfile {
    pub mode: EgressMode,
    #[serde(default)]
    pub allow_domains: Vec<String>,
}

/// Loaded collection of named egress profiles.
#[derive(Debug, Clone, Deserialize)]
pub struct EgressConfig {
    pub profiles: HashMap<String, EgressProfile>,
}

impl EgressConfig {
    /// Parse an [`EgressConfig`] from a TOML string.
    pub fn from_toml_str(raw: &str) -> Result<Self> {
        toml::from_str(raw).context("failed to parse egress policy TOML")
    }

    /// Load egress config from `$XDG_CONFIG_HOME/chinstrap/egress.toml`, falling back to
    /// `/usr/share/chinstrap/egress.default.toml` and then the embedded default.
    pub fn load(config_dir: Option<&Path>, system_path: &Path) -> Self {
        if let Some(dir) = config_dir {
            let user_path = dir.join("chinstrap").join("egress.toml");
            if user_path.is_file() {
                match std::fs::read_to_string(&user_path)
                    .map_err(anyhow::Error::from)
                    .and_then(|s| Self::from_toml_str(&s))
                {
                    Ok(cfg) => {
                        info!(path = %user_path.display(), "loaded user egress policy config");
                        return cfg;
                    }
                    Err(err) => {
                        warn!(
                            path = %user_path.display(),
                            error = %err,
                            "invalid user egress config; falling back to defaults"
                        );
                    }
                }
            }
        }

        if system_path.is_file() {
            match std::fs::read_to_string(system_path)
                .map_err(anyhow::Error::from)
                .and_then(|s| Self::from_toml_str(&s))
            {
                Ok(cfg) => {
                    info!(path = %system_path.display(), "loaded system egress policy config");
                    return cfg;
                }
                Err(err) => {
                    warn!(
                        path = %system_path.display(),
                        error = %err,
                        "invalid system egress config; falling back to embedded defaults"
                    );
                }
            }
        }

        Self::from_toml_str(EMBEDDED_DEFAULT_EGRESS_TOML)
            .expect("embedded egress.default.toml must be valid TOML")
    }

    pub fn profile(&self, name: &str) -> Option<&EgressProfile> {
        self.profiles.get(name)
    }
}

/// Structured reason why an egress request was denied.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EgressBlockReason {
    UnknownProfile(String),
    OfflineMode,
    DomainNotAllowed { profile: String, host: String },
    ForbiddenHostname(String),
    ForbiddenIp(IpAddr),
    DnsFailed(String),
}

impl fmt::Display for EgressBlockReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            EgressBlockReason::UnknownProfile(p) => write!(f, "unknown egress profile '{p}'"),
            EgressBlockReason::OfflineMode => f.write_str("egress denied by offline profile"),
            EgressBlockReason::DomainNotAllowed { profile, host } => {
                write!(
                    f,
                    "host '{host}' is not allowed by egress profile '{profile}'"
                )
            }
            EgressBlockReason::ForbiddenHostname(host) => {
                write!(f, "host '{host}' is forbidden (loopback/internal)")
            }
            EgressBlockReason::ForbiddenIp(ip) => {
                write!(
                    f,
                    "destination IP {ip} is forbidden (private/loopback/link-local)"
                )
            }
            EgressBlockReason::DnsFailed(msg) => {
                write!(f, "DNS resolution failed: {msg}")
            }
        }
    }
}

/// Match a host against an exact or `*.domain` wildcard pattern (case-insensitive).
///
/// `*.github.com` matches `api.github.com` and `a.b.github.com`, but does **not**
/// match bare `github.com` or `evilgithub.com`.
pub fn domain_matches(pattern: &str, host: &str) -> bool {
    let pat = pattern.trim().trim_end_matches('.').to_ascii_lowercase();
    let h = host
        .trim()
        .trim_start_matches('[')
        .trim_end_matches(']')
        .trim_end_matches('.')
        .to_ascii_lowercase();

    if pat.is_empty() || h.is_empty() {
        return false;
    }

    if let Some(suffix) = pat.strip_prefix("*.") {
        if suffix.is_empty() {
            return false;
        }
        h.len() > suffix.len() + 1
            && h.ends_with(suffix)
            && h.as_bytes()[h.len() - suffix.len() - 1] == b'.'
    } else {
        h == pat
    }
}

/// Return `true` if `ip` is loopback, RFC1918 private, link-local, unspecified,
/// ULA (`fc00::/7`), multicast, broadcast, or an IPv4-mapped IPv6 equivalent.
pub fn is_forbidden_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            let octets = v4.octets();
            v4.is_unspecified()
                || v4.is_loopback()
                || v4.is_private()
                || v4.is_link_local()
                || v4.is_multicast()
                || v4.is_broadcast()
                || octets[0] == 0
        }
        IpAddr::V6(v6) => {
            if let Some(v4) = v6.to_ipv4_mapped() {
                return is_forbidden_ip(IpAddr::V4(v4));
            }
            let seg0 = v6.segments()[0];
            let is_unique_local = (seg0 & 0xfe00) == 0xfc00;
            let is_unicast_link_local = (seg0 & 0xffc0) == 0xfe80;
            v6.is_unspecified()
                || v6.is_loopback()
                || v6.is_multicast()
                || is_unique_local
                || is_unicast_link_local
        }
    }
}

/// Return `true` if `host` refers to localhost or the guest-to-host internal alias.
pub fn is_forbidden_hostname(host: &str) -> bool {
    let h = host
        .trim()
        .trim_start_matches('[')
        .trim_end_matches(']')
        .trim_end_matches('.')
        .to_ascii_lowercase();
    h == "localhost" || h.ends_with(".localhost") || h == "host.containers.internal"
}

/// Check policy rules for a host without performing DNS resolution.
pub fn check_host_policy(
    config: &EgressConfig,
    profile_name: &str,
    host: &str,
) -> std::result::Result<(), EgressBlockReason> {
    let Some(profile) = config.profile(profile_name) else {
        return Err(EgressBlockReason::UnknownProfile(profile_name.to_string()));
    };

    match profile.mode {
        EgressMode::DenyAll => return Err(EgressBlockReason::OfflineMode),
        EgressMode::Allowlist => {
            if !profile
                .allow_domains
                .iter()
                .any(|p| domain_matches(p, host))
            {
                return Err(EgressBlockReason::DomainNotAllowed {
                    profile: profile_name.to_string(),
                    host: host.to_string(),
                });
            }
        }
        EgressMode::AllowPublic => {}
    }

    if is_forbidden_hostname(host) {
        return Err(EgressBlockReason::ForbiddenHostname(host.to_string()));
    }

    let unbracketed = host.trim_start_matches('[').trim_end_matches(']');
    if let Ok(ip) = unbracketed.parse::<IpAddr>() {
        if is_forbidden_ip(ip) {
            return Err(EgressBlockReason::ForbiddenIp(ip));
        }
    }

    Ok(())
}

/// Validate host against the egress policy, resolve DNS, reject any private/loopback IP,
/// and return a concrete [`SocketAddr`] to dial directly (preventing DNS rebinding).
pub async fn resolve_and_validate_target(
    config: &EgressConfig,
    profile_name: &str,
    host: &str,
    port: u16,
) -> std::result::Result<SocketAddr, EgressBlockReason> {
    check_host_policy(config, profile_name, host)?;

    let unbracketed = host.trim_start_matches('[').trim_end_matches(']');
    if let Ok(ip) = unbracketed.parse::<IpAddr>() {
        if is_forbidden_ip(ip) {
            return Err(EgressBlockReason::ForbiddenIp(ip));
        }
        return Ok(SocketAddr::new(ip, port));
    }

    let resolved: Vec<SocketAddr> = tokio::net::lookup_host((unbracketed, port))
        .await
        .map_err(|e| EgressBlockReason::DnsFailed(e.to_string()))?
        .collect();

    if resolved.is_empty() {
        return Err(EgressBlockReason::DnsFailed(format!(
            "no addresses returned for {host}"
        )));
    }

    // Fail closed if ANY resolved IP points to a private/loopback/link-local target.
    for addr in &resolved {
        if is_forbidden_ip(addr.ip()) {
            return Err(EgressBlockReason::ForbiddenIp(addr.ip()));
        }
    }

    Ok(resolved[0])
}

/// Extract a sandbox bearer token from `Proxy-Authorization` (`Basic` or `Bearer`).
pub fn extract_proxy_token(headers: &[(String, String)]) -> Option<String> {
    let raw = headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("proxy-authorization"))
        .map(|(_, v)| v.trim())?;

    if let Some(bearer) = raw
        .strip_prefix("Bearer ")
        .or_else(|| raw.strip_prefix("bearer "))
    {
        let tok = bearer.trim();
        return if tok.is_empty() {
            None
        } else {
            Some(tok.to_string())
        };
    }

    if let Some(b64) = raw
        .strip_prefix("Basic ")
        .or_else(|| raw.strip_prefix("basic "))
    {
        let decoded = BASE64_STANDARD.decode(b64.trim()).ok()?;
        let creds = String::from_utf8(decoded).ok()?;
        let tok = match creds.split_once(':') {
            Some((_user, pass)) => pass.trim(),
            None => creds.trim(),
        };
        return if tok.is_empty() {
            None
        } else {
            Some(tok.to_string())
        };
    }

    None
}

/// Bind the async HTTP/CONNECT egress allowlist proxy and return its bound address + task future.
pub async fn bind_egress_proxy(
    bind_addr: SocketAddr,
    registry: SandboxRegistry,
    config: EgressConfig,
    ct: CancellationToken,
) -> Result<(
    SocketAddr,
    impl std::future::Future<Output = Result<()>> + Send,
)> {
    let listener = TcpListener::bind(bind_addr)
        .await
        .with_context(|| format!("failed to bind egress proxy on {bind_addr}"))?;
    let local_addr = listener.local_addr()?;
    let config = std::sync::Arc::new(config);

    let serve_fut = async move {
        info!(bind = %local_addr, "egress allowlist proxy listening");
        loop {
            tokio::select! {
                accept_res = listener.accept() => {
                    match accept_res {
                        Ok((stream, peer)) => {
                            let reg = registry.clone();
                            let cfg = std::sync::Arc::clone(&config);
                            tokio::spawn(async move {
                                if let Err(err) = handle_proxy_client(stream, reg, cfg).await {
                                    debug!(peer = %peer, error = %err, "egress proxy connection ended");
                                }
                            });
                        }
                        Err(err) => {
                            warn!(error = %err, "failed to accept egress proxy connection");
                        }
                    }
                }
                () = ct.cancelled() => {
                    info!("shutting down egress allowlist proxy");
                    break;
                }
            }
        }
        Ok(())
    };

    Ok((local_addr, serve_fut))
}

struct ParsedRequestHead {
    method: String,
    target: String,
    version: String,
    headers: Vec<(String, String)>,
    leftover: Vec<u8>,
}

async fn read_request_head(stream: &mut TcpStream) -> Result<Option<ParsedRequestHead>> {
    let mut buf = Vec::with_capacity(1024);
    let mut chunk = [0u8; 4096];

    let header_end = loop {
        if let Some(pos) = find_header_end(&buf) {
            break pos;
        }
        if buf.len() >= MAX_HEADER_BYTES {
            anyhow::bail!("request headers exceeded {MAX_HEADER_BYTES} bytes");
        }
        let n = stream.read(&mut chunk).await?;
        if n == 0 {
            return Ok(None);
        }
        buf.extend_from_slice(&chunk[..n]);
    };

    let head_bytes = &buf[..header_end];
    let leftover = buf[header_end + 4..].to_vec();
    let head_str = std::str::from_utf8(head_bytes).context("non-UTF-8 HTTP request head")?;
    let mut lines = head_str.split("\r\n");
    let request_line = lines.next().context("empty HTTP request line")?;
    let mut parts = request_line.split_whitespace();
    let method = parts.next().context("missing HTTP method")?.to_string();
    let target = parts.next().context("missing HTTP target")?.to_string();
    let version = parts.next().unwrap_or("HTTP/1.1").to_string();

    let mut headers = Vec::new();
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            headers.push((k.trim().to_string(), v.trim().to_string()));
        }
    }

    Ok(Some(ParsedRequestHead {
        method,
        target,
        version,
        headers,
        leftover,
    }))
}

fn find_header_end(buf: &[u8]) -> Option<usize> {
    buf.windows(4).position(|w| w == b"\r\n\r\n")
}

fn parse_connect_authority(target: &str) -> Result<(String, u16)> {
    if let Some(rest) = target.strip_prefix('[') {
        let (host, after) = rest
            .split_once(']')
            .context("malformed IPv6 CONNECT authority")?;
        let port_str = after
            .strip_prefix(':')
            .context("missing port in IPv6 CONNECT authority")?;
        let port = port_str.parse::<u16>().context("invalid CONNECT port")?;
        return Ok((host.to_string(), port));
    }
    let (host, port_str) = target
        .rsplit_once(':')
        .context("missing port in CONNECT authority")?;
    let port = port_str.parse::<u16>().context("invalid CONNECT port")?;
    Ok((host.to_string(), port))
}

fn parse_http_proxy_target(
    target: &str,
    headers: &[(String, String)],
) -> Result<(String, u16, String)> {
    if let Some(rest) = target.strip_prefix("http://") {
        let (authority, path) = match rest.find('/') {
            Some(idx) => (&rest[..idx], &rest[idx..]),
            None => (rest, "/"),
        };
        let (host, port) = if let Some(after_bracket) = authority.strip_prefix('[') {
            let (h, tail) = after_bracket
                .split_once(']')
                .context("malformed IPv6 URL host")?;
            let p = if let Some(ps) = tail.strip_prefix(':') {
                ps.parse::<u16>().context("invalid port in URL")?
            } else {
                80
            };
            (h.to_string(), p)
        } else if let Some((h, ps)) = authority.rsplit_once(':') {
            (
                h.to_string(),
                ps.parse::<u16>().context("invalid port in URL")?,
            )
        } else {
            (authority.to_string(), 80)
        };
        return Ok((host, port, path.to_string()));
    }

    if let Some(host_hdr) = headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("host"))
        .map(|(_, v)| v.as_str())
    {
        let (host, port) = if let Some(after_bracket) = host_hdr.strip_prefix('[') {
            let (h, tail) = after_bracket
                .split_once(']')
                .context("malformed IPv6 Host header")?;
            let p = if let Some(ps) = tail.strip_prefix(':') {
                ps.parse::<u16>().context("invalid port in Host header")?
            } else {
                80
            };
            (h.to_string(), p)
        } else if let Some((h, ps)) = host_hdr.rsplit_once(':') {
            (
                h.to_string(),
                ps.parse::<u16>().context("invalid port in Host header")?,
            )
        } else {
            (host_hdr.to_string(), 80)
        };
        let path = if target.starts_with('/') {
            target.to_string()
        } else {
            format!("/{target}")
        };
        return Ok((host, port, path));
    }

    anyhow::bail!("unsupported proxy target URI: {target}")
}

async fn send_error_response(
    stream: &mut TcpStream,
    status_line: &str,
    extra_header: Option<(&str, &str)>,
    body: &str,
) -> Result<()> {
    let mut resp = format!("HTTP/1.1 {status_line}\r\nContent-Type: text/plain\r\n");
    if let Some((k, v)) = extra_header {
        resp.push_str(&format!("{k}: {v}\r\n"));
    }
    resp.push_str(&format!(
        "Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    ));
    stream.write_all(resp.as_bytes()).await?;
    stream.flush().await?;
    Ok(())
}

async fn handle_proxy_client(
    mut client: TcpStream,
    registry: SandboxRegistry,
    config: std::sync::Arc<EgressConfig>,
) -> Result<()> {
    let Some(head) = read_request_head(&mut client).await? else {
        return Ok(());
    };

    let Some(token) = extract_proxy_token(&head.headers) else {
        send_error_response(
            &mut client,
            "407 Proxy Authentication Required",
            Some(("Proxy-Authenticate", "Basic realm=\"chinstrap-egress\"")),
            "Missing Proxy-Authorization header\n",
        )
        .await?;
        return Ok(());
    };

    let Some(sandbox) = registry.lookup_by_token(&token) else {
        send_error_response(
            &mut client,
            "407 Proxy Authentication Required",
            Some(("Proxy-Authenticate", "Basic realm=\"chinstrap-egress\"")),
            "Invalid or revoked sandbox token\n",
        )
        .await?;
        return Ok(());
    };

    let profile_name = sandbox
        .egress_profile
        .as_deref()
        .unwrap_or(DEFAULT_EGRESS_PROFILE);

    if head.method.eq_ignore_ascii_case("CONNECT") {
        let (host, port) = match parse_connect_authority(&head.target) {
            Ok(hp) => hp,
            Err(err) => {
                send_error_response(&mut client, "400 Bad Request", None, &format!("{err}\n"))
                    .await?;
                return Ok(());
            }
        };

        let target_addr =
            match resolve_and_validate_target(&config, profile_name, &host, port).await {
                Ok(addr) => addr,
                Err(reason) => {
                    let count = registry.record_blocked_egress(&sandbox.instance_id);
                    warn!(
                        instance_id = %sandbox.instance_id,
                        egress_profile = %profile_name,
                        method = "CONNECT",
                        target = %host,
                        port = port,
                        reason = %reason,
                        blocked_egress_count = count,
                        "blocked sandbox egress request"
                    );
                    send_error_response(&mut client, "403 Forbidden", None, &format!("{reason}\n"))
                        .await?;
                    return Ok(());
                }
            };

        let mut upstream =
            match tokio::time::timeout(CONNECT_TIMEOUT, TcpStream::connect(target_addr)).await {
                Ok(Ok(s)) => s,
                Ok(Err(err)) => {
                    send_error_response(
                        &mut client,
                        "502 Bad Gateway",
                        None,
                        &format!("upstream connect failed: {err}\n"),
                    )
                    .await?;
                    return Ok(());
                }
                Err(_) => {
                    send_error_response(
                        &mut client,
                        "504 Gateway Timeout",
                        None,
                        "upstream connect timed out\n",
                    )
                    .await?;
                    return Ok(());
                }
            };

        client
            .write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")
            .await?;
        client.flush().await?;

        if !head.leftover.is_empty() {
            upstream.write_all(&head.leftover).await?;
            upstream.flush().await?;
        }

        let _ = tokio::io::copy_bidirectional(&mut client, &mut upstream).await;
        return Ok(());
    }

    // Plain HTTP forward request.
    let (host, port, origin_path) = match parse_http_proxy_target(&head.target, &head.headers) {
        Ok(parsed) => parsed,
        Err(err) => {
            send_error_response(&mut client, "400 Bad Request", None, &format!("{err}\n")).await?;
            return Ok(());
        }
    };

    let target_addr = match resolve_and_validate_target(&config, profile_name, &host, port).await {
        Ok(addr) => addr,
        Err(reason) => {
            let count = registry.record_blocked_egress(&sandbox.instance_id);
            warn!(
                instance_id = %sandbox.instance_id,
                egress_profile = %profile_name,
                method = %head.method,
                target = %host,
                port = port,
                reason = %reason,
                blocked_egress_count = count,
                "blocked sandbox egress request"
            );
            send_error_response(&mut client, "403 Forbidden", None, &format!("{reason}\n")).await?;
            return Ok(());
        }
    };

    let mut upstream =
        match tokio::time::timeout(CONNECT_TIMEOUT, TcpStream::connect(target_addr)).await {
            Ok(Ok(s)) => s,
            Ok(Err(err)) => {
                send_error_response(
                    &mut client,
                    "502 Bad Gateway",
                    None,
                    &format!("upstream connect failed: {err}\n"),
                )
                .await?;
                return Ok(());
            }
            Err(_) => {
                send_error_response(
                    &mut client,
                    "504 Gateway Timeout",
                    None,
                    "upstream connect timed out\n",
                )
                .await?;
                return Ok(());
            }
        };

    let mut outbound = format!("{} {} {}\r\n", head.method, origin_path, head.version);
    for (k, v) in &head.headers {
        if k.eq_ignore_ascii_case("proxy-authorization")
            || k.eq_ignore_ascii_case("proxy-connection")
            || k.eq_ignore_ascii_case("connection")
        {
            continue;
        }
        outbound.push_str(&format!("{k}: {v}\r\n"));
    }
    outbound.push_str("Connection: close\r\n\r\n");

    upstream.write_all(outbound.as_bytes()).await?;
    if !head.leftover.is_empty() {
        upstream.write_all(&head.leftover).await?;
    }
    upstream.flush().await?;

    let _ = tokio::io::copy_bidirectional(&mut client, &mut upstream).await;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::registry::{SandboxKind, SandboxRegistration};

    fn default_config() -> EgressConfig {
        EgressConfig::from_toml_str(EMBEDDED_DEFAULT_EGRESS_TOML).unwrap()
    }

    #[test]
    fn embedded_egress_default_toml_is_valid() {
        let cfg = default_config();
        assert!(cfg.profile("dev-default").is_some());
        assert!(cfg.profile("offline").is_some());
        assert!(cfg.profile("permissive").is_some());
    }

    #[test]
    fn domain_matching_exact_and_wildcard() {
        assert!(domain_matches("github.com", "github.com"));
        assert!(domain_matches("github.com", "GITHUB.COM."));
        assert!(!domain_matches("github.com", "api.github.com"));

        assert!(domain_matches("*.github.com", "api.github.com"));
        assert!(domain_matches("*.github.com", "a.b.github.com"));
        assert!(!domain_matches("*.github.com", "github.com"));
        assert!(!domain_matches("*.github.com", "evilgithub.com"));
        assert!(!domain_matches(
            "*.githubusercontent.com",
            "notgithubusercontent.com"
        ));
    }

    #[test]
    fn ssrf_blocks_private_loopback_link_local_and_v4_mapped_v6() {
        let blocked = [
            "127.0.0.1",
            "127.0.0.2",
            "10.0.0.1",
            "172.16.0.1",
            "172.31.255.254",
            "192.168.1.1",
            "169.254.169.254",
            "0.0.0.0",
            "::1",
            "::",
            "fc00::1",
            "fd12:3456::1",
            "fe80::1",
            "::ffff:127.0.0.1",
            "::ffff:10.0.0.5",
            "::ffff:169.254.1.2",
        ];
        for s in blocked {
            let ip: IpAddr = s.parse().unwrap();
            assert!(is_forbidden_ip(ip), "expected {ip} to be forbidden");
        }

        let allowed = ["1.1.1.1", "8.8.8.8", "140.82.121.4", "2606:4700:4700::1111"];
        for s in allowed {
            let ip: IpAddr = s.parse().unwrap();
            assert!(!is_forbidden_ip(ip), "expected {ip} to be allowed");
        }
    }

    #[test]
    fn policy_enforces_dev_default_offline_and_permissive() {
        let cfg = default_config();

        assert!(check_host_policy(&cfg, "dev-default", "github.com").is_ok());
        assert!(check_host_policy(&cfg, "dev-default", "api.github.com").is_ok());
        assert!(check_host_policy(&cfg, "dev-default", "raw.githubusercontent.com").is_ok());
        assert!(check_host_policy(&cfg, "dev-default", "crates.io").is_ok());
        assert!(check_host_policy(&cfg, "dev-default", "api.anthropic.com").is_ok());
        assert!(matches!(
            check_host_policy(&cfg, "dev-default", "example.com"),
            Err(EgressBlockReason::DomainNotAllowed { .. })
        ));

        assert!(matches!(
            check_host_policy(&cfg, "offline", "github.com"),
            Err(EgressBlockReason::OfflineMode)
        ));

        assert!(check_host_policy(&cfg, "permissive", "example.com").is_ok());
        assert!(matches!(
            check_host_policy(&cfg, "permissive", "localhost"),
            Err(EgressBlockReason::ForbiddenHostname(_))
        ));
        assert!(matches!(
            check_host_policy(&cfg, "permissive", "host.containers.internal"),
            Err(EgressBlockReason::ForbiddenHostname(_))
        ));
        assert!(matches!(
            check_host_policy(&cfg, "permissive", "127.0.0.1"),
            Err(EgressBlockReason::ForbiddenIp(_))
        ));
        assert!(matches!(
            check_host_policy(&cfg, "permissive", "192.168.1.10"),
            Err(EgressBlockReason::ForbiddenIp(_))
        ));
        assert!(matches!(
            check_host_policy(&cfg, "unknown", "github.com"),
            Err(EgressBlockReason::UnknownProfile(_))
        ));
    }

    #[tokio::test]
    async fn proxy_rejects_unauth_blocks_disallowed_and_counts_blocked_egress() {
        let registry = SandboxRegistry::new();
        let dev_token = registry
            .register(SandboxRegistration {
                instance_id: "sb-dev".into(),
                kind: SandboxKind::Agent,
                app_id: None,
                image: "img:1".into(),
                workspace: None,
                container_name: None,
                pid: None,
                egress_profile: Some("dev-default".into()),
            })
            .unwrap();
        let offline_token = registry
            .register(SandboxRegistration {
                instance_id: "sb-off".into(),
                kind: SandboxKind::Agent,
                app_id: None,
                image: "img:2".into(),
                workspace: None,
                container_name: None,
                pid: None,
                egress_profile: Some("offline".into()),
            })
            .unwrap();
        let perm_token = registry
            .register(SandboxRegistration {
                instance_id: "sb-perm".into(),
                kind: SandboxKind::Agent,
                app_id: None,
                image: "img:3".into(),
                workspace: None,
                container_name: None,
                pid: None,
                egress_profile: Some("permissive".into()),
            })
            .unwrap();

        let ct = CancellationToken::new();
        let (addr, fut) = bind_egress_proxy(
            "127.0.0.1:0".parse().unwrap(),
            registry.clone(),
            default_config(),
            ct.clone(),
        )
        .await
        .unwrap();
        let task = tokio::spawn(fut);

        async fn send_raw(addr: SocketAddr, req: &str) -> String {
            let mut s = TcpStream::connect(addr).await.unwrap();
            s.write_all(req.as_bytes()).await.unwrap();
            s.flush().await.unwrap();
            let mut out = String::new();
            s.read_to_string(&mut out).await.unwrap();
            out
        }

        // 1. Missing Proxy-Authorization -> 407
        let r1 = send_raw(
            addr,
            "CONNECT github.com:443 HTTP/1.1\r\nHost: github.com:443\r\n\r\n",
        )
        .await;
        assert!(r1.starts_with("HTTP/1.1 407 "), "got: {r1}");

        // 2. Disallowed domain under dev-default -> 403 + counter incremented
        let dev_b64 = BASE64_STANDARD.encode(format!("chinstrap:{dev_token}"));
        let r2 = send_raw(
            addr,
            &format!(
                "CONNECT evil.example.com:443 HTTP/1.1\r\nHost: evil.example.com:443\r\nProxy-Authorization: Basic {dev_b64}\r\n\r\n"
            ),
        )
        .await;
        assert!(r2.starts_with("HTTP/1.1 403 "), "got: {r2}");
        assert_eq!(
            registry
                .lookup_by_token(&dev_token)
                .unwrap()
                .blocked_egress_count,
            1
        );

        // 3. Offline profile blocks even github.com -> 403
        let off_b64 = BASE64_STANDARD.encode(format!("chinstrap:{offline_token}"));
        let r3 = send_raw(
            addr,
            &format!(
                "CONNECT github.com:443 HTTP/1.1\r\nHost: github.com:443\r\nProxy-Authorization: Basic {off_b64}\r\n\r\n"
            ),
        )
        .await;
        assert!(r3.starts_with("HTTP/1.1 403 "), "got: {r3}");
        assert_eq!(
            registry
                .lookup_by_token(&offline_token)
                .unwrap()
                .blocked_egress_count,
            1
        );

        // 4. Permissive profile blocks loopback SSRF -> 403
        let perm_b64 = BASE64_STANDARD.encode(format!("chinstrap:{perm_token}"));
        let r4 = send_raw(
            addr,
            &format!(
                "GET http://127.0.0.1:8080/v1/models HTTP/1.1\r\nHost: 127.0.0.1:8080\r\nProxy-Authorization: Basic {perm_b64}\r\n\r\n"
            ),
        )
        .await;
        assert!(r4.starts_with("HTTP/1.1 403 "), "got: {r4}");
        assert_eq!(
            registry
                .lookup_by_token(&perm_token)
                .unwrap()
                .blocked_egress_count,
            1
        );

        // 5. Permissive profile blocks RFC1918 SSRF -> 403
        let r5 = send_raw(
            addr,
            &format!(
                "CONNECT 10.0.0.1:22 HTTP/1.1\r\nHost: 10.0.0.1:22\r\nProxy-Authorization: Basic {perm_b64}\r\n\r\n"
            ),
        )
        .await;
        assert!(r5.starts_with("HTTP/1.1 403 "), "got: {r5}");
        assert_eq!(
            registry
                .lookup_by_token(&perm_token)
                .unwrap()
                .blocked_egress_count,
            2
        );

        ct.cancel();
        let _ = task.await;
    }
}
