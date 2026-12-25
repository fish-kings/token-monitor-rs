//! Which way a Hub request leaves: `createDesktopHubFetch` of upstream
//! `src/electron/networkProxy.js`.
//!
//! A Hub on this machine or the user's own network is reached directly,
//! whatever proxy the app setting, the environment or the OS names; any other
//! Hub follows the normal proxy policy. A proxy usually cannot reach these
//! addresses, and one that can still sits in the way: xray closes a plain-HTTP
//! connection right after answering `Connection: keep-alive`, so the next
//! request on the pooled connection fails.

use std::net::{IpAddr, Ipv4Addr};
use std::time::Duration;

use tm_limits::Env;
use tm_limits::error::ProbeError;
use tm_limits::http::{HttpClient, Request, Response, Transport};

fn is_direct_ipv4(ip: Ipv4Addr) -> bool {
    let [a, b, ..] = ip.octets();
    // Private and Tailscale (100.64.0.0/10) ranges, loopback, link-local.
    ip.is_private() || ip.is_loopback() || ip.is_link_local() || (a == 100 && (64..128).contains(&b))
}

/// `isPrivateNetworkHubOrigin`: loopback, link-local, private and Tailscale
/// addresses, and names that only resolve on the local network. By the literal
/// host only, no DNS lookup.
pub fn is_private_network_hub(url: &str) -> bool {
    let Ok(url) = reqwest::Url::parse(url) else { return false };
    let host = url.host_str().unwrap_or("").to_lowercase();
    let host = host.strip_suffix('.').unwrap_or(&host);
    let literal = host.strip_prefix('[').and_then(|h| h.strip_suffix(']')).unwrap_or(host);
    match literal.parse::<IpAddr>() {
        Ok(IpAddr::V4(ip)) => is_direct_ipv4(ip),
        Ok(IpAddr::V6(ip)) => match ip.to_ipv4_mapped() {
            Some(v4) => is_direct_ipv4(v4),
            None => ip.is_loopback() || ip.is_unicast_link_local() || ip.is_unique_local(),
        },
        Err(_) => {
            !host.is_empty()
                && (!host.contains('.')
                    || host.ends_with(".localhost")
                    || host.ends_with(".local")
                    || host.ends_with(".ts.net"))
        }
    }
}

/// `fetchFromHub`: every Hub request except the stats stream, which picks its
/// route the same way.
pub struct HubTransport {
    direct: HttpClient,
    proxied: HttpClient,
}

impl HubTransport {
    pub fn for_env(env: &Env) -> Self {
        HubTransport { direct: HttpClient::direct(), proxied: HttpClient::for_env(env) }
    }
}

impl Transport for HubTransport {
    fn execute(&self, request: &Request, timeout: Duration) -> Result<Response, ProbeError> {
        let client = if is_private_network_hub(&request.url) { &self.direct } else { &self.proxied };
        client.execute(request, timeout)
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;
    use std::sync::mpsc::{Receiver, channel};

    use super::*;

    /// A loopback server answering every request with `{}` on its own
    /// connection; yields the request lines it saw.
    pub(crate) fn line_server() -> (String, Receiver<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let base = format!("http://{}", listener.local_addr().expect("addr"));
        let (tx, rx) = channel();
        std::thread::spawn(move || {
            for socket in listener.incoming() {
                let Ok(mut socket) = socket else { return };
                let lines = BufReader::new(socket.try_clone().expect("clone")).lines();
                let head: Vec<String> = lines.map_while(Result::ok).take_while(|l| !l.is_empty()).collect();
                let _ = tx.send(head.first().cloned().unwrap_or_default());
                let _ = socket.write_all(b"HTTP/1.1 200 OK\r\ncontent-length: 2\r\nconnection: close\r\n\r\n{}");
            }
        });
        (base, rx)
    }

    /// The environment of a shell that exports `proxy` and no `no_proxy`.
    pub(crate) fn proxy_env(proxy: &str) -> Env {
        ["http_proxy", "https_proxy"].iter().map(|k| (k.to_string(), proxy.to_string())).collect()
    }

    /// Upstream `networkProxy.test.js`, "private and Tailscale networks stay
    /// direct".
    #[test]
    fn private_and_tailscale_hubs_are_direct() {
        for url in [
            "http://127.0.0.1:17321",
            "http://10.0.0.5:17321",
            "http://172.16.4.2:17321",
            "http://172.31.255.1:17321",
            "http://192.168.1.20:17321",
            "http://100.64.0.1:17321",
            "http://100.101.102.103:17321",
            "http://[::1]:17321",
            "http://[fe80::1]:17321",
            "http://[fd7a:115c:a1e0::1]:17321",
            "http://[::ffff:192.168.1.20]:17321",
            "http://desktop-pc:17321",
            "http://hub.local:17321",
            "https://desktop.tail1234.ts.net",
            "http://localhost:17321",
            "http://LOCALHOST.:17321",
            "http://hub.localhost:17321",
            "http://169.254.10.1:17321",
        ] {
            assert!(is_private_network_hub(url), "{url} is direct");
        }
        for url in [
            "https://hub.example",
            "http://8.8.8.8:17321",
            "http://172.32.0.1:17321",
            "http://100.128.0.1:17321",
            "http://[2001:db8::1]:17321",
            "http://[::ffff:8.8.8.8]:17321",
            "https://ts.net.example.com",
            "https://localnet.example",
            "not a url",
        ] {
            assert!(!is_private_network_hub(url), "{url} is proxied");
        }
    }

    /// Loopback only: the request for the public address ends at the proxy.
    #[test]
    fn a_local_hub_is_reached_past_an_env_proxy() {
        let (hub, hub_saw) = line_server();
        let (proxy, proxy_saw) = line_server();
        let transport = HubTransport::for_env(&proxy_env(&proxy));
        let get = |url: String| transport.execute(&Request::get(url), Duration::from_secs(10)).expect("answer");
        get(format!("{hub}/api/health"));
        assert_eq!(hub_saw.try_recv().as_deref(), Ok("GET /api/health HTTP/1.1"));
        assert!(proxy_saw.try_recv().is_err(), "the proxy saw a request for a local Hub");
        get("http://192.0.2.1:17321/api/health".into());
        assert_eq!(proxy_saw.try_recv().as_deref(), Ok("GET http://192.0.2.1:17321/api/health HTTP/1.1"));
    }
}
