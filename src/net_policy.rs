//! Network egress policy shared by the render engine and webhook delivery.
//!
//! In hosted mode every render target, redirect, and subresource must resolve
//! exclusively to publicly routable addresses, matching the Python service's
//! use of `ipaddress.is_global`. Webhook endpoints get the same treatment at
//! both registration and delivery time. The checks deliberately err on the
//! strict side: ranges that are merely unusual (documentation, benchmarking,
//! protocol assignments) are treated as non-public because no legitimate
//! capture target or webhook receiver lives there.

use std::collections::{HashMap, HashSet};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::sync::Arc;
use std::time::Duration;

use futures::future::{BoxFuture, FutureExt, Shared};
use tokio::sync::{Mutex, Semaphore};

pub const DNS_RESOLUTION_TIMEOUT_SECONDS: u64 = 5;
pub const MAX_DNS_CONCURRENCY: usize = 8;
pub const MAX_DNS_ORIGINS: usize = 100;

fn ipv4_is_public(ip: Ipv4Addr) -> bool {
    if ip.is_private() || ip.is_loopback() || ip.is_link_local() || ip.is_multicast() {
        return false;
    }
    if ip.is_unspecified() || ip.is_broadcast() {
        return false;
    }
    let o = ip.octets();
    if o[0] == 0 {
        return false; // 0.0.0.0/8 "this network"
    }
    if o[0] == 100 && (o[1] & 0xc0) == 64 {
        return false; // 100.64.0.0/10 shared address space (CGNAT)
    }
    if o[0] == 192 && o[1] == 0 && o[2] == 0 {
        return false; // 192.0.0.0/24 protocol assignments
    }
    if (o[0], o[1], o[2]) == (192, 0, 2)
        || (o[0], o[1], o[2]) == (198, 51, 100)
        || (o[0], o[1], o[2]) == (203, 0, 113)
    {
        return false; // documentation ranges
    }
    if o[0] == 192 && o[1] == 88 && o[2] == 99 {
        return false; // 192.88.99.0/24 6to4 relay anycast
    }
    if o[0] == 198 && (o[1] == 18 || o[1] == 19) {
        return false; // 198.18.0.0/15 benchmarking
    }
    if o[0] >= 240 {
        return false; // 240.0.0.0/4 reserved
    }
    true
}

fn ipv6_is_public(ip: Ipv6Addr) -> bool {
    if ip.is_loopback() || ip.is_unspecified() || ip.is_multicast() {
        return false;
    }
    let seg = ip.segments();
    if (seg[0] & 0xfe00) == 0xfc00 {
        return false; // fc00::/7 unique local
    }
    if (seg[0] & 0xffc0) == 0xfe80 {
        return false; // fe80::/10 link local
    }
    if seg[0] == 0x2001 && seg[1] == 0x0db8 {
        return false; // 2001:db8::/32 documentation
    }
    if seg[0] == 0x2001 && seg[1] < 0x0200 {
        // 2001::/23 special-use: teredo, benchmarking, orchid — except the
        // sub-allocations python's is_global treats as genuinely global.
        let carved_global = (seg[1] == 0x0001
            && seg[2] == 0
            && seg[3] == 0
            && seg[4] == 0
            && seg[5] == 0
            && seg[6] == 0
            && (seg[7] == 1 || seg[7] == 2))
            || seg[1] == 0x0003
            || (seg[1] == 0x0004 && seg[2] == 0x0112)
            || (seg[1] & 0xfff0) == 0x0020
            || (seg[1] & 0xfff0) == 0x0030;
        if !carved_global {
            return false;
        }
    }
    if seg[0] == 0x2002 {
        return false; // 2002::/16 6to4 (embeds an IPv4 address)
    }
    if seg[0] == 0x0100 && seg[1] == 0 && seg[2] == 0 && seg[3] == 0 {
        return false; // 100::/64 discard only
    }
    if seg[0] == 0x0064 && seg[1] == 0xff9b && seg[2] == 0x0001 {
        return false; // 64:ff9b:1::/48 local-use NAT64
    }
    if seg[0] == 0x3fff && seg[1] < 0x1000 {
        return false; // 3fff::/20 documentation
    }
    true
}

