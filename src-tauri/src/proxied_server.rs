//! The operator console for a reverse proxy on this machine
//! (`ServerConfig::proxied_port`, 127.0.0.1 only).
//!
//! The operator port treats a loopback peer as the operator, so it refuses
//! proxied requests. This listener serves the same routes for the proxies
//! that give the console an HTTPS name: Caddy on the venue LAN (a local DNS
//! override points the name at this machine; DNS-01 gets the certificate) and
//! cloudflared from the internet (behind Cloudflare Access). HTTPS matters
//! because a phone's browser only lets a secure page use the mic.
//!
//! Every request here is re-addressed to the client the proxy names before
//! any handler sees it, so the server's loopback checks see a LAN or internet
//! address and treat it like any phone: join token, admin token, the remembered
//! client list. A request the proxy says came from this machine itself is
//! refused, so nothing reaching this port can become the operator.

use crate::state::SharedState;
use axum::Router;
use axum::extract::connect_info::ConnectInfo;
use axum::extract::Request;
use axum::http::{HeaderMap, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

pub(crate) async fn serve(state: Arc<SharedState>, app: Router) {
    let port = state.config.read().server.proxied_port;
    if port == 0 {
        log::info!("proxied operator console off (server.proxied_port = 0)");
        return;
    }
    let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
    // Same retry as the operator port: after a takeover the previous instance
    // may hold the port for a moment.
    let mut attempt = 0u32;
    let listener = loop {
        match tokio::net::TcpListener::bind(addr).await {
            Ok(listener) => break listener,
            Err(e) => {
                attempt = attempt.saturating_add(1);
                if attempt == 1 || attempt.is_power_of_two() {
                    log::error!("cannot bind the proxied operator console on {addr}: {e}; retrying");
                }
                if state.shutdown.load(Ordering::Relaxed) {
                    return;
                }
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
        }
    };
    log::info!("operator console for a reverse proxy on http://{addr}");
    let server = axum::serve(listener, app.into_make_service_with_connect_info::<SocketAddr>())
        .with_graceful_shutdown(async move {
            while !state.shutdown.load(Ordering::Relaxed) {
                tokio::time::sleep(Duration::from_millis(250)).await;
            }
        });
    if let Err(e) = server.await {
        log::error!("proxied operator console error: {e}");
    }
}

/// Middleware: replace the TCP peer (the proxy, on loopback) with the client
/// the proxy names, or refuse the request.
pub(crate) async fn readdress(mut req: Request, next: Next) -> Response {
    let Some(ConnectInfo(peer)) = req.extensions().get::<ConnectInfo<SocketAddr>>().copied() else {
        return (StatusCode::INTERNAL_SERVER_ERROR, "no peer address").into_response();
    };
    match client_of(peer, req.headers()) {
        Ok(client) => {
            req.extensions_mut().insert(ConnectInfo(client));
            next.run(req).await
        }
        Err(why) => (StatusCode::FORBIDDEN, why).into_response(),
    }
}

fn client_of(peer: SocketAddr, headers: &HeaderMap) -> Result<SocketAddr, &'static str> {
    if !peer.ip().is_loopback() {
        return Err("This port answers only a reverse proxy on this machine.");
    }
    if !crate::server::is_proxied(headers) {
        return Err(
            "This port answers only through the reverse proxy. On this machine, open the operator port instead.",
        );
    }
    if !crate::public::origin_allowed(headers) {
        return Err("Cross-origin request refused.");
    }
    let ip = crate::public::client_ip(peer, headers, true);
    if ip.is_loopback() || ip.is_unspecified() {
        return Err(
            "The proxy named this machine as the client. On this machine, open the operator port instead.",
        );
    }
    Ok(SocketAddr::new(ip, peer.port()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn headers(pairs: &[(&'static str, &str)]) -> HeaderMap {
        let mut h = HeaderMap::new();
        for (name, value) in pairs {
            h.insert(*name, value.parse().unwrap());
        }
        h
    }

    const PROXY: SocketAddr = SocketAddr::new(std::net::IpAddr::V4(Ipv4Addr::LOCALHOST), 50123);

    #[test]
    fn the_client_the_proxy_names_replaces_the_proxy() {
        let caddy = headers(&[("x-forwarded-for", "10.255.4.20"), ("host", "app.example.org")]);
        assert_eq!(client_of(PROXY, &caddy).unwrap().ip().to_string(), "10.255.4.20");
        // A client can prepend its own entries; the proxy's is the last one.
        let prepended = headers(&[("x-forwarded-for", "127.0.0.1, 10.255.4.21")]);
        assert_eq!(client_of(PROXY, &prepended).unwrap().ip().to_string(), "10.255.4.21");
        let tunnel = headers(&[("cf-connecting-ip", "203.0.113.9"), ("x-forwarded-for", "203.0.113.9")]);
        assert_eq!(client_of(PROXY, &tunnel).unwrap().ip().to_string(), "203.0.113.9");
    }

    #[test]
    fn nothing_here_becomes_the_operator() {
        // Straight to the port, with no proxy in front.
        assert!(client_of(PROXY, &headers(&[])).is_err());
        // The proxy says the client is this machine.
        assert!(client_of(PROXY, &headers(&[("x-forwarded-for", "127.0.0.1")])).is_err());
        assert!(client_of(PROXY, &headers(&[("cf-connecting-ip", "::1")])).is_err());
        assert!(client_of(PROXY, &headers(&[("x-forwarded-for", "0.0.0.0")])).is_err());
        // A forwarded header it cannot read leaves the loopback peer: refused.
        assert!(client_of(PROXY, &headers(&[("x-forwarded-for", "garbage")])).is_err());
        assert!(client_of(PROXY, &headers(&[("forwarded", "for=10.0.0.5")])).is_err());
        // Not from a proxy on this machine at all.
        let lan: SocketAddr = "10.255.4.20:50000".parse().unwrap();
        assert!(client_of(lan, &headers(&[("x-forwarded-for", "10.255.4.20")])).is_err());
    }

    #[test]
    fn another_sites_page_cannot_use_a_crew_browser() {
        let cross = headers(&[
            ("x-forwarded-for", "10.255.4.20"),
            ("host", "app.example.org"),
            ("origin", "https://evil.example"),
        ]);
        assert!(client_of(PROXY, &cross).is_err());
        let same = headers(&[
            ("x-forwarded-for", "10.255.4.20"),
            ("host", "app.example.org"),
            ("origin", "https://app.example.org"),
        ]);
        assert!(client_of(PROXY, &same).is_ok());
    }
}
