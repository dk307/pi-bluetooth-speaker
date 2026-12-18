//! Trait-abstracted HTTP and enum-seamed DNS transport for `speaker-cover-art`.
//!
//! Enables 100% hermetic offline testing via [`MockTransport`] while using
//! `ureq` (`rustls`) and `hickory-resolver` in production [`LiveTransport`].

use std::collections::{HashMap, VecDeque};
use std::io::Read;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use hickory_resolver::TokioResolver;
use hickory_resolver::proto::rr::RData;
use ureq::ResponseExt;

use crate::image_guard::{
    ImageKind, ValidatedImage, is_valid_raster_content_type, validate_image_bytes,
};
use crate::resilience::parse_retry_after;

const DEFAULT_HTTP_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_JSON_BYTES: u64 = 512 * 1024;
const MAX_HTML_BYTES: u64 = 256 * 1024;
const MAX_IMAGE_BYTES: u64 = 16 * 1024 * 1024;

/// Static fallback Radio-Browser mirrors used when DNS SRV and PTR fail.
pub const STATIC_RADIO_BROWSER_MIRRORS: &[&str] = &[
    "de1.api.radio-browser.info",
    "nl1.api.radio-browser.info",
    "at1.api.radio-browser.info",
    "fi1.api.radio-browser.info",
];

/// Outcome of an HTTP GET request.
#[derive(Debug, Clone)]
pub struct HttpResponse {
    /// HTTP status code (e.g. 200, 403, 429, 503).
    pub status: u16,
    /// Value of `Content-Type` header, if present.
    pub content_type: Option<Box<str>>,
    /// Parsed `Retry-After` duration, if present.
    pub retry_after: Option<Duration>,
    /// Final effective URL after redirects.
    pub final_url: Option<Box<str>>,
    /// Raw response body bytes.
    pub body: Vec<u8>,
}

/// Classification of an HTTP GET attempt.
#[derive(Debug, Clone)]
pub enum HttpFetch {
    /// Server returned an HTTP response (check `status` for 2xx vs 4xx/5xx).
    Response(HttpResponse),
    /// Network, DNS, TLS, or timeout fault before an HTTP status was received.
    TransportError,
}

/// Maximum response body size hint for non-image payloads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BodyCap {
    /// JSON API response (`512 KiB`).
    Json,
    /// HTML/manifest page (`256 KiB`).
    Html,
    /// Uncapped raster image payload.
    Image,
}

/// Abstract HTTP + DNS transport implemented by live and mocked backends.
pub trait Transport: Send + Sync + std::fmt::Debug {
    /// Executes a synchronous HTTP GET request.
    fn get(
        &self,
        url: &str,
        query: &[(&str, &str)],
        user_agent: &str,
        timeout: Option<Duration>,
        cap: BodyCap,
    ) -> HttpFetch;

    /// Follows at most one `HEAD` redirect on `url` to resolve its target URI.
    fn head_redirect_target(&self, url: &str, user_agent: &str) -> Option<Box<str>>;

    /// Discovers active Radio-Browser API mirror hostnames via DNS SRV -> PTR -> static list.
    fn discover_radio_browser_mirrors(&self) -> Vec<Box<str>>;
}

static DNS_RT: OnceLock<Option<tokio::runtime::Runtime>> = OnceLock::new();

/// Production HTTP + DNS transport backed by `ureq` (`rustls`) and `hickory-resolver`.
#[derive(Debug)]
pub struct LiveTransport {
    agent: ureq::Agent,
    no_redirect_agent: ureq::Agent,
}

impl Default for LiveTransport {
    fn default() -> Self {
        Self::new()
    }
}

impl LiveTransport {
    /// Creates a [`LiveTransport`].
    #[must_use]
    pub fn new() -> Self {
        let agent: ureq::Agent = ureq::Agent::config_builder()
            .timeout_global(Some(DEFAULT_HTTP_TIMEOUT))
            .max_redirects(5)
            .http_status_as_error(false)
            .build()
            .into();
        let no_redirect_agent: ureq::Agent = ureq::Agent::config_builder()
            .timeout_global(Some(Duration::from_secs(3)))
            .max_redirects(0)
            .http_status_as_error(false)
            .build()
            .into();
        Self {
            agent,
            no_redirect_agent,
        }
    }
}

