//! Integration tests for the production `LiveTransport` HTTP path and the
//! Radio-Browser mirror-discovery orchestration.
//!
//! HTTP tests run against a loopback `TcpListener` server speaking just
//! enough HTTP/1.1 for `ureq`; DNS discovery tests inject a scripted fake
//! through the `test-util` seam. Nothing here touches the public network.

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use speaker_cover_art::{
    BodyCap, HttpFetch, LiveTransport, MirrorDns, STATIC_RADIO_BROWSER_MIRRORS, Transport,
    discover_mirrors_with_dns,
};

fn read_request_head(stream: &mut TcpStream) -> String {
    drop(stream.set_read_timeout(Some(Duration::from_secs(2))));
    let mut buf = Vec::new();
    let mut chunk = [0u8; 1024];
    loop {
        match stream.read(&mut chunk) {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                buf.extend_from_slice(&chunk[..n]);
                if buf.windows(4).any(|window| window == b"\r\n\r\n") {
                    break;
                }
            }
        }
    }
    String::from_utf8_lossy(&buf).into_owned()
}

fn respond(status: &str, headers: &[(&str, &str)], body: &[u8]) -> Vec<u8> {
    let mut out = format!(
        "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n",
        body.len()
    )
    .into_bytes();
    for (name, value) in headers {
        out.extend_from_slice(format!("{name}: {value}\r\n").as_bytes());
    }
    out.extend_from_slice(b"\r\n");
    out.extend_from_slice(body);
    out
}

/// Spawns a loopback HTTP server whose per-connection handler maps the raw
/// request head to a raw response. Returns the address and the recorded
/// request heads.
fn spawn_http_server(
    handler: impl Fn(&str) -> Vec<u8> + Send + Sync + 'static,
) -> (SocketAddr, Arc<Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let requests = Arc::new(Mutex::new(Vec::<String>::new()));
    let recorded = Arc::clone(&requests);
    let handler = Arc::new(handler);

    thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else {
                continue;
            };
            let recorded = Arc::clone(&recorded);
            let handler = Arc::clone(&handler);
            thread::spawn(move || {
                let head = read_request_head(&mut stream);
                recorded.lock().unwrap().push(head.clone());
                let response = handler(&head);
                if stream.write_all(&response).is_ok() {
                    drop(stream.shutdown(std::net::Shutdown::Both));
                }
            });
        }
    });

    (addr, requests)
}

fn url(addr: SocketAddr, path: &str) -> String {
    format!("http://{addr}{path}")
}

#[test]
fn live_get_sends_query_and_user_agent_and_returns_json() {
    let (addr, requests) = spawn_http_server(|_| {
        respond(
            "200 OK",
            &[("Content-Type", "application/json")],
            br#"{"ok":true}"#,
        )
    });
    let transport = LiveTransport::new();

    let result = transport.get(
        &url(addr, "/search"),
        &[("url", "a b"), ("x", "1")],
        "test-agent/1.0",
        Some(Duration::from_secs(2)),
        BodyCap::Json,
    );

    let HttpFetch::Response(resp) = result else {
        panic!("expected Response, got {result:?}");
    };
    assert_eq!(resp.status, 200);
    assert_eq!(resp.content_type.as_deref(), Some("application/json"));
    assert_eq!(resp.retry_after, None);
    assert_eq!(resp.body, br#"{"ok":true}"#);
    assert!(resp.final_url.as_deref().unwrap_or("").contains("/search"));

    let recorded = requests.lock().unwrap().clone();
    assert_eq!(recorded.len(), 1);
    let head = &recorded[0];
    assert!(head.contains("GET /search?"), "request line: {head}");
    assert!(head.contains("url="), "query url param: {head}");
    assert!(head.contains("x=1"), "query x param: {head}");
    assert!(head.contains("user-agent: test-agent/1.0"), "UA: {head}");
}

#[test]
fn live_get_surfaces_error_status_and_retry_after() {
    let (addr, _) = spawn_http_server(|_| {
        respond(
            "503 Service Unavailable",
            &[("Content-Type", "text/plain"), ("Retry-After", "12")],
            b"down",
        )
    });
    let transport = LiveTransport::new();

    let result = transport.get(&url(addr, "/busy"), &[], "agent", None, BodyCap::Json);

    let HttpFetch::Response(resp) = result else {
        panic!("expected Response, got {result:?}");
    };
    assert_eq!(resp.status, 503);
    assert_eq!(resp.body, b"down");
    assert_eq!(resp.retry_after, Some(Duration::from_secs(12)));
}

#[test]
fn live_get_follows_redirect_and_reports_final_url() {
    let (addr, _) = spawn_http_server(|head| {
        if head.contains("GET /old") {
            respond("302 Found", &[("Location", "/final")], b"")
        } else {
            respond("200 OK", &[("Content-Type", "application/json")], b"landed")
        }
    });
    let transport = LiveTransport::new();

    let result = transport.get(&url(addr, "/old"), &[], "agent", None, BodyCap::Json);

    let HttpFetch::Response(resp) = result else {
        panic!("expected Response, got {result:?}");
    };
    assert_eq!(resp.status, 200);
    assert_eq!(resp.body, b"landed");
    assert!(resp.final_url.as_deref().unwrap_or("").ends_with("/final"));
}

#[test]
fn live_get_image_cap_rejects_non_raster_and_reads_raster_bodies() {
    const PNG: &[u8] = &[0x89, b'P', b'N', b'G', 1, 2, 3];
    let (addr, _) = spawn_http_server(|head| {
        if head.contains("/logo.png") {
            respond("200 OK", &[("Content-Type", "image/png")], PNG)
        } else {
            respond("200 OK", &[("Content-Type", "text/html")], b"<html>nope")
        }
    });
    let transport = LiveTransport::new();

    let rejected = transport.get(&url(addr, "/page"), &[], "agent", None, BodyCap::Image);
    let HttpFetch::Response(resp) = rejected else {
        panic!("expected Response, got {rejected:?}");
    };
    assert_eq!(resp.status, 200);
    assert_eq!(resp.content_type.as_deref(), Some("text/html"));
    assert!(resp.body.is_empty(), "non-raster body must be discarded");

    let accepted = transport.get(&url(addr, "/logo.png"), &[], "agent", None, BodyCap::Image);
    let HttpFetch::Response(resp) = accepted else {
        panic!("expected Response, got {accepted:?}");
    };
    assert_eq!(resp.body, PNG);
}

#[test]
fn live_get_enforces_json_body_cap() {
    let (addr, _) = spawn_http_server(|_| {
        let body = vec![b'x'; 512 * 1024 + 1];
        respond("200 OK", &[("Content-Type", "application/json")], &body)
    });
    let transport = LiveTransport::new();

    let result = transport.get(&url(addr, "/big.json"), &[], "agent", None, BodyCap::Json);
    assert!(
        matches!(result, HttpFetch::TransportError),
        "got {result:?}"
    );
}

#[test]
fn live_get_transport_errors_for_closed_port_and_invalid_url() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let closed_port = listener.local_addr().unwrap().port();
    drop(listener);

    let transport = LiveTransport::new();
    let closed = transport.get(
        &format!("http://127.0.0.1:{closed_port}/x"),
        &[],
        "agent",
        Some(Duration::from_secs(2)),
        BodyCap::Json,
    );
    assert!(matches!(closed, HttpFetch::TransportError));

    let invalid = transport.get("not a url", &[], "agent", None, BodyCap::Json);
    assert!(matches!(invalid, HttpFetch::TransportError));
}

