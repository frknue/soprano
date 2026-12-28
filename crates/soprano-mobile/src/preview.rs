//! Localhost dev-server discovery and HTTP reverse proxy for mobile previews.

use std::collections::BTreeMap;
use std::process::Command;

use axum::body::Body;
use axum::http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use http_body_util::{BodyExt as _, Full};
use hyper::body::Bytes;
use hyper_util::rt::TokioIo;
use serde::{Deserialize, Serialize};
use tokio::net::TcpStream;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct MobilePreviewPort {
    pub port: u16,
    pub process: String,
}

/// Lists listening loopback/wildcard TCP ports on this computer (excluding Soprano's own port).
pub fn list_listening_ports(exclude_port: u16) -> Vec<MobilePreviewPort> {
    #[cfg(unix)]
    {
        let Ok(output) = Command::new("lsof").args(["-nP", "-iTCP", "-sTCP:LISTEN", "-F", "cn"]).output()
        else {
            return Vec::new();
        };
        if !output.status.success() {
            return Vec::new();
        }
        let text = String::from_utf8_lossy(&output.stdout);
        let mut by_port: BTreeMap<u16, String> = BTreeMap::new();
        let mut current_proc = String::new();
        for line in text.lines() {
            if let Some(proc_name) = line.strip_prefix('c') {
                current_proc = proc_name.trim().to_owned();
            } else if let Some(addr) = line.strip_prefix('n')
                && let Some((_, port_str)) = addr.rsplit_once(':')
                && let Ok(port) = port_str.parse::<u16>()
                && port >= 1024
                && port != exclude_port
            {
                let proc_lower = current_proc.to_lowercase();
                if proc_lower.contains("soprano") || proc_lower.contains("controlce") {
                    continue;
                }
                by_port.entry(port).or_insert_with(|| current_proc.clone());
            }
        }
        by_port.into_iter().map(|(port, process)| MobilePreviewPort { port, process }).collect()
    }
    #[cfg(not(unix))]
    {
        let _ = exclude_port;
        Vec::new()
    }
}

/// Forwards an HTTP request to `http://127.0.0.1:<port>/<rest>` and returns the upstream response.
pub async fn proxy_localhost(
    port: u16,
    path_and_query: &str,
    method: Method,
    incoming_headers: HeaderMap,
    body: Bytes,
) -> Response {
    if port < 1024 {
        return (StatusCode::BAD_REQUEST, "Only unprivileged localhost ports (>= 1024) can be previewed.")
            .into_response();
    }
    let stream = match TcpStream::connect(("127.0.0.1", port)).await {
        Ok(s) => s,
        Err(_) => {
            return (StatusCode::BAD_GATEWAY, format!("Nothing is listening on localhost:{port}."))
                .into_response();
        }
    };
    let io = TokioIo::new(stream);
    let (mut sender, conn) = match hyper::client::conn::http1::handshake(io).await {
        Ok(pair) => pair,
        Err(err) => {
            return (StatusCode::BAD_GATEWAY, format!("Upstream handshake failed: {err}")).into_response();
        }
    };
    tokio::spawn(async move {
        let _ = conn.await;
    });

    let target_uri = if path_and_query.starts_with('/') {
        path_and_query.to_owned()
    } else {
        format!("/{path_and_query}")
    };

    let mut req_builder = hyper::Request::builder().method(method).uri(target_uri);
    for (name, value) in &incoming_headers {
        let lower = name.as_str();
        if matches!(
            lower,
            "host" | "connection" | "cookie" | "accept-encoding" | "content-length" | "transfer-encoding"
        ) {
            continue;
        }
        req_builder = req_builder.header(name, value);
    }
    req_builder = req_builder.header("host", format!("127.0.0.1:{port}"));
    req_builder = req_builder.header("accept-encoding", "identity");

    let req = match req_builder.body(Full::new(body)) {
        Ok(r) => r,
        Err(err) => {
            return (StatusCode::BAD_REQUEST, format!("Invalid proxy request: {err}")).into_response();
        }
    };

    let upstream = match sender.send_request(req).await {
        Ok(resp) => resp,
        Err(err) => {
            return (StatusCode::BAD_GATEWAY, format!("Upstream error on localhost:{port}: {err}"))
                .into_response();
        }
    };

    let status = upstream.status();
    let upstream_headers = upstream.headers().clone();
    let bytes = match upstream.into_body().collect().await {
        Ok(collected) => collected.to_bytes(),
        Err(err) => {
            return (StatusCode::BAD_GATEWAY, format!("Failed reading upstream body: {err}")).into_response();
        }
    };

    let mut response = Response::builder().status(status);
    for (name, value) in &upstream_headers {
        let lower = name.as_str();
        if matches!(
            lower,
            "connection"
                | "transfer-encoding"
                | "content-length"
                | "x-frame-options"
                | "content-security-policy"
        ) {
            continue;
        }
        if lower == "location"
            && let Ok(loc) = value.to_str()
            && loc.starts_with('/')
            && !loc.starts_with(&format!("/preview/{port}"))
            && let Ok(rewritten) = HeaderValue::from_str(&format!("/preview/{port}{loc}"))
        {
            response = response.header(HeaderName::from_static("location"), rewritten);
            continue;
        }
        response = response.header(name, value);
    }
    response.body(Body::from(bytes)).unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}