/// True when the address is safe to connect to from a hosted deployment.
/// IPv4-mapped and NAT64-embedded IPv6 addresses are unwrapped so the
/// embedded IPv4 rules apply; a private IPv4 is private no matter how it is
/// dressed up.
pub fn ip_is_public(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => ipv4_is_public(v4),
        IpAddr::V6(v6) => {
            if let Some(mapped) = v6.to_ipv4_mapped() {
                return ipv4_is_public(mapped);
            }
            // 64:ff9b::/96 NAT64 well-known prefix embeds an IPv4 address.
            let seg = v6.segments();
            if seg[0] == 0x0064 && seg[1] == 0xff9b && seg[2] == 0 && seg[3] == 0 && seg[4] == 0 {
                let o = v6.octets();
                return ipv4_is_public(Ipv4Addr::new(o[12], o[13], o[14], o[15]));
            }
            ipv6_is_public(v6)
        }
    }
}

/// Normalize a URL to its `(scheme, host, port)` origin triple, or `None`
/// when the URL is not a network URL. The host is lowercased and trailing
/// dots are stripped, mirroring the Python implementation.
pub fn normalized_origin(target: &str) -> Option<(String, String, u16)> {
    let parsed = url::Url::parse(target).ok()?;
    let scheme = parsed.scheme().to_ascii_lowercase();
    if !matches!(scheme.as_str(), "http" | "https" | "ws" | "wss") {
        return None;
    }
    let host = parsed.host_str()?;
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    if host.is_empty() {
        return None;
    }
    let port =
        parsed
            .port_or_known_default()
            .unwrap_or(if matches!(scheme.as_str(), "https" | "wss") {
                443
            } else {
                80
            });
    Some((scheme, host, port))
}

/// True when every resolved address for `(host, port)` is publicly routable.
/// Any resolution failure, empty result, or timeout counts as non-public.
pub async fn resolve_public_origin(host: &str, port: u16) -> bool {
    static SLOTS: once_cell::sync::Lazy<Semaphore> =
        once_cell::sync::Lazy::new(|| Semaphore::new(MAX_DNS_CONCURRENCY));
    let _permit = match SLOTS.acquire().await {
        Ok(permit) => permit,
        Err(_) => return false,
    };
    // Strip IPv6 literal brackets: `url::Url::host_str` keeps them, but the
    // system resolver expects the bare address.
    let bare = host
        .strip_prefix('[')
        .and_then(|h| h.strip_suffix(']'))
        .unwrap_or(host)
        .to_string();
    // getaddrinfo runs on the blocking pool; when the wait times out the
    // thread itself keeps going, so the permit moves inside and the slot is
    // held until resolution truly finishes — matching Python's semaphore.
    let lookup = tokio::task::spawn_blocking(move || {
        let _permit = _permit;
        use std::net::ToSocketAddrs;
        (bare.as_str(), port).to_socket_addrs()
    });
    let resolved =
        match tokio::time::timeout(Duration::from_secs(DNS_RESOLUTION_TIMEOUT_SECONDS), lookup)
            .await
        {
            Ok(Ok(Ok(iter))) => iter.collect::<Vec<_>>(),
            _ => return false,
        };
    if resolved.is_empty() {
        return false;
    }
    resolved.iter().all(|addr| ip_is_public(addr.ip()))
}

/// Fast validation that every resolved address is public, for one URL.
pub async fn is_public_http_url(target: &str) -> bool {
    match normalized_origin(target) {
        Some((_, host, port)) => resolve_public_origin(&host, port).await,
        None => false,
    }
}

type OriginKey = (String, String, u16);

/// Coalesces simultaneous publicness checks per render without caching their
/// results: once a check completes, the next caller re-resolves. That mirrors
/// the Python design, which deliberately re-validates so a host that rebinds
/// to a private address mid-render is caught.
pub struct PublicUrlValidator {
    inflight: Mutex<HashMap<OriginKey, Shared<BoxFuture<'static, bool>>>>,
    origins: Mutex<HashSet<OriginKey>>,
}