impl Transport for LiveTransport {
    fn get(
        &self,
        url: &str,
        query: &[(&str, &str)],
        user_agent: &str,
        timeout: Option<Duration>,
        cap: BodyCap,
    ) -> HttpFetch {
        let mut req = self.agent.get(url).header("User-Agent", user_agent);
        if let Some(t) = timeout {
            req = req.config().timeout_global(Some(t)).build();
        }
        for (k, v) in query {
            req = req.query(k, v);
        }
        let Ok(mut resp) = req.call() else {
            return HttpFetch::TransportError;
        };
        let status = resp.status().as_u16();
        let content_type = resp
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .map(Box::<str>::from);
        let retry_after = parse_retry_after(
            resp.headers()
                .get("retry-after")
                .and_then(|v| v.to_str().ok()),
        );
        let final_url = resp.get_uri().to_string();

        if cap == BodyCap::Image
            && status == 200
            && !is_valid_raster_content_type(content_type.as_deref())
        {
            return HttpFetch::Response(HttpResponse {
                status,
                content_type,
                retry_after,
                final_url: Some(Box::from(final_url)),
                body: Vec::new(),
            });
        }

        let limit = match cap {
            BodyCap::Json => MAX_JSON_BYTES,
            BodyCap::Html => MAX_HTML_BYTES,
            BodyCap::Image => MAX_IMAGE_BYTES,
        };
        let mut body = Vec::new();
        let read_ok = resp
            .body_mut()
            .as_reader()
            .take(limit + 1)
            .read_to_end(&mut body)
            .is_ok()
            && u64::try_from(body.len()).unwrap_or(u64::MAX) <= limit;
        if !read_ok {
            return HttpFetch::TransportError;
        }

        HttpFetch::Response(HttpResponse {
            status,
            content_type,
            retry_after,
            final_url: Some(Box::from(final_url)),
            body,
        })
    }

    fn head_redirect_target(&self, url: &str, user_agent: &str) -> Option<Box<str>> {
        let resp = self
            .no_redirect_agent
            .head(url)
            .header("User-Agent", user_agent)
            .call()
            .ok()?;
        let status = resp.status().as_u16();
        if (300..400).contains(&status) {
            return resp
                .headers()
                .get("location")
                .and_then(|v| v.to_str().ok())
                .map(str::trim)
                .filter(|u| u.starts_with("http://") || u.starts_with("https://"))
                .map(Box::<str>::from);
        }
        None
    }

    fn discover_radio_browser_mirrors(&self) -> Vec<Box<str>> {
        let Some(rt) = DNS_RT.get_or_init(|| {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .ok()
        }) else {
            return static_mirrors();
        };

        let hosts: Vec<Box<str>> = rt.block_on(async move {
            let Ok(builder) = TokioResolver::builder_tokio() else {
                return static_mirrors();
            };
            let Ok(resolver) = builder.build() else {
                return static_mirrors();
            };
            discover_mirrors_with_dns(&MirrorDns::Real(RealDns(Box::new(resolver)))).await
        });

        if hosts.is_empty() {
            static_mirrors()
        } else {
            hosts
        }
    }
}

/// Opaque production resolver used by [`MirrorDns::Real`].
///
/// The `hickory-resolver` type stays private so enabling `test-util` exposes
/// the [`MirrorDns`] seam without leaking a foreign dependency type into this
/// crate's public API.
#[derive(Debug)]
pub struct RealDns(Box<TokioResolver>);

/// DNS lookup seam for Radio-Browser mirror discovery.
///
/// Production uses [`MirrorDns::Real`] (a `hickory-resolver` instance); tests
/// inject scripted answers through `MirrorDns::Scripted` so the
/// SRV → PTR → static orchestration is hermetically coverable without real
/// DNS.
#[derive(Debug)]
pub enum MirrorDns {
    /// Production resolver backed by `hickory-resolver`.
    Real(RealDns),
    /// Scripted SRV/PTR answers for hermetic offline tests.
    #[cfg(feature = "test-util")]
    Scripted(ScriptedDns),
}

