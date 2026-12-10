//! Shared URL host extraction, IP routability classification, and DNS-pinning helpers.

use crate::security::AutonomyLevel;
use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};

/// Strip optional IPv6 `[...]` brackets from a host token.
pub(super) fn strip_ipv6_brackets(raw_host: &str) -> &str {
    raw_host
        .strip_prefix('[')
        .and_then(|rest| rest.strip_suffix(']'))
        .unwrap_or(raw_host)
}

/// Extract and normalize the host of an `http` or `https` URL while refusing embedded userinfo.
pub(crate) fn extract_host(url: &str) -> anyhow::Result<String> {
    let parsed = reqwest::Url::parse(url).map_err(|err| anyhow::anyhow!("Invalid URL: {err}"))?;
    if !matches!(parsed.scheme(), "http" | "https") {
        anyhow::bail!("Only http:// and https:// URLs are allowed");
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        anyhow::bail!("URL userinfo is not allowed");
    }
    let normalized = parsed
        .host_str()
        .map(|raw| strip_ipv6_brackets(raw).trim_end_matches('.').to_ascii_lowercase())
        .unwrap_or_default();
    if normalized.is_empty() {
        anyhow::bail!("URL must include a valid host");
    }
    Ok(normalized)
}

/// Return `true` when the active per-call autonomy context is `Full`.
#[must_use]
pub(crate) fn call_is_full() -> bool {
    crate::tools::effective_autonomy::current() == Some(AutonomyLevel::Full)
}

/// Return `true` for addresses refused at every autonomy level (unspecified or multicast).
#[must_use]
pub(crate) const fn is_unroutable_ip(addr: IpAddr) -> bool {
    addr.is_unspecified() || addr.is_multicast()
}

/// Return `true` when `host` parses as an unspecified or multicast IP literal.
#[must_use]
pub(crate) fn is_unroutable_host(host: &str) -> bool {
    strip_ipv6_brackets(host).parse::<IpAddr>().is_ok_and(is_unroutable_ip)
}

/// Return `true` when `host` names or resolves to a loopback, private, link-local, or reserved destination.
#[must_use]
pub(crate) fn is_private_or_local_host(host: &str) -> bool {
    let bare = strip_ipv6_brackets(host);
    let ends_with_local_tld = bare.rsplit('.').next() == Some("local");
    if bare == "localhost" || bare.ends_with(".localhost") || ends_with_local_tld {
        return true;
    }

    if let Ok(parsed_ip) = bare.parse::<IpAddr>() {
        return is_non_global_ip(parsed_ip);
    }
    if let Some(legacy_v4) = decode_legacy_ipv4_literal(bare) {
        return ipv4_is_non_global(legacy_v4);
    }

    resolves_to_non_global(host)
}

/// Return `true` when any DNS record for `host` points to a non-global IP address.
#[must_use]
pub(crate) fn resolves_to_non_global(host: &str) -> bool {
    resolve_host_ips(host).into_iter().any(is_non_global_ip)
}

/// Return `true` when `addr` is not globally routable on the public internet.
#[must_use]
pub(crate) fn is_non_global_ip(addr: IpAddr) -> bool {
    match addr {
        IpAddr::V4(v4) => ipv4_is_non_global(v4),
        IpAddr::V6(v6) => ipv6_is_non_global(v6),
    }
}

/// Errors produced while resolving and pinning a target URL's socket addresses.
#[derive(Debug, thiserror::Error)]
pub(crate) enum PinError {
    #[error("Invalid request URL: {0}")]
    InvalidUrl(String),
    #[error("DNS resolution failed for {host}: {source}")]
    Lookup {
        host: String,
        #[source]
        source: io::Error,
    },
    #[error("Host {host} did not resolve to any address")]
    Unresolved { host: String },
    #[error("Blocked local/private host: {host} resolves to {address}")]
    NonGlobal { host: String, address: IpAddr },
}

/// Validated hostname paired with pre-checked socket addresses for DNS-rebinding-safe pinning.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PinnedTarget {
    pub(crate) host: String,
    pub(crate) addrs: Vec<SocketAddr>,
}