impl PublicUrlValidator {
    pub fn new() -> Self {
        Self {
            inflight: Mutex::new(HashMap::new()),
            origins: Mutex::new(HashSet::new()),
        }
    }

    pub async fn is_public(&self, target: &str) -> bool {
        let origin = match normalized_origin(target) {
            Some(origin) => origin,
            None => return false,
        };
        let future = {
            let mut inflight = self.inflight.lock().await;
            let existing = inflight
                .get(&origin)
                .filter(|f| f.peek().is_none())
                .cloned();
            match existing {
                Some(running) => Some(running),
                None => {
                    // Either no check exists or the previous one completed;
                    // re-resolve deliberately rather than caching results.
                    inflight.remove(&origin);
                    self.start_check(&mut inflight, &origin).await
                }
            }
        };
        match future {
            Some(future) => future.await,
            None => false,
        }
    }

    async fn start_check(
        &self,
        inflight: &mut HashMap<OriginKey, Shared<BoxFuture<'static, bool>>>,
        origin: &OriginKey,
    ) -> Option<Shared<BoxFuture<'static, bool>>> {
        {
            let mut origins = self.origins.lock().await;
            if !origins.contains(origin) && origins.len() >= MAX_DNS_ORIGINS {
                return None;
            }
            origins.insert(origin.clone());
        }
        let host = origin.1.clone();
        let port = origin.2;
        let future = async move { resolve_public_origin(&host, port).await }
            .boxed()
            .shared();
        inflight.insert(origin.clone(), future.clone());
        Some(future)
    }
}

/// Headers for a routed request: custom headers apply only when the request
/// stays on the original target's origin, and colliding browser headers are
/// stripped everywhere else so credentials cannot leak to third parties.
pub fn routed_headers(
    request_url: &str,
    original_url: &str,
    browser_headers: &[(String, String)],
    custom_headers: &[(String, String)],
) -> Vec<(String, String)> {
    let mut result: Vec<(String, String)> = browser_headers.to_vec();
    let custom_names: HashSet<String> = custom_headers
        .iter()
        .map(|(name, _)| name.to_ascii_lowercase())
        .collect();
    if normalized_origin(request_url) == normalized_origin(original_url) {
        for (name, value) in custom_headers {
            result.retain(|(existing, _)| !existing.eq_ignore_ascii_case(name));
            result.push((name.clone(), value.clone()));
        }
    } else {
        result.retain(|(existing, _)| !custom_names.contains(&existing.to_ascii_lowercase()));
    }
    result
}