/// Scripted DNS answers for hermetic offline tests (`test-util` only).
#[cfg(feature = "test-util")]
#[derive(Debug, Clone, Default)]
pub struct ScriptedDns {
    /// Raw SRV target hostnames (trailing dots preserved).
    pub srv: Vec<Box<str>>,
    /// Raw reverse-PTR hostnames (trailing dots preserved).
    pub ptr: Vec<Box<str>>,
}

impl MirrorDns {
    /// Raw SRV target hostnames (still carrying any trailing dot).
    async fn srv_mirror_targets(&self) -> Vec<Box<str>> {
        match self {
            Self::Real(real) => real_srv_mirror_targets(&real.0).await,
            #[cfg(feature = "test-util")]
            Self::Scripted(scripted) => scripted.srv.clone(),
        }
    }

    /// Raw reverse-PTR hostnames (still carrying any trailing dot).
    async fn ptr_mirror_hosts(&self) -> Vec<Box<str>> {
        match self {
            Self::Real(real) => real_ptr_mirror_hosts(&real.0).await,
            #[cfg(feature = "test-util")]
            Self::Scripted(scripted) => scripted.ptr.clone(),
        }
    }
}

/// Discovers Radio-Browser mirrors through `dns` (SRV, then PTR, then static).
///
/// Every result is normalized (trailing dots trimmed, empties dropped,
/// sorted, deduplicated). An empty SRV answer falls through to PTR, and an
/// empty result from both falls back to the static mirror list, so this
/// never fails: it reports what the given resolver observed.
pub async fn discover_mirrors_with_dns(dns: &MirrorDns) -> Vec<Box<str>> {
    let srv = normalize_dns_hostnames(dns.srv_mirror_targets().await);
    if !srv.is_empty() {
        return srv;
    }
    let ptr = normalize_dns_hostnames(dns.ptr_mirror_hosts().await);
    if !ptr.is_empty() {
        return ptr;
    }
    static_mirrors()
}

fn normalize_dns_hostnames(hosts: Vec<Box<str>>) -> Vec<Box<str>> {
    let mut normalized: Vec<Box<str>> = hosts
        .into_iter()
        .map(|host| Box::<str>::from(host.trim_end_matches('.')))
        .filter(|host| !host.is_empty())
        .collect();
    normalized.sort();
    normalized.dedup();
    normalized
}

/// Production SRV lookup against the configured resolver.
async fn real_srv_mirror_targets(resolver: &TokioResolver) -> Vec<Box<str>> {
    // Official recommended DNS SRV lookup.
    let Ok(srv) = resolver.srv_lookup("_api._tcp.radio-browser.info.").await else {
        return Vec::new();
    };
    srv.answers()
        .iter()
        .filter_map(|rec| match &rec.data {
            RData::SRV(s) => Some(Box::from(s.target.to_string())),
            _ => None,
        })
        .collect()
}

/// Extracts hostname targets from DNS `PTR` records.
#[doc(hidden)]
#[must_use]
pub fn extract_ptr_names(records: &[hickory_resolver::proto::rr::Record]) -> Vec<Box<str>> {
    records
        .iter()
        .filter_map(|rec| match &rec.data {
            RData::PTR(name) => Some(Box::from(name.to_string())),
            _ => None,
        })
        .collect()
}

/// Production reverse-PTR fallback: DNS A/AAAA on
/// `all.api.radio-browser.info` plus reverse PTR.
async fn real_ptr_mirror_hosts(resolver: &TokioResolver) -> Vec<Box<str>> {
    let Ok(ips) = resolver.lookup_ip("all.api.radio-browser.info.").await else {
        return Vec::new();
    };
    let mut hosts = Vec::new();
    for ip in ips.iter().take(6) {
        if let Ok(ptrs) = resolver.reverse_lookup(ip).await {
            hosts.extend(extract_ptr_names(ptrs.answers()));
        }
    }
    hosts
}

fn static_mirrors() -> Vec<Box<str>> {
    STATIC_RADIO_BROWSER_MIRRORS
        .iter()
        .map(|&s| Box::from(s))
        .collect()
}