impl PinnedTarget {
    /// Validate `addrs` under standard public-internet rules (every address must be global).
    pub(crate) fn from_resolved(host: &str, addrs: Vec<SocketAddr>) -> Result<Self, PinError> {
        if addrs.is_empty() {
            return Err(PinError::Unresolved { host: host.to_owned() });
        }
        if let Some(rejected) = addrs.iter().find(|sock| is_non_global_ip(sock.ip())) {
            return Err(PinError::NonGlobal {
                host: host.to_owned(),
                address: rejected.ip(),
            });
        }
        Ok(Self {
            host: host.to_owned(),
            addrs,
        })
    }

    /// Validate `addrs` under `Full` autonomy rules (only unspecified/multicast addresses are refused).
    pub(crate) fn from_resolved_full(host: &str, addrs: Vec<SocketAddr>) -> Result<Self, PinError> {
        if addrs.is_empty() {
            return Err(PinError::Unresolved { host: host.to_owned() });
        }
        if let Some(rejected) = addrs.iter().find(|sock| is_unroutable_ip(sock.ip())) {
            return Err(PinError::NonGlobal {
                host: host.to_owned(),
                address: rejected.ip(),
            });
        }
        Ok(Self {
            host: host.to_owned(),
            addrs,
        })
    }

    /// Bind `builder` so `self.host` connects strictly to `self.addrs` without re-querying DNS.
    pub(crate) fn pin(&self, builder: reqwest::ClientBuilder) -> reqwest::ClientBuilder {
        builder.resolve_to_addrs(&self.host, &self.addrs)
    }
}

/// Resolve `url` once and construct a [`PinnedTarget`] checked at the requested autonomy tier.
pub(crate) async fn resolve_pinned_target(url: &str, full: bool) -> Result<PinnedTarget, PinError> {
    let parsed = reqwest::Url::parse(url).map_err(|err| PinError::InvalidUrl(err.to_string()))?;
    let host = parsed
        .host_str()
        .ok_or_else(|| PinError::InvalidUrl("missing host".to_owned()))?;
    let port = parsed
        .port_or_known_default()
        .ok_or_else(|| PinError::InvalidUrl("missing port".to_owned()))?;
    let resolved = lookup_host(host, port).await.map_err(|source| PinError::Lookup {
        host: host.to_owned(),
        source,
    })?;

    if full {
        PinnedTarget::from_resolved_full(host, resolved)
    } else {
        PinnedTarget::from_resolved(host, resolved)
    }
}

/// Asynchronously resolve `host:port` through the OS resolver (or deterministic fixture table in tests).
pub(crate) async fn lookup_host(host: &str, port: u16) -> io::Result<Vec<SocketAddr>> {
    let bare = strip_ipv6_brackets(host);
    #[cfg(not(test))]
    {
        tokio::net::lookup_host((bare, port)).await.map(Iterator::collect)
    }
    #[cfg(test)]
    {
        std::future::ready(fixture_lookup_socket_addrs(bare, port)).await
    }
}

/// Synchronously resolve `host:port` through the OS resolver (or deterministic fixture table in tests).
pub(crate) fn lookup_host_blocking(host: &str, port: u16) -> io::Result<Vec<SocketAddr>> {
    let bare = strip_ipv6_brackets(host);
    #[cfg(not(test))]
    {
        std::net::ToSocketAddrs::to_socket_addrs(&(bare, port)).map(Iterator::collect)
    }
    #[cfg(test)]
    {
        fixture_lookup_socket_addrs(bare, port)
    }
}

/// Test helper: accept a single HTTP connection, read up to 8 KiB of request headers, and send `response`.
#[cfg(test)]
pub(crate) async fn serve_one_request(listener: &tokio::net::TcpListener, response: &str) -> io::Result<String> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    const REQUEST_HEAD_CAP: usize = 8 * 1024;
    let (mut socket, _) = listener.accept().await?;
    let mut captured = Vec::new();
    let mut chunk = [0_u8; 512];

    while !captured.windows(4).any(|seq| seq == b"\r\n\r\n") {
        if captured.len() >= REQUEST_HEAD_CAP {
            return Err(io::Error::other("test server: request head exceeds the bound"));
        }
        let count = socket.read(&mut chunk).await?;
        if count == 0 {
            break;
        }
        captured.extend_from_slice(chunk.get(..count).unwrap_or_default());
    }

    socket.write_all(response.as_bytes()).await?;
    socket.shutdown().await?;
    Ok(String::from_utf8_lossy(&captured).into_owned())
}