pub fn shared_validator() -> Arc<PublicUrlValidator> {
    Arc::new(PublicUrlValidator::new())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ipv4_public_classification() {
        assert!(!ip_is_public("10.0.0.5".parse().unwrap()));
        assert!(!ip_is_public("172.16.3.2".parse().unwrap()));
        assert!(ip_is_public("172.32.0.1".parse().unwrap()));
        assert!(!ip_is_public("192.168.1.1".parse().unwrap()));
        assert!(!ip_is_public("127.0.0.1".parse().unwrap()));
        assert!(!ip_is_public("169.254.169.254".parse().unwrap()));
        assert!(!ip_is_public("100.64.0.1".parse().unwrap()));
        assert!(!ip_is_public("0.0.0.0".parse().unwrap()));
        assert!(!ip_is_public("192.0.2.1".parse().unwrap()));
        assert!(!ip_is_public("198.18.0.1".parse().unwrap()));
        assert!(!ip_is_public("240.0.0.1".parse().unwrap()));
        assert!(ip_is_public("8.8.8.8".parse().unwrap()));
        assert!(ip_is_public("1.1.1.1".parse().unwrap()));
    }

    #[test]
    fn ipv6_public_classification() {
        assert!(!ip_is_public("::1".parse().unwrap()));
        assert!(!ip_is_public("::".parse().unwrap()));
        assert!(!ip_is_public("fc00::1".parse().unwrap()));
        assert!(!ip_is_public("fd00:ec2::254".parse().unwrap()));
        assert!(!ip_is_public("fe80::1".parse().unwrap()));
        assert!(!ip_is_public("ff02::1".parse().unwrap()));
        assert!(!ip_is_public("2001:db8::1".parse().unwrap()));
        assert!(!ip_is_public("::ffff:127.0.0.1".parse().unwrap()));
        assert!(!ip_is_public("::ffff:169.254.169.254".parse().unwrap()));
        assert!(!ip_is_public("::ffff:10.0.0.1".parse().unwrap()));
        assert!(ip_is_public("::ffff:8.8.8.8".parse().unwrap()));
        assert!(ip_is_public("2606:4700:4700::1111".parse().unwrap()));
        // NAT64 with an embedded private IPv4 is not public.
        assert!(!ip_is_public("64:ff9b::a00:1".parse().unwrap()));
        assert!(ip_is_public("64:ff9b::808:808".parse().unwrap()));
        // The remaining special-use ranges python's is_global rejects.
        assert!(!ip_is_public("64:ff9b:1::1".parse().unwrap()));
        assert!(!ip_is_public("2002::1".parse().unwrap()));
        assert!(!ip_is_public("100::1".parse().unwrap()));
        assert!(!ip_is_public("2001::1".parse().unwrap()));
        assert!(!ip_is_public("2001:1ff::1".parse().unwrap()));
        assert!(!ip_is_public("3fff::1".parse().unwrap()));
        assert!(!ip_is_public("3fff:fff::1".parse().unwrap()));
        // Real global unicast must stay reachable: the 2001::/23 special-use
        // block ends before 2001:200::, and 3fff::/20 is not 3000::/4.
        assert!(ip_is_public("2001:4860:4860::8888".parse().unwrap()));
        assert!(ip_is_public("2001:200::1".parse().unwrap()));
        // The python-global carve-outs inside 2001::/23 stay reachable.
        assert!(ip_is_public("2001:1::1".parse().unwrap()));
        assert!(ip_is_public("2001:1::2".parse().unwrap()));
        assert!(ip_is_public("2001:3::1".parse().unwrap()));
        assert!(ip_is_public("2001:4:112::1".parse().unwrap()));
        assert!(ip_is_public("2001:20::1".parse().unwrap()));
        assert!(ip_is_public("2001:30::1".parse().unwrap()));
        assert!(!ip_is_public("2001:5::1".parse().unwrap()));
        assert!(!ip_is_public("2001:10::1".parse().unwrap()));
    }

    #[test]
    fn origins_normalize() {
        let origin = normalized_origin("HTTPS://Example.COM./path?q=1").unwrap();
        assert_eq!(
            origin,
            ("https".to_string(), "example.com".to_string(), 443)
        );
        assert!(normalized_origin("about:blank").is_none());
        assert!(normalized_origin("data:text/html,hi").is_none());
        assert!(normalized_origin("ftp://example.com").is_none());
        let ws = normalized_origin("ws://example.com:891/socket").unwrap();
        assert_eq!(ws.2, 891);
    }

    #[test]
    fn routed_headers_scope_custom_headers_to_target_origin() {
        let browser = vec![
            ("user-agent".to_string(), "pw".to_string()),
            ("authorization".to_string(), "browser-value".to_string()),
        ];
        let custom = vec![("Authorization".to_string(), "secret".to_string())];
        // Same origin: custom header applied.
        let merged = routed_headers(
            "https://example.com/page",
            "https://example.com/",
            &browser,
            &custom,
        );
        assert!(
            merged
                .iter()
                .any(|(n, v)| n == "Authorization" && v == "secret")
        );
        // Other origin: colliding header stripped entirely.
        let stripped = routed_headers(
            "https://cdn.example.net/lib.js",
            "https://example.com/",
            &browser,
            &custom,
        );
        assert!(
            !stripped
                .iter()
                .any(|(n, _)| n.eq_ignore_ascii_case("authorization"))
        );
        assert!(stripped.iter().any(|(n, _)| n == "user-agent"));
    }
}