/// Fetches and validates a raster image through `transport`, returning
/// `(ValidatedImage, is_transient_error)`.
pub fn fetch_validated_image(
    transport: &dyn Transport,
    url: &str,
    user_agent: &str,
    kind: ImageKind,
    timeout: Option<Duration>,
) -> (Option<ValidatedImage>, bool) {
    match transport.get(url, &[], user_agent, timeout, BodyCap::Image) {
        HttpFetch::TransportError => (None, true),
        HttpFetch::Response(resp) => {
            if resp.status == 403 || resp.status == 429 || resp.status >= 500 {
                return (None, true);
            }
            if resp.status != 200 {
                return (None, false);
            }
            if !is_valid_raster_content_type(resp.content_type.as_deref()) {
                return (None, false);
            }
            (validate_image_bytes(resp.body, kind), false)
        }
    }
}

/// Recorded `(url, query_pairs)` HTTP request.
pub type RecordedRequest = (Box<str>, Vec<(Box<str>, Box<str>)>);
type ResponseQueueMap = HashMap<Box<str>, VecDeque<HttpFetch>>;

/// Mock HTTP + DNS transport for hermetic offline testing.
#[derive(Debug, Clone, Default)]
pub struct MockTransport {
    state: Arc<Mutex<MockTransportState>>,
}

#[derive(Debug, Default)]
struct MockTransportState {
    /// Queued or static responses keyed by URL prefix or exact URL.
    responses: ResponseQueueMap,
    /// Recorded `(url, query_pairs)` requests for test assertions.
    recorded: Vec<RecordedRequest>,
    /// Simulated HEAD redirect targets.
    head_redirects: HashMap<Box<str>, Box<str>>,
    /// Simulated DNS SRV/PTR mirror list.
    mirrors: Option<Vec<Box<str>>>,
}

impl MockTransport {
    /// Creates an empty [`MockTransport`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Enqueues an HTTP response for exact `url` (or URL prefix match).
    pub fn push_response(&self, url_key: &str, fetch: HttpFetch) {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .responses
            .entry(Box::from(url_key))
            .or_default()
            .push_back(fetch);
    }

    /// Replaces any existing responses for `url_key` with a single `fetch`.
    pub fn set_response(&self, url_key: &str, fetch: HttpFetch) {
        let mut queue = VecDeque::new();
        queue.push_back(fetch);
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .responses
            .insert(Box::from(url_key), queue);
    }

    /// Registers a `HEAD` redirect target for `url`.
    pub fn set_head_redirect(&self, url: &str, target: &str) {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .head_redirects
            .insert(Box::from(url), Box::from(target));
    }

    /// Overrides discovered Radio-Browser mirrors.
    pub fn set_mirrors(&self, mirrors: Vec<&str>) {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .mirrors = Some(mirrors.into_iter().map(Box::from).collect());
    }

    /// Returns all recorded HTTP GET URLs and query parameters.
    #[must_use]
    pub fn recorded_requests(&self) -> Vec<RecordedRequest> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .recorded
            .clone()
    }
}

impl Transport for MockTransport {
    fn get(
        &self,
        url: &str,
        query: &[(&str, &str)],
        _user_agent: &str,
        _timeout: Option<Duration>,
        _cap: BodyCap,
    ) -> HttpFetch {
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let q_owned: Vec<(Box<str>, Box<str>)> = query
            .iter()
            .map(|(k, v)| (Box::from(*k), Box::from(*v)))
            .collect();
        guard.recorded.push((Box::from(url), q_owned));

        if let Some(queue) = guard.responses.get_mut(url)
            && !queue.is_empty()
        {
            return if queue.len() > 1 {
                queue.pop_front().expect("non-empty")
            } else {
                queue.front().expect("non-empty").clone()
            };
        }

        HttpFetch::Response(HttpResponse {
            status: 404,
            content_type: None,
            retry_after: None,
            final_url: Some(Box::from(url)),
            body: Vec::new(),
        })
    }

    fn head_redirect_target(&self, url: &str, _user_agent: &str) -> Option<Box<str>> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .head_redirects
            .get(url)
            .cloned()
    }

    fn discover_radio_browser_mirrors(&self) -> Vec<Box<str>> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .mirrors
            .clone()
            .unwrap_or_else(static_mirrors)
    }
}