#[cfg(test)]
fn fixture_lookup_socket_addrs(bare_host: &str, port: u16) -> io::Result<Vec<SocketAddr>> {
    let ips = bare_host.parse::<IpAddr>().map_or_else(
        |_| resolve_host_ips(&bare_host.to_ascii_lowercase()),
        |literal| vec![literal],
    );
    if ips.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("test resolver: `{bare_host}` is not in the table"),
        ));
    }
    Ok(ips.into_iter().map(|ip| SocketAddr::new(ip, port)).collect())
}

#[cfg(not(test))]
fn resolve_host_ips(host: &str) -> Vec<IpAddr> {
    std::net::ToSocketAddrs::to_socket_addrs(&(host, 80))
        .map(|iter| iter.map(|sock| sock.ip()).collect())
        .unwrap_or_default()
}

#[cfg(test)]
fn resolve_host_ips(host: &str) -> Vec<IpAddr> {
    match host {
        "localhost" => vec![IpAddr::V4(Ipv4Addr::LOCALHOST)],
        "example.com" | "api.example.com" | "mcp.example.com" | "www.example.com" => {
            vec![IpAddr::V4(Ipv4Addr::new(93, 184, 215, 14))]
        }
        "rebind.test" => vec![IpAddr::V4(Ipv4Addr::new(10, 0, 0, 1))],
        "mixed.test" => vec![
            IpAddr::V4(Ipv4Addr::new(93, 184, 215, 14)),
            IpAddr::V4(Ipv4Addr::new(10, 0, 0, 1)),
        ],
        _ => Vec::new(),
    }
}

/// Decode `inet_aton`-style IPv4 spellings (hex, octal, 1..4-part dotted integers).
fn decode_legacy_ipv4_literal(token: &str) -> Option<Ipv4Addr> {
    fn parse_segment(part: &str) -> Option<u32> {
        if part.is_empty() {
            return None;
        }
        if let Some(hex_digits) = part.strip_prefix("0x").or_else(|| part.strip_prefix("0X")) {
            return u32::from_str_radix(hex_digits, 16).ok();
        }
        if part.len() > 1
            && let Some(octal_digits) = part.strip_prefix('0')
        {
            return u32::from_str_radix(octal_digits, 8).ok();
        }
        part.parse::<u32>().ok()
    }

    let segments = token.split('.').map(parse_segment).collect::<Option<Vec<_>>>()?;
    let packed = match segments.as_slice() {
        [single] => *single,
        [first, rest] if *first <= 0xFF && *rest <= 0x00FF_FFFF => (*first << 24) | *rest,
        [first, second, rest] if *first <= 0xFF && *second <= 0xFF && *rest <= 0xFFFF => {
            (*first << 24) | (*second << 16) | *rest
        }
        [a, b, c, d] if *a <= 0xFF && *b <= 0xFF && *c <= 0xFF && *d <= 0xFF => {
            (*a << 24) | (*b << 16) | (*c << 8) | *d
        }
        _ => return None,
    };
    Some(Ipv4Addr::from(packed))
}

fn ipv4_is_non_global(addr: Ipv4Addr) -> bool {
    let [o0, o1, o2, _] = addr.octets();
    addr.is_loopback()
        || addr.is_private()
        || addr.is_link_local()
        || addr.is_unspecified()
        || addr.is_broadcast()
        || addr.is_multicast()
        || (o0 == 100 && (64..=127).contains(&o1))
        || o0 >= 240
        || (o0 == 192 && o1 == 0 && (o2 == 0 || o2 == 2))
        || (o0 == 198 && o1 == 51)
        || (o0 == 203 && o1 == 0)
        || (o0 == 198 && (18..=19).contains(&o1))
}

fn ipv6_is_non_global(addr: Ipv6Addr) -> bool {
    let [s0, s1, ..] = addr.segments();
    addr.is_loopback()
        || addr.is_unspecified()
        || addr.is_multicast()
        || (s0 & 0xFE00) == 0xFC00
        || (s0 & 0xFFC0) == 0xFE80
        || (s0 == 0x2001 && s1 == 0x0DB8)
        || addr.to_ipv4_mapped().is_some_and(ipv4_is_non_global)
}