#[test]
fn live_get_times_out_when_server_stalls() {
    let (addr, _) = spawn_http_server(|_| {
        thread::sleep(Duration::from_millis(500));
        respond("200 OK", &[("Content-Type", "application/json")], b"late")
    });
    let transport = LiveTransport::new();

    let result = transport.get(
        &url(addr, "/slow"),
        &[],
        "agent",
        Some(Duration::from_millis(50)),
        BodyCap::Json,
    );
    assert!(
        matches!(result, HttpFetch::TransportError),
        "got {result:?}"
    );
}

#[test]
fn live_head_redirect_target_only_returns_absolute_http_locations() {
    let (addr, _) = spawn_http_server(|head| {
        if head.contains("HEAD /old") {
            respond(
                "302 Found",
                &[("Location", "https://example.com/live")],
                b"",
            )
        } else if head.contains("HEAD /relative") {
            respond("302 Found", &[("Location", "/rel")], b"")
        } else {
            respond("200 OK", &[], b"")
        }
    });
    let transport = LiveTransport::new();

    assert_eq!(
        transport
            .head_redirect_target(&url(addr, "/old"), "agent")
            .as_deref(),
        Some("https://example.com/live")
    );
    assert_eq!(
        transport.head_redirect_target(&url(addr, "/relative"), "agent"),
        None
    );
    assert_eq!(
        transport.head_redirect_target(&url(addr, "/direct"), "agent"),
        None
    );
}

struct FakeDns {
    srv: Vec<Box<str>>,
    ptr: Vec<Box<str>>,
}

impl MirrorDns for FakeDns {
    fn srv_mirror_targets(&self) -> impl Future<Output = Vec<Box<str>>> + Send {
        std::future::ready(self.srv.clone())
    }

    fn ptr_mirror_hosts(&self) -> impl Future<Output = Vec<Box<str>>> + Send {
        std::future::ready(self.ptr.clone())
    }
}

fn boxed(items: &[&str]) -> Vec<Box<str>> {
    items.iter().map(|item| Box::from(*item)).collect()
}

#[tokio::test]
async fn discover_mirrors_prefers_normalized_srv_targets() {
    let dns = FakeDns {
        srv: boxed(&[
            "nl1.api.radio-browser.info.",
            "de1.api.radio-browser.info.",
            "de1.api.radio-browser.info.",
            "",
        ]),
        ptr: boxed(&["ptr.example."]),
    };

    let mirrors = discover_mirrors_with_dns(&dns).await;
    assert_eq!(
        mirrors,
        boxed(&["de1.api.radio-browser.info", "nl1.api.radio-browser.info"])
    );
}

#[tokio::test]
async fn discover_mirrors_falls_back_to_normalized_ptr_hosts() {
    let dns = FakeDns {
        srv: Vec::new(),
        ptr: boxed(&[
            "nl1.api.radio-browser.info.",
            "de1.api.radio-browser.info.",
            "nl1.api.radio-browser.info.",
        ]),
    };

    let mirrors = discover_mirrors_with_dns(&dns).await;
    assert_eq!(
        mirrors,
        boxed(&["de1.api.radio-browser.info", "nl1.api.radio-browser.info"])
    );
}

#[tokio::test]
async fn discover_mirrors_falls_back_to_static_list() {
    let dns = FakeDns {
        srv: Vec::new(),
        ptr: Vec::new(),
    };

    let mirrors = discover_mirrors_with_dns(&dns).await;
    assert_eq!(mirrors, boxed(STATIC_RADIO_BROWSER_MIRRORS));
}
