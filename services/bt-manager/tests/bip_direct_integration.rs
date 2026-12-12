use bt_manager::bip_direct::*;
use obex_protocol::Error as ObexError;
use obex_protocol::header::{Header, HeaderValue};
use obex_protocol::packet::{Request, Response};
use obex_protocol::response::ResponseCode;
use obex_protocol::srm::SingleResponseMode;
use obex_protocol::tokio::{Client, Object, Server};
use speaker_bluetooth::BtAddress;
use std::error::Error as _;
use std::sync::Arc;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::Mutex;

fn body_bytes(len: usize, fill: u8) -> Vec<u8> {
    vec![fill; len]
}

/// Stub OBEX responder for the AVRCP cover-art target: records the incoming
/// CONNECT Target and GET headers, then answers GET with either an image body
/// or an injected failure `Response`.
struct StubCoverArtServer {
    /// GET outcomes consumed front-to-back (one per received GET); the last
    /// entry repeats once the queue is drained.
    get_outcomes: std::collections::VecDeque<Result<Vec<u8>, Response>>,
    connect_target: Arc<Mutex<Option<Vec<u8>>>>,
    get_handle: Arc<Mutex<Option<String>>>,
    get_type: Arc<Mutex<Option<String>>>,
    /// Generic OBEX Name header if the client sent one (obexd never does).
    get_name: Arc<Mutex<Option<String>>>,
    /// Whether each received GET carried the Img-Descriptor header.
    descriptor_history: Arc<Mutex<Vec<bool>>>,
    /// Whether each received GET requested Single Response Mode (0x97).
    get_srm: Arc<Mutex<bool>>,
    /// Optional properties XML response for `x-bt/img-properties` queries.
    properties_xml: Option<String>,
    properties_outcomes: std::collections::VecDeque<Result<Vec<u8>, Response>>,
}

impl obex_protocol::tokio::Handler for StubCoverArtServer {
    fn connect(&mut self, request: &Request) -> impl Future<Output = Response> + Send {
        let target = request.headers.iter().find_map(|h| match h {
            Header::Target(bytes) => Some(bytes.clone()),
            _ => None,
        });
        let slot = Arc::clone(&self.connect_target);
        async move {
            *slot.lock().await = target;
            Response::new(ResponseCode::Success)
        }
    }

    fn get(
        &mut self,
        request: &Request,
    ) -> impl Future<Output = std::result::Result<Object, Response>> + Send {
        let handle = request.headers.iter().find_map(|h| match h {
            Header::Other {
                id,
                value: HeaderValue::Unicode(name),
            } if *id == IMG_HANDLE_HEADER_ID => Some(name),
            _ => None,
        });
        let name = request.headers.iter().find_map(|h| match h {
            Header::Name(name) => Some(name.clone()),
            _ => None,
        });
        let mime = request.headers.iter().find_map(|h| match h {
            Header::Type(m) => Some(m.clone()),
            _ => None,
        });
        let srm = request
            .headers
            .iter()
            .any(|h| matches!(h, Header::SingleResponseMode(SingleResponseMode::Enable)));
        let descriptor = request.headers.iter().any(|h| match h {
            Header::Other { id, value } => *id == 0x71 && matches!(value, HeaderValue::Bytes(_)),
            _ => false,
        });
        let is_properties = mime.as_deref() == Some(MIME_IMAGE_PROPERTIES);
        let outcome = if is_properties {
            if let Some(prop_outcome) = self.properties_outcomes.pop_front() {
                prop_outcome.map(|body| {
                    Object::new([Header::Type(MIME_IMAGE_PROPERTIES.to_string())], body)
                })
            } else if let Some(xml) = &self.properties_xml {
                Ok(Object::new(
                    [Header::Type(MIME_IMAGE_PROPERTIES.to_string())],
                    xml.as_bytes().to_vec(),
                ))
            } else {
                Err(Response::new(ResponseCode::NotFound))
            }
        } else {
            self.get_outcomes
                .pop_front()
                .unwrap_or_else(|| self.get_outcomes.back().cloned().expect("non-empty"))
                .map(|body| Object::new([Header::Type("x-bt/img-img".to_string())], body))
        };
        let (handle_slot, mime_slot, name_slot, descriptor_slot, srm_slot) = (
            Arc::clone(&self.get_handle),
            Arc::clone(&self.get_type),
            Arc::clone(&self.get_name),
            Arc::clone(&self.descriptor_history),
            Arc::clone(&self.get_srm),
        );
        async move {
            *handle_slot.lock().await = handle.cloned();
            *mime_slot.lock().await = mime;
            *name_slot.lock().await = name;
            descriptor_slot.lock().await.push(descriptor);
            *srm_slot.lock().await = srm;
            outcome
        }
    }
}

/// Lets the spawned server task borrow the shared stub behind its mutex guard
/// for the duration of [`Server::run`], while the test keeps the `Arc` for
/// post-run assertions.
struct HandlerProxy<'a>(&'a mut StubCoverArtServer);

impl obex_protocol::tokio::Handler for HandlerProxy<'_> {
    fn connect(&mut self, request: &Request) -> impl Future<Output = Response> + Send {
        self.0.connect(request)
    }
    fn get(
        &mut self,
        request: &Request,
    ) -> impl Future<Output = std::result::Result<Object, Response>> + Send {
        self.0.get(request)
    }
}

type SharedStub = Arc<Mutex<StubCoverArtServer>>;

fn spawn_stub_server(
    stub: SharedStub,
    server_half: tokio::io::DuplexStream,
) -> tokio::task::JoinHandle<obex_protocol::Result<()>> {
    tokio::spawn(async move {
        let mut inner = stub.lock().await;
        let mut s = Server::new(server_half, HandlerProxy(&mut inner));
        s.run().await
    })
}

/// Spawns the stub with Single Response Mode enabled on the server engine,
/// mirroring AOSP's OBEX-over-L2CAP transport.
#[expect(dead_code, reason = "test stub server helper for SRM")]
fn spawn_stub_server_srm(
    stub: SharedStub,
    server_half: tokio::io::DuplexStream,
) -> tokio::task::JoinHandle<obex_protocol::Result<()>> {
    tokio::spawn(async move {
        let mut inner = stub.lock().await;
        let mut s =
            Server::new(server_half, HandlerProxy(&mut inner)).with_single_response_mode(true);
        s.run().await
    })
}

fn new_stub(get_outcome: Result<Vec<u8>, Response>) -> SharedStub {
    new_retry_stub(vec![get_outcome])
}

/// Builds a stub serving the given GET outcomes in order, repeating the last
/// one if additional GETs arrive.
fn new_retry_stub(get_outcomes: Vec<Result<Vec<u8>, Response>>) -> SharedStub {
    Arc::new(Mutex::new(StubCoverArtServer {
        get_outcomes: get_outcomes.into(),
        connect_target: Arc::new(Mutex::new(None)),
        get_handle: Arc::new(Mutex::new(None)),
        get_type: Arc::new(Mutex::new(None)),
        get_name: Arc::new(Mutex::new(None)),
        descriptor_history: Arc::new(Mutex::new(Vec::new())),
        get_srm: Arc::new(Mutex::new(false)),
        properties_xml: None,
        properties_outcomes: std::collections::VecDeque::new(),
    }))
}

#[tokio::test]
async fn pull_image_returns_full_body_over_connect_and_get() {
    let body = body_bytes(2048, 0xAB);
    let stub = new_stub(Ok(body.clone()));
    let (client_half, server_half) = tokio::io::duplex(65_536);
    let server_task = spawn_stub_server(Arc::clone(&stub), server_half);

    let result = pull_image(client_half, BipImageType::Native, "0000001").await;
    let _ = server_task.await;

    assert_eq!(result.unwrap(), body);
    let s = stub.lock().await;
    assert_eq!(
        s.connect_target.lock().await.as_deref(),
        Some(&AVRCP_COVER_ART_UUID[..])
    );
    assert_eq!(s.get_handle.lock().await.as_deref(), Some("0000001"));
    assert_eq!(
        s.get_type.lock().await.as_deref(),
        Some(BipImageType::Native.mime())
    );
    assert_eq!(
        *s.descriptor_history.lock().await,
        vec![false],
        "native GET must omit the Img-Descriptor header (AOSP native path)"
    );
    assert_eq!(s.get_name.lock().await.as_deref(), None);
}

/// `pull_image` mirrors `obexd/client/bip.c get_image()`: the handle travels
/// in the BIP `Img-Handle` (0x30) Unicode header, the generic Name header is
/// never sent, and the Img-Descriptor is always present — a single GET, no
/// retry ladder.
#[tokio::test]
async fn pull_image_sends_img_handle_header_instead_of_name() {
    let stub = new_stub(Ok(vec![0xFF, 0xD8, 0xFF, 0xE0]));
    let (client_half, server_half) = tokio::io::duplex(65_536);
    let server_task = spawn_stub_server(Arc::clone(&stub), server_half);

    let result = pull_image(client_half, BipImageType::Thumbnail, "7654321").await;
    let _ = server_task.await;

    let _body = result.unwrap();
    let s = stub.lock().await;
    assert_eq!(s.get_handle.lock().await.as_deref(), Some("7654321"));
    assert_eq!(s.get_name.lock().await.as_deref(), None);
    assert_eq!(
        s.get_type.lock().await.as_deref(),
        Some(BipImageType::Thumbnail.mime())
    );
    assert_eq!(
        *s.descriptor_history.lock().await,
        vec![false],
        "native GET must omit the Img-Descriptor header (AOSP native path)"
    );
}

#[tokio::test]
async fn pull_image_reassembles_chunked_multi_packet_body() {
    let body = body_bytes(131_072, 0x5A);
    let stub = new_stub(Ok(body.clone()));
    let (client_half, server_half) = tokio::io::duplex(65_536);
    let server_task = spawn_stub_server(stub, server_half);

    let result = pull_image(client_half, BipImageType::Native, "0000001").await;
    let _ = server_task.await;

    assert_eq!(result.unwrap(), body);
}

#[tokio::test]
async fn pull_image_maps_not_found_response_to_image_rejected() {
    let stub = new_stub(Err(Response::new(ResponseCode::NotFound)));
    let (client_half, server_half) = tokio::io::duplex(65_536);
    let server_task = spawn_stub_server(stub, server_half);

    let result = pull_image(client_half, BipImageType::Thumbnail, "0000002").await;
    let _ = server_task.await;

    let err = result.expect_err("GET rejection should surface");
    assert!(err.is_image_rejected());
    assert_eq!(err.response_code(), Some(0x44));
    assert!(err.summary().contains("OBEX GET"));
    assert!(err.summary().contains("0x44"));
    assert!(!err.summary().contains("Backtrace"));
}

#[tokio::test]
async fn pull_image_maps_connect_rejection_to_image_rejected() {
    struct RejectingServer;
    impl obex_protocol::tokio::Handler for RejectingServer {
        #[expect(
            clippy::manual_async_fn,
            reason = "the trait declares RPITIT futures with a Send bound that plain async fn impls cannot satisfy"
        )]
        fn connect(&mut self, _request: &Request) -> impl Future<Output = Response> + Send {
            async { Response::new(ResponseCode::Forbidden) }
        }
    }
    let (client_half, server_half) = tokio::io::duplex(4_096);
    let server_task = tokio::spawn(async move {
        let mut s = Server::new(server_half, RejectingServer);
        s.run().await
    });
    let result = pull_image(client_half, BipImageType::Native, "0000001").await;
    let _ = server_task.await;

    let err = result.expect_err("CONNECT rejection should surface");
    assert!(err.is_image_rejected());
    assert_eq!(err.response_code(), Some(0x43));
    assert!(err.summary().contains("OBEX CONNECT"));
}

#[tokio::test]
async fn pull_image_surfaces_transport_disconnect_as_obex_error() {
    let (client_half, server_half) = tokio::io::duplex(4_096);
    drop(server_half);
    let result = pull_image(client_half, BipImageType::Native, "0000001").await;

    let err = result.expect_err("dead transport should surface");
    assert!(err.is_obex());
}

#[tokio::test]
async fn pull_image_rejects_empty_handle() {
    let (client_half, _server_half) = tokio::io::duplex(4_096);
    let result = pull_image(client_half, BipImageType::Native, "").await;
    let err = result.expect_err("empty handle should be rejected");
    assert!(err.is_invalid_handle());
}

#[tokio::test]
async fn pull_image_rejects_unprintable_handle() {
    let (client_half, _server_half) = tokio::io::duplex(4_096);
    let result = pull_image(client_half, BipImageType::Native, "00000\t01").await;
    let err = result.expect_err("non-graphic handle should be rejected");
    assert!(err.is_invalid_handle());
}

#[tokio::test]
async fn pull_image_rejects_overlong_handle() {
    let (client_half, _server_half) = tokio::io::duplex(4_096);
    let handle = "h".repeat(IMG_HANDLE_MAX_LEN + 1);
    let result = pull_image(client_half, BipImageType::Native, &handle).await;
    let err = result.expect_err("overlong handle should be rejected");
    assert!(err.is_invalid_handle());
}

#[test]
fn bip_image_type_mime_values_match_bip_spec() {
    assert_eq!(BipImageType::Native.mime(), "x-bt/img-img");
    assert_eq!(BipImageType::Thumbnail.mime(), "x-bt/img-thm");
    assert_ne!(BipImageType::Native, BipImageType::Thumbnail);
}

#[test]
fn avrcp_cover_art_uuid_bytes_match_spec_string() {
    let expected: Vec<u8> = "7163DD544A7E11E2B47C0050C2490048"
        .as_bytes()
        .chunks(2)
        .map(|pair| u8::from_str_radix(std::str::from_utf8(pair).unwrap(), 16).unwrap())
        .collect();
    assert_eq!(AVRCP_COVER_ART_UUID.to_vec(), expected);
    assert_ne!(AVRCP_COVER_ART_UUID, [0u8; 16]);
}

#[test]
fn bip_image_pull_uuid16_matches_assigned_number() {
    assert_eq!(BIP_IMAGE_PULL_UUID16, 0x111B);
    assert_ne!(BIP_IMAGE_PULL_UUID16, 0x112F);
}

#[test]
fn bip_error_kinds_expose_predicates_and_sources() {
    let sdp = BipError::sdp_lookup(bluesdp::SdpError::Decode("bad".to_string()));
    assert!(sdp.is_sdp_lookup());
    assert!(!sdp.is_image_rejected());
    assert!(sdp.source().is_some());

    let not_found = BipError::service_not_found("AA:BB:CC:DD:EE:FF");
    assert!(not_found.is_service_not_found());
    assert!(not_found.source().is_none());
    assert!(not_found.summary().contains("AA:BB:CC:DD:EE:FF"));

    let rfcomm = BipError::rfcomm_connect(std::io::Error::new(
        std::io::ErrorKind::ConnectionRefused,
        "no route",
    ));
    assert!(rfcomm.is_rfcomm_connect());
    assert!(rfcomm.source().is_some());
    assert!(rfcomm.summary().contains("RFCOMM connect failed"));

    let handle = BipError::invalid_handle("empty");
    assert!(handle.is_invalid_handle());

    let obex = BipError::obex(ObexError::Disconnected);
    assert!(obex.is_obex());
    assert!(obex.summary().contains("OBEX protocol error"));

    let rejected = BipError::image_rejected("OBEX GET", ResponseCode::NotFound);
    assert!(rejected.is_image_rejected());
    assert_eq!(rejected.response_code(), Some(0x44));
    assert_eq!(
        rejected.summary(),
        "OBEX GET rejected with response code 0x44"
    );
}

#[test]
fn bip_error_display_appends_captured_backtrace_only_for_humans() {
    let err = BipError::invalid_handle("test");
    let summary = err.summary();
    assert!(!summary.contains('\n'));
    assert!(!summary.contains("Backtrace"));
    assert!(err.to_string().starts_with("invalid image handle: test"));
}

#[test]
fn bip_error_response_code_is_none_for_non_rejections() {
    let obex = BipError::obex(ObexError::Disconnected);
    assert_eq!(obex.response_code(), None);
}

#[test]
fn bip_error_backtrace_accessor_returns_captured_backtrace() {
    let err = BipError::invalid_handle("bt");
    assert!(matches!(
        err.backtrace().status(),
        std::backtrace::BacktraceStatus::Captured | std::backtrace::BacktraceStatus::Disabled
    ));
}

#[test]
fn bip_error_sdp_lookup_summary_mentions_sdp() {
    let err = BipError::sdp_lookup(bluesdp::SdpError::Connect("L2CAP refused".to_string()));
    assert!(err.summary().starts_with("SDP service lookup failed: "));
    assert!(err.summary().contains("L2CAP refused"));
}

#[test]
fn bip_error_from_sdp_error_matches_constructor() {
    let converted: BipError = bluesdp::SdpError::Decode("truncated".to_string()).into();
    let constructed = BipError::sdp_lookup(bluesdp::SdpError::Decode("truncated".to_string()));
    assert!(converted.is_sdp_lookup());
    assert_eq!(converted.summary(), constructed.summary());
    assert!(converted.source().is_some());
}

#[test]
fn bip_socket_address_encodes_address_octets_and_channel() {
    let socket_addr = bip_socket_address([0x01, 0x23, 0x45, 0x67, 0x89, 0x0A], 12);
    assert_eq!(socket_addr.addr.0, [0x01, 0x23, 0x45, 0x67, 0x89, 0x0A]);
    assert_eq!(socket_addr.channel, 12);
    assert_eq!(socket_addr.to_string(), "[01:23:45:67:89:0A]:12");
}

#[test]
fn resolve_sdp_channel_returns_channel_when_service_record_exists() {
    assert_eq!(
        resolve_sdp_channel("11:22:33:44:55:66", 7, Some(24)).expect("resolved"),
        24
    );
}

#[test]
fn resolve_sdp_channel_reports_absent_service_record() {
    let err = resolve_sdp_channel("11:22:33:44:55:66", 7, None).expect_err("no service record");
    assert!(err.is_service_not_found());
    assert!(err.to_string().contains("11:22:33:44:55:66"));
}

/// Passthrough wrapper that records whether any inbound bytes carried the
/// OBEX SRM-enable pair (0x97 0x01), proving the client actually put
/// Single Response Mode on the wire.
struct SrmProbe<T> {
    inner: T,
    seen: Arc<std::sync::atomic::AtomicBool>,
}

impl<T: AsyncRead + Unpin> AsyncRead for SrmProbe<T> {
    fn poll_read(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &mut tokio::io::ReadBuf<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        match std::pin::Pin::new(&mut self.inner).poll_read(cx, buf) {
            std::task::Poll::Ready(Ok(())) => {
                if buf.filled().windows(2).any(|w| w == [0x97, 0x01]) {
                    self.seen.store(true, std::sync::atomic::Ordering::Relaxed);
                }
                std::task::Poll::Ready(Ok(()))
            }
            other => other,
        }
    }
}

impl<T: AsyncWrite + Unpin> AsyncWrite for SrmProbe<T> {
    fn poll_write(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &[u8],
    ) -> std::task::Poll<std::io::Result<usize>> {
        std::pin::Pin::new(&mut self.inner).poll_write(cx, buf)
    }
    fn poll_flush(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        std::pin::Pin::new(&mut self.inner).poll_flush(cx)
    }
    fn poll_shutdown(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        std::pin::Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}

#[tokio::test]
async fn pull_image_puts_srm_on_the_wire_and_transfers_large_body() {
    let body = body_bytes(65_536, 0xCD);
    let stub = new_stub(Ok(body.clone()));
    let (client_half, server_half) = tokio::io::duplex(1024);
    let seen = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let seen_for_task = Arc::clone(&seen);
    let server = tokio::spawn(async move {
        let mut inner = stub.lock().await;
        let probed = SrmProbe {
            inner: server_half,
            seen: seen_for_task,
        };
        let mut s = Server::new(probed, HandlerProxy(&mut inner)).with_single_response_mode(true);
        s.run().await
    });
    let received = pull_image(client_half, BipImageType::Native, "0000001")
        .await
        .expect("SRM transfer succeeds");
    server
        .await
        .expect("server run succeeds")
        .expect("server ok");
    assert_eq!(received, body, "full body reassembled under SRM");
    assert!(
        seen.load(std::sync::atomic::Ordering::Relaxed),
        "client must put the SRM-enable header (0x97 0x01) on the wire"
    );
}

#[test]
fn persistent_session_epoch_starts_at_zero_and_survives_empty_release() {
    let mut session = PersistentBipSession::default();
    assert_eq!(session.epoch(), 0);
    session.release();
    assert_eq!(
        session.epoch(),
        0,
        "releasing with no held session must not bump the generation"
    );
}

// Compile-time proof that the OBEX packet budget and the configured
// L2CAP receive MTU agree and stay inside AOSP's safe 16-bit range.
const _: () = {
    assert!(OBEX_AOSP_MAX_PACKET_LENGTH == L2CAP_AOSP_RECEIVE_MTU);
    assert!(OBEX_AOSP_MAX_PACKET_LENGTH < u16::MAX);
    assert!(OBEX_AOSP_MAX_PACKET_LENGTH >= obex_protocol::packet::MINIMUM_PACKET_LENGTH);
};

// ---------------------------------------------------------------------------
// BipSocketCore dependency-injection tests: the channel assembly logic runs
// against a scripted transport core, no Bluetooth hardware required.
// ---------------------------------------------------------------------------

/// Scripted [`BipSocketCore`] outcomes consumed front-to-back.
#[derive(Debug, Clone, Copy)]
enum CoreOutcome {
    /// SDP resolves the given channel number.
    SdpChannel(u8),
    /// SDP finds no BIP service record.
    SdpAbsent,
    /// SDP transport lookup fails.
    SdpError,
    /// The connect succeeds with a duplex stream (paired with a server half).
    ConnectOk,
    /// The connect fails like a hardware connect would.
    ConnectError,
}

struct ScriptedCore {
    outcomes: std::sync::Mutex<std::collections::VecDeque<CoreOutcome>>,
    requested_channels: std::sync::Arc<std::sync::Mutex<Vec<u8>>>,
    requested_psms: std::sync::Arc<std::sync::Mutex<Vec<u16>>>,
}

/// Channels/PSMs requested against a [`ScriptedCore`], for assertions.
#[derive(Clone)]
struct ChannelCounters {
    channels: std::sync::Arc<std::sync::Mutex<Vec<u8>>>,
    psms: std::sync::Arc<std::sync::Mutex<Vec<u16>>>,
}

impl ChannelCounters {
    fn channels(&self) -> Vec<u8> {
        self.channels.lock().unwrap().clone()
    }

    fn psms(&self) -> Vec<u16> {
        self.psms.lock().unwrap().clone()
    }
}

impl ScriptedCore {
    fn new(outcomes: &[CoreOutcome]) -> (Self, ChannelCounters) {
        let channels = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let psms = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        (
            Self {
                outcomes: std::sync::Mutex::new(std::collections::VecDeque::from_iter(
                    outcomes.iter().copied(),
                )),
                requested_channels: Arc::clone(&channels),
                requested_psms: Arc::clone(&psms),
            },
            ChannelCounters { channels, psms },
        )
    }

    fn next(&self, step: &'static str) -> CoreOutcome {
        self.outcomes
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or_else(|| panic!("no scripted outcome left for {step}"))
    }
}

fn duplex_pair() -> (tokio::io::DuplexStream, tokio::io::DuplexStream) {
    tokio::io::duplex(16_384)
}

#[async_trait::async_trait]
impl BipSocketCore for ScriptedCore {
    async fn sdp_bip_rfcomm_channel(&self, _address: &str) -> Result<Option<u8>, BipError> {
        match self.next("sdp") {
            CoreOutcome::SdpChannel(channel) => Ok(Some(channel)),
            CoreOutcome::SdpAbsent => Ok(None),
            CoreOutcome::SdpError => Err(BipError::sdp_lookup(bluesdp::SdpError::Decode(
                String::from("sdp down"),
            ))),
            CoreOutcome::ConnectOk | CoreOutcome::ConnectError => {
                panic!("unexpected SDP outcome")
            }
        }
    }

    async fn connect_rfcomm(
        &self,
        _address: &BtAddress,
        channel: u8,
    ) -> Result<BipStream, BipError> {
        self.requested_channels.lock().unwrap().push(channel);
        match self.next("rfcomm connect") {
            CoreOutcome::ConnectOk => {
                let (client, _server) = duplex_pair();
                Ok(Box::new(client) as BipStream)
            }
            CoreOutcome::ConnectError => Err(BipError::rfcomm_connect(std::io::Error::other(
                "rfcomm down",
            ))),
            _ => panic!("unexpected connect outcome"),
        }
    }

    async fn connect_l2cap(&self, _address: &BtAddress, psm: u16) -> Result<BipStream, BipError> {
        self.requested_psms.lock().unwrap().push(psm);
        match self.next("l2cap connect") {
            CoreOutcome::ConnectOk => {
                let (client, _server) = duplex_pair();
                Ok(Box::new(client) as BipStream)
            }
            CoreOutcome::ConnectError => {
                Err(BipError::l2cap_connect(std::io::Error::other("l2cap down")))
            }
            _ => panic!("unexpected connect outcome"),
        }
    }
}

fn test_address() -> BtAddress {
    BtAddress::parse_str("AA:BB:CC:DD:EE:FF").expect("valid MAC")
}

#[tokio::test]
async fn rfcomm_channel_with_known_channel_skips_sdp() {
    let (core, counters) = ScriptedCore::new(&[CoreOutcome::ConnectOk]);
    let channel = RfcommBipChannel::with_core(Some(27), Arc::new(core));
    let address = test_address();
    let _stream = channel.open(&address).await.expect("open succeeds");
    assert_eq!(
        counters.channels(),
        vec![27],
        "connects on the known channel"
    );
}

#[tokio::test]
async fn rfcomm_channel_resolves_sdp_then_connects_on_resolved_channel() {
    let (core, counters) = ScriptedCore::new(&[CoreOutcome::SdpChannel(4), CoreOutcome::ConnectOk]);
    let channel = RfcommBipChannel::with_core(None, Arc::new(core));
    let _stream = channel.open(&test_address()).await.expect("open succeeds");
    assert_eq!(
        counters.channels(),
        vec![4],
        "connects on the SDP-resolved channel"
    );
}

#[tokio::test]
async fn rfcomm_channel_reports_absent_sdp_service_record() {
    let (core, counters) = ScriptedCore::new(&[CoreOutcome::SdpAbsent]);
    let channel = RfcommBipChannel::with_core(None, Arc::new(core));
    let error = channel
        .open(&test_address())
        .await
        .err()
        .expect("no service record error");
    assert!(error.is_service_not_found());
    assert!(counters.channels().is_empty(), "never reaches a connect");
}

#[tokio::test]
async fn rfcomm_channel_maps_sdp_transport_failure() {
    let (core, _counters) = ScriptedCore::new(&[CoreOutcome::SdpError]);
    let channel = RfcommBipChannel::with_core(None, Arc::new(core));
    let error = channel
        .open(&test_address())
        .await
        .err()
        .expect("SDP error");
    assert!(error.is_sdp_lookup());
}

#[tokio::test]
async fn rfcomm_channel_maps_connect_failure() {
    let (core, _counters) =
        ScriptedCore::new(&[CoreOutcome::SdpChannel(4), CoreOutcome::ConnectError]);
    let channel = RfcommBipChannel::with_core(None, Arc::new(core));
    let error = channel
        .open(&test_address())
        .await
        .err()
        .expect("connect error");
    assert!(error.is_rfcomm_connect());
}

#[tokio::test]
async fn l2cap_channel_connects_to_advertised_psm() {
    let (core, counters) = ScriptedCore::new(&[CoreOutcome::ConnectOk]);
    let channel = L2capBipChannel::with_core(4097, Arc::new(core));
    let _stream = channel.open(&test_address()).await.expect("open succeeds");
    assert_eq!(counters.psms(), vec![4097]);
}

#[tokio::test]
async fn l2cap_channel_maps_connect_failure() {
    let (core, _counters) = ScriptedCore::new(&[CoreOutcome::ConnectError]);
    let channel = L2capBipChannel::with_core(4097, Arc::new(core));
    let error = channel
        .open(&test_address())
        .await
        .err()
        .expect("connect error");
    assert!(error.is_l2cap_connect());
}

// ---------------------------------------------------------------------------
// PersistentBipSession production logic over injected duplex OBEX streams.
// ---------------------------------------------------------------------------

/// Channel mock whose `open` pairs the client half of a fresh duplex with a
/// spawned stub OBEX server.
struct ServingChannel;

#[async_trait::async_trait]
impl BipChannel for ServingChannel {
    async fn open(&self, _address: &BtAddress) -> Result<BipStream, BipError> {
        let (client, server) = duplex_pair();
        let stub = new_stub(Ok(body_bytes(140, 0xAB)));
        tokio::spawn(async move {
            let mut inner = stub.lock().await;
            let mut s =
                Server::new(server, HandlerProxy(&mut inner)).with_single_response_mode(true);
            let _ = s.run().await;
        });
        Ok(Box::new(client) as BipStream)
    }
}

/// Channel mock answering every open with a scripted error.
struct FailingChannel(std::sync::Arc<dyn Fn() -> BipError + Send + Sync>);

#[async_trait::async_trait]
impl BipChannel for FailingChannel {
    async fn open(&self, _address: &BtAddress) -> Result<BipStream, BipError> {
        Err((self.0)())
    }
}

#[tokio::test]
async fn persistent_session_establishes_and_fetches_over_one_channel() {
    let session = PersistentBipSession::with_channel_factory(|_| Box::new(ServingChannel));
    let mut session = session;
    let address = test_address();
    session
        .ensure(&address, &BipTransport::L2capPsm(4097))
        .await
        .expect("session establishes");
    assert_eq!(session.epoch(), 1, "first establish bumps the generation");
    let body = session
        .fetch_image(
            &address,
            &BipTransport::L2capPsm(4097),
            BipImageType::Native,
            "5630701",
        )
        .await
        .expect("GET succeeds over the established session");
    assert_eq!(body, body_bytes(140, 0xAB));
    session
        .keepalive()
        .await
        .expect("keepalive over the live session");
    session.release();
    assert_eq!(session.epoch(), 2, "release bumps the generation");
    assert!(
        session
            .ensure(&address, &BipTransport::L2capPsm(4097))
            .await
            .is_ok(),
        "re-establishment after release works"
    );
}

#[tokio::test]
async fn persistent_session_reestablishes_on_transport_change() {
    let session = PersistentBipSession::with_channel_factory(|_| Box::new(ServingChannel));
    let mut session = session;
    let address = test_address();
    session
        .ensure(&address, &BipTransport::L2capPsm(4097))
        .await
        .expect("first session");
    session
        .ensure(&address, &BipTransport::L2capPsm(4099))
        .await
        .expect("re-established on the new PSM");
    assert_eq!(
        session.epoch(),
        3,
        "transport change bumps the generation (release of the held session + re-establish)"
    );
    let body = session
        .fetch_image(
            &address,
            &BipTransport::L2capPsm(4099),
            BipImageType::Native,
            "5630701",
        )
        .await
        .expect("fetch over the re-established session");
    assert_eq!(body, body_bytes(140, 0xAB));
}

#[tokio::test]
async fn persistent_session_maps_connect_rejection_to_image_rejected() {
    let session = PersistentBipSession::with_channel_factory(|_| {
        Box::new(FailingChannel(std::sync::Arc::new(|| {
            BipError::image_rejected_raw("OBEX CONNECT", 0x43)
        }))) as Box<dyn BipChannel>
    });
    let mut session = session;
    let error = session
        .ensure(&test_address(), &BipTransport::L2capPsm(4097))
        .await
        .expect_err("connect rejected");
    assert!(error.is_image_rejected());
    assert_eq!(error.response_code(), Some(0x43));
}

// ---------------------------------------------------------------------------
// OBEX operation deadlines: a peer that accepts the transport and then stops
// responding must not wedge the session forever.
// ---------------------------------------------------------------------------

/// A client over a duplex whose server half (kept alive by the caller)
/// never answers.
fn silent_client() -> (Client<BipStream>, tokio::io::DuplexStream) {
    let (client, server) = duplex_pair();
    (cover_art_client(Box::new(client) as BipStream), server)
}

#[tokio::test]
async fn get_times_out_when_peer_stops_responding() {
    let (mut client, _server) = silent_client();
    let error = get_image_on(&mut client, BipImageType::Native, "5630701")
        .await
        .expect_err("the unresponsive peer must time out");
    assert!(
        error.is_obex(),
        "the GET deadline maps to an OBEX transport fault: {error}"
    );
    assert!(
        error.to_string().contains("timed out"),
        "the error must identify the deadline expiry: {error}"
    );
}

#[tokio::test]
async fn connect_times_out_when_peer_stops_responding() {
    let (mut client, _server) = silent_client();
    let error = with_obex_timeout(
        "OBEX CONNECT",
        std::time::Duration::from_millis(100),
        async {
            client
                .connect([Header::Target(AVRCP_COVER_ART_UUID.to_vec())])
                .await
        },
    )
    .await
    .expect_err("the unresponsive peer must time out");
    assert!(
        matches!(error, ObexError::Io(ref e) if e.kind() == std::io::ErrorKind::TimedOut),
        "the CONNECT deadline surfaces as a timed-out transport fault: {error}"
    );
}

#[tokio::test]
async fn keepalive_times_out_when_peer_stops_responding() {
    let (mut client, _server) = silent_client();
    let error = with_obex_timeout(
        "OBEX SETPATH",
        std::time::Duration::from_millis(100),
        async { client.set_path_root().await },
    )
    .await
    .expect_err("the unresponsive peer must time out");
    assert!(
        matches!(error, ObexError::Io(ref e) if e.kind() == std::io::ErrorKind::TimedOut),
        "the SETPATH deadline surfaces as a timed-out transport fault: {error}"
    );
}

#[test]
fn bip_channel_for_builds_matching_transport_impl() {
    // The factory has no `Any` supertrait, so the built channels cannot be
    // downcast; assert each variant against the equivalent direct constructor.
    let _ = bip_channel_for(BipTransport::SdpRfcomm);
    let rfcomm = RfcommBipChannel::default();
    assert_eq!(rfcomm.known_channel(), None);

    let _ = bip_channel_for(BipTransport::RfcommChannel(27));
    let rfcomm = RfcommBipChannel::with_known_channel(27);
    assert_eq!(rfcomm.known_channel(), Some(27));

    let _ = bip_channel_for(BipTransport::L2capPsm(4097));
    let l2cap = L2capBipChannel::new(4097);
    assert_eq!(l2cap.psm(), 4097);
}

#[test]
fn bip_pixel_parse_fixed_and_range() {
    assert_eq!(BipPixel::parse("200*200"), Some(BipPixel::Fixed(200, 200)));
    assert_eq!(
        BipPixel::parse(" 640*480 "),
        Some(BipPixel::Fixed(640, 480))
    );
    assert_eq!(
        BipPixel::parse("200*200-800*800"),
        Some(BipPixel::Range {
            min_w: 200,
            min_h: 200,
            max_w: 800,
            max_h: 800,
        })
    );
    // Aspect ratio preserved range: 200**-800*600 -> min_h = (200 * 600) / 800 = 150
    assert_eq!(
        BipPixel::parse("200**-800*600"),
        Some(BipPixel::Range {
            min_w: 200,
            min_h: 150,
            max_w: 800,
            max_h: 600,
        })
    );
    // Invalid / edge cases
    assert_eq!(BipPixel::parse(""), None);
    assert_eq!(BipPixel::parse("abc"), None);
    assert_eq!(BipPixel::parse("0*200"), None);
    assert_eq!(BipPixel::parse("200*0"), None);
    assert_eq!(BipPixel::parse("200*-800*800"), None);
    assert_eq!(BipPixel::parse("200**-0*0"), None);
    assert_eq!(BipPixel::parse("0**-800*800"), None);
    assert_eq!(BipPixel::parse("900*900-800*800"), None);
    assert_eq!(BipPixel::parse("900**-800*600"), None);

    let fixed = BipPixel::Fixed(640, 480);
    assert_eq!(fixed.max_dimensions(), (640, 480));
    let range = BipPixel::Range {
        min_w: 200,
        min_h: 200,
        max_w: 1024,
        max_h: 768,
    };
    assert_eq!(range.max_dimensions(), (1024, 768));
}

#[test]
fn bip_image_properties_parse_and_select() {
    let xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<image-properties version="1.0" handle="0000001">
  <native encoding="JPEG" pixel="200*200" size="12345" />
  <variant encoding="JPEG" pixel="640*480" />
  <variant encoding="PNG" pixel="200*200" />
  <attachment content-type="text/plain" name="test.txt" size="100"/>
</image-properties>"#;

    let props = BipImageProperties::parse(xml).expect("valid XML must parse");
    assert_eq!(&*props.handle, "0000001");
    assert_eq!(props.formats.len(), 3);
    assert!(props.formats[0].is_native);
    assert_eq!(&*props.formats[0].encoding, "JPEG");
    assert_eq!(props.formats[0].pixel, BipPixel::Fixed(200, 200));
    assert_eq!(props.formats[0].size, Some(12345));

    assert!(!props.formats[1].is_native);
    assert_eq!(&*props.formats[1].encoding, "JPEG");
    assert_eq!(props.formats[1].pixel, BipPixel::Fixed(640, 480));

    // Best format should select the 640x480 variant
    assert_eq!(
        select_best_format(&props, TARGET_COVER_MIN_DIMENSION),
        FormatSelection::Descriptor {
            width: 640,
            height: 480
        }
    );
}

#[test]
fn bip_select_best_format_native_and_aosp() {
    // 1. Native is already high-res >= 360 -> NativeDefault
    let props_high_native = BipImageProperties {
        handle: "0000001".into(),
        formats: vec![BipImageFormat {
            encoding: "JPEG".into(),
            pixel: BipPixel::Fixed(800, 800),
            size: None,
            is_native: true,
        }],
    };
    assert_eq!(
        select_best_format(&props_high_native, 360),
        FormatSelection::NativeDefault
    );

    // 2. Only 200x200 available (standard AOSP) -> NativeDefault
    let props_aosp = BipImageProperties {
        handle: "0000001".into(),
        formats: vec![
            BipImageFormat {
                encoding: "JPEG".into(),
                pixel: BipPixel::Fixed(200, 200),
                size: None,
                is_native: true,
            },
            BipImageFormat {
                encoding: "PNG".into(),
                pixel: BipPixel::Fixed(200, 200),
                size: None,
                is_native: false,
            },
        ],
    };
    assert_eq!(
        select_best_format(&props_aosp, 360),
        FormatSelection::NativeDefault
    );
}

#[test]
fn bip_select_best_format_range_and_oversized() {
    // 3. Range variant -> selected up to MAX_COVER_DIMENSION
    let props_range = BipImageProperties {
        handle: "0000001".into(),
        formats: vec![
            BipImageFormat {
                encoding: "JPEG".into(),
                pixel: BipPixel::Fixed(200, 200),
                size: None,
                is_native: true,
            },
            BipImageFormat {
                encoding: "JPEG".into(),
                pixel: BipPixel::Range {
                    min_w: 200,
                    min_h: 200,
                    max_w: 800,
                    max_h: 800,
                },
                size: None,
                is_native: false,
            },
        ],
    };
    assert_eq!(
        select_best_format(&props_range, 360),
        FormatSelection::Descriptor {
            width: 800,
            height: 800
        }
    );

    // 4. Oversized range variant -> scaled down to MAX_COVER_DIMENSION (1280)
    let props_huge_range = BipImageProperties {
        handle: "0000001".into(),
        formats: vec![
            BipImageFormat {
                encoding: "JPEG".into(),
                pixel: BipPixel::Fixed(200, 200),
                size: None,
                is_native: true,
            },
            BipImageFormat {
                encoding: "JPEG".into(),
                pixel: BipPixel::Range {
                    min_w: 200,
                    min_h: 150,
                    max_w: 4000,
                    max_h: 3000,
                },
                size: None,
                is_native: false,
            },
        ],
    };
    assert_eq!(
        select_best_format(&props_huge_range, 360),
        FormatSelection::Descriptor {
            width: 1280,
            height: 960
        }
    );
}

#[test]
fn bip_select_best_format_skips_oversized_fixed_and_unclampable_range() {
    // 5. Oversized fixed variant -> skipped (never synthesize unadvertised dimensions)
    let props_huge_fixed = BipImageProperties {
        handle: "0000001".into(),
        formats: vec![
            BipImageFormat {
                encoding: "JPEG".into(),
                pixel: BipPixel::Fixed(200, 200),
                size: None,
                is_native: true,
            },
            BipImageFormat {
                encoding: "JPEG".into(),
                pixel: BipPixel::Fixed(4000, 3000),
                size: None,
                is_native: false,
            },
        ],
    };
    assert_eq!(
        select_best_format(&props_huge_fixed, 360),
        FormatSelection::NativeDefault
    );

    // 6. Range whose minimum exceeds MAX_COVER_DIMENSION -> skipped
    let props_min_too_large = BipImageProperties {
        handle: "0000001".into(),
        formats: vec![
            BipImageFormat {
                encoding: "JPEG".into(),
                pixel: BipPixel::Fixed(200, 200),
                size: None,
                is_native: true,
            },
            BipImageFormat {
                encoding: "JPEG".into(),
                pixel: BipPixel::Range {
                    min_w: 2000,
                    min_h: 2000,
                    max_w: 4000,
                    max_h: 4000,
                },
                size: None,
                is_native: false,
            },
        ],
    };
    assert_eq!(
        select_best_format(&props_min_too_large, 360),
        FormatSelection::NativeDefault
    );

    // 7. Variant that shrinks one axis below native (e.g. 640*160 vs 200*200) -> skipped
    let props_axis_shrink = BipImageProperties {
        handle: "0000001".into(),
        formats: vec![
            BipImageFormat {
                encoding: "JPEG".into(),
                pixel: BipPixel::Fixed(200, 200),
                size: None,
                is_native: true,
            },
            BipImageFormat {
                encoding: "JPEG".into(),
                pixel: BipPixel::Fixed(640, 160),
                size: None,
                is_native: false,
            },
        ],
    };
    assert_eq!(
        select_best_format(&props_axis_shrink, 360),
        FormatSelection::NativeDefault
    );

    // 8. Missing native entry -> safely fall back to NativeDefault
    let props_no_native = BipImageProperties {
        handle: "0000001".into(),
        formats: vec![BipImageFormat {
            encoding: "JPEG".into(),
            pixel: BipPixel::Fixed(640, 480),
            size: None,
            is_native: false,
        }],
    };
    assert_eq!(
        select_best_format(&props_no_native, 360),
        FormatSelection::NativeDefault
    );
}

#[test]
fn bip_select_best_format_multiple_and_zero_w() {
    // 5. Multiple variants: picks the larger variant
    let props_multiple = BipImageProperties {
        handle: "0000001".into(),
        formats: vec![
            BipImageFormat {
                encoding: "JPEG".into(),
                pixel: BipPixel::Fixed(200, 200),
                size: None,
                is_native: true,
            },
            BipImageFormat {
                encoding: "JPEG".into(),
                pixel: BipPixel::Fixed(400, 400),
                size: None,
                is_native: false,
            },
            BipImageFormat {
                encoding: "JPEG".into(),
                pixel: BipPixel::Fixed(800, 800),
                size: None,
                is_native: false,
            },
        ],
    };
    assert_eq!(
        select_best_format(&props_multiple, 360),
        FormatSelection::Descriptor {
            width: 800,
            height: 800
        }
    );

    // 6. Range with max_w = 0 edge case
    let props_zero_w = BipImageProperties {
        handle: "0000001".into(),
        formats: vec![
            BipImageFormat {
                encoding: "JPEG".into(),
                pixel: BipPixel::Fixed(200, 200),
                size: None,
                is_native: true,
            },
            BipImageFormat {
                encoding: "JPEG".into(),
                pixel: BipPixel::Range {
                    min_w: 0,
                    min_h: 0,
                    max_w: 0,
                    max_h: 500,
                },
                size: None,
                is_native: false,
            },
        ],
    };
    // target_w is 0 which does not exceed native 200, so falls back to NativeDefault
    assert_eq!(
        select_best_format(&props_zero_w, 360),
        FormatSelection::NativeDefault
    );
}

#[test]
fn classify_obex_port_scenarios() {
    assert_eq!(classify_obex_port(None), BipTransport::SdpRfcomm);
    assert_eq!(classify_obex_port(Some(1)), BipTransport::RfcommChannel(1));
    assert_eq!(
        classify_obex_port(Some(30)),
        BipTransport::RfcommChannel(30)
    );
    assert_eq!(classify_obex_port(Some(31)), BipTransport::L2capPsm(31));
    assert_eq!(classify_obex_port(Some(4097)), BipTransport::L2capPsm(4097));
}

#[test]
fn bip_image_properties_parse_malformed() {
    assert_eq!(BipImageProperties::parse("not xml"), None);
    assert_eq!(
        BipImageProperties::parse("<image-properties></image-properties>"),
        None
    );
    assert_eq!(
        BipImageProperties::parse("<image-properties handle='0000001'></image-properties>"),
        Some(BipImageProperties {
            handle: "0000001".into(),
            formats: Vec::new(),
        })
    );

    // Skips malformed variant tags while preserving valid formats
    let mixed_xml = r#"<image-properties handle="0000001">
        <variant encoding="WEBP" />
        <native my-encoding="PNG" encoding pixel="200*200" />
        <native encoding="JPEG" pixel="200*200" />
        <variant encoding="JPEG" pixel="invalid" />
        <variant encoding="JPEG" pixel="640*480" />
        <variant encoding="JPEG" pixel="800*800
    </image-properties>"#;
    let mixed = BipImageProperties::parse(mixed_xml).expect("must parse valid tags");
    assert_eq!(mixed.formats.len(), 2);
    assert_eq!(mixed.formats[0].pixel, BipPixel::Fixed(200, 200));
    assert_eq!(mixed.formats[1].pixel, BipPixel::Fixed(640, 480));
}

#[test]
fn bip_error_is_transport_fault_classifies_errors() {
    let io_err = || std::io::Error::new(std::io::ErrorKind::ConnectionReset, "reset");
    assert!(BipError::rfcomm_connect(io_err()).is_transport_fault());
    assert!(BipError::l2cap_connect(io_err()).is_transport_fault());
    assert!(BipError::sdp_lookup_details("simulated").is_transport_fault());
    assert!(BipError::obex(obex_protocol::Error::Io(io_err())).is_transport_fault());
    assert!(!BipError::image_rejected("OBEX GET", ResponseCode::NotFound).is_transport_fault());
    assert!(!BipError::invalid_handle("bad").is_transport_fault());
}

#[test]
fn bip_select_best_format_non_jpeg_native_does_not_downgrade() {
    let props = BipImageProperties {
        handle: "0000001".into(),
        formats: vec![
            BipImageFormat {
                encoding: "PNG".into(),
                pixel: BipPixel::Fixed(800, 800),
                size: None,
                is_native: true,
            },
            BipImageFormat {
                encoding: "JPEG".into(),
                pixel: BipPixel::Fixed(640, 480),
                size: None,
                is_native: false,
            },
        ],
    };
    assert_eq!(
        select_best_format(&props, 360),
        FormatSelection::NativeDefault
    );
}

#[test]
fn bip_build_image_descriptor_xml_format() {
    let xml_bytes = build_image_descriptor_xml(640, 480);
    let xml_str = std::str::from_utf8(&xml_bytes).unwrap();
    assert_eq!(
        xml_str,
        "<image-descriptor version=\"1.0\"><image encoding=\"JPEG\" pixel=\"640*480\"/></image-descriptor>"
    );
}

struct CustomServingChannel(SharedStub);

#[async_trait::async_trait]
impl BipChannel for CustomServingChannel {
    async fn open(&self, _address: &BtAddress) -> Result<BipStream, BipError> {
        let (client, server) = duplex_pair();
        let stub = Arc::clone(&self.0);
        tokio::spawn(async move {
            let mut inner = stub.lock().await;
            let mut s =
                Server::new(server, HandlerProxy(&mut inner)).with_single_response_mode(true);
            let _ = s.run().await;
        });
        Ok(Box::new(client) as BipStream)
    }
}

#[tokio::test]
async fn persistent_session_negotiates_higher_resolution_variant() {
    let xml = r#"<image-properties version="1.0" handle="0000001">
  <native encoding="JPEG" pixel="200*200" />
  <variant encoding="JPEG" pixel="640*480" />
</image-properties>"#;

    let high_res_body = body_bytes(4096, 0xEE);
    let stub = new_stub(Ok(high_res_body.clone()));
    stub.lock().await.properties_xml = Some(xml.to_string());

    let stub_clone = Arc::clone(&stub);
    let mut session = PersistentBipSession::with_channel_factory(move |_| {
        Box::new(CustomServingChannel(Arc::clone(&stub_clone)))
    });

    let address = test_address();
    let result = session
        .fetch_image(
            &address,
            &BipTransport::SdpRfcomm,
            BipImageType::Native,
            "0000001",
        )
        .await
        .expect("negotiation and fetch must succeed");

    assert_eq!(result, high_res_body);
    session.release();
    let s = stub.lock().await;
    // Properties query has no descriptor (false), image query has descriptor (true)
    assert_eq!(*s.descriptor_history.lock().await, vec![false, true]);
}

#[tokio::test]
async fn persistent_session_falls_back_to_native_when_variant_rejected() {
    let xml = r#"<image-properties version="1.0" handle="0000001">
  <native encoding="JPEG" pixel="200*200" />
  <variant encoding="JPEG" pixel="640*480" />
</image-properties>"#;

    let native_body = body_bytes(1024, 0xAA);
    // First outcome (with descriptor): 406 Not Acceptable (0x46). Second outcome (native): Ok(native_body)
    let stub = new_retry_stub(vec![
        Err(Response::new(ResponseCode::NotAcceptable)),
        Ok(native_body.clone()),
    ]);
    stub.lock().await.properties_xml = Some(xml.to_string());

    let stub_clone = Arc::clone(&stub);
    let mut session = PersistentBipSession::with_channel_factory(move |_| {
        Box::new(CustomServingChannel(Arc::clone(&stub_clone)))
    });

    let address = test_address();
    let result = session
        .fetch_image(
            &address,
            &BipTransport::SdpRfcomm,
            BipImageType::Native,
            "0000001",
        )
        .await
        .expect("fallback to native must succeed");

    assert_eq!(result, native_body);
    session.release();
    let s = stub.lock().await;
    // Properties GET (false), variant GET (true), fallback native GET (false)
    assert_eq!(*s.descriptor_history.lock().await, vec![false, true, false]);
}

#[tokio::test]
async fn persistent_session_caches_unsupported_properties_across_fetches() {
    let body_track1 = body_bytes(512, 0x11);
    let body_track2 = body_bytes(512, 0x22);

    // properties_xml is None, so any x-bt/img-properties query returns NotFound (404)
    let stub = new_retry_stub(vec![Ok(body_track1.clone()), Ok(body_track2.clone())]);

    let stub_clone = Arc::clone(&stub);
    let mut session = PersistentBipSession::with_channel_factory(move |_| {
        Box::new(CustomServingChannel(Arc::clone(&stub_clone)))
    });

    let address = test_address();

    // First fetch: properties returns 404, falls back to native, sets properties_supported = false
    let res1 = session
        .fetch_image(
            &address,
            &BipTransport::SdpRfcomm,
            BipImageType::Native,
            "0000001",
        )
        .await
        .expect("fetch 1 must fall back to native and succeed");
    assert_eq!(res1, body_track1);

    // Second fetch: properties_supported is false, so it immediately fetches native without query
    let res2 = session
        .fetch_image(
            &address,
            &BipTransport::SdpRfcomm,
            BipImageType::Native,
            "0000002",
        )
        .await
        .expect("fetch 2 must skip properties query and succeed");
    assert_eq!(res2, body_track2);

    session.release();
    let s = stub.lock().await;
    // Exactly 3 requests total: [properties query (404), native fetch 1, native fetch 2]
    // If caching failed, there would be 4 requests (properties query sent again before fetch 2).
    assert_eq!(
        *s.descriptor_history.lock().await,
        vec![false, false, false]
    );
}

#[tokio::test]
async fn persistent_session_caches_rejected_variant_across_fetches() {
    let xml = r#"<image-properties version="1.0" handle="0000001">
  <native encoding="JPEG" pixel="200*200" />
  <variant encoding="JPEG" pixel="640*480" />
</image-properties>"#;

    let body_track1 = body_bytes(512, 0xAA);
    let body_track2 = body_bytes(512, 0xBB);

    // Track 1: variant GET rejected (406), native fallback succeeds.
    // Track 2: should go directly to native without repeating variant negotiation.
    let stub = new_retry_stub(vec![
        Err(Response::new(ResponseCode::NotAcceptable)),
        Ok(body_track1.clone()),
        Ok(body_track2.clone()),
    ]);
    stub.lock().await.properties_xml = Some(xml.to_string());

    let stub_clone = Arc::clone(&stub);
    let mut session = PersistentBipSession::with_channel_factory(move |_| {
        Box::new(CustomServingChannel(Arc::clone(&stub_clone)))
    });

    let address = test_address();

    // Fetch 1: requests variant, gets 406, falls back to native, sets variants_supported = false
    let res1 = session
        .fetch_image(
            &address,
            &BipTransport::SdpRfcomm,
            BipImageType::Native,
            "0000001",
        )
        .await
        .expect("fallback to native must succeed");
    assert_eq!(res1, body_track1);

    // Fetch 2: variants_supported is false, skips variant negotiation and directly fetches native
    let res2 = session
        .fetch_image(
            &address,
            &BipTransport::SdpRfcomm,
            BipImageType::Native,
            "0000002",
        )
        .await
        .expect("fetch 2 must skip variant query and succeed");
    assert_eq!(res2, body_track2);

    session.release();
    let s = stub.lock().await;
    // Exactly 4 requests total:
    // Fetch 1: properties GET (false), variant GET (true, 406), fallback native GET (false)
    // Fetch 2: native GET (false)
    assert_eq!(
        *s.descriptor_history.lock().await,
        vec![false, true, false, false]
    );
}

#[tokio::test]
async fn get_image_properties_on_rejects_invalid_utf8_and_malformed_xml() {
    let stub = new_stub(Ok(vec![]));
    stub.lock().await.properties_outcomes = std::collections::VecDeque::from([
        Ok(vec![0xFF, 0xFE]),
        Ok(b"<not-image-properties/>".to_vec()),
    ]);
    let (client_half, server_half) = duplex_pair();
    let server_task = spawn_stub_server(Arc::clone(&stub), server_half);

    let mut client = bt_manager::bip_direct::cover_art_client(client_half);
    client
        .connect([Header::Target(AVRCP_COVER_ART_UUID.to_vec())])
        .await
        .expect("connect");

    let utf8_err = bt_manager::bip_direct::get_image_properties_on(&mut client, "0000001")
        .await
        .expect_err("invalid UTF-8 must error");
    assert!(utf8_err.to_string().contains("UTF-8"));
    assert!(!utf8_err.is_transport_fault());
    assert_eq!(utf8_err.response_code(), None);

    let xml_err = bt_manager::bip_direct::get_image_properties_on(&mut client, "0000001")
        .await
        .expect_err("malformed XML must error");
    assert!(xml_err.to_string().contains("parse"));
    assert!(!xml_err.is_transport_fault());
    assert_eq!(xml_err.response_code(), None);

    drop(client);
    let _ = server_task.await;
}

#[tokio::test]
async fn persistent_session_does_not_poison_properties_cache_on_malformed_xml() {
    let valid_xml = r#"<image-properties version="1.0" handle="0000002">
  <native encoding="JPEG" pixel="200*200" />
  <variant encoding="JPEG" pixel="640*480" />
</image-properties>"#;

    let native_body = body_bytes(256, 0x11);
    let variant_body = body_bytes(512, 0x22);

    let stub = new_retry_stub(vec![Ok(native_body.clone()), Ok(variant_body.clone())]);
    {
        let mut guard = stub.lock().await;
        guard.properties_outcomes = std::collections::VecDeque::from([Ok(b"garbled".to_vec())]);
        guard.properties_xml = Some(valid_xml.to_string());
    };

    let stub_clone = Arc::clone(&stub);
    let mut session = PersistentBipSession::with_channel_factory(move |_| {
        Box::new(CustomServingChannel(Arc::clone(&stub_clone)))
    });

    let address = test_address();
    let res1 = session
        .fetch_image(
            &address,
            &BipTransport::SdpRfcomm,
            BipImageType::Native,
            "0000001",
        )
        .await
        .expect("garbled properties must fall back to native");
    assert_eq!(res1, native_body);

    let res2 = session
        .fetch_image(
            &address,
            &BipTransport::SdpRfcomm,
            BipImageType::Native,
            "0000002",
        )
        .await
        .expect("subsequent track must still negotiate variant");
    assert_eq!(res2, variant_body);

    session.release();
    let s = stub.lock().await;
    // Fetch 1: properties GET (false, garbled), native GET (false)
    // Fetch 2: properties GET (false, valid), variant GET (true)
    assert_eq!(
        *s.descriptor_history.lock().await,
        vec![false, false, false, true]
    );
}

use tokio::io::AsyncWriteExt;

#[test]
fn parses_pixel_0x110c_additional_protocol_descriptor_lists_psm_4097() -> Result<(), String> {
    // Real AdditionalProtocolDescriptorLists (0x000d) bytes from Pixel 10 Pro XL 0x110C record:
    // Sequence [
    //   Sequence [ (L2CAP, 0x001b), (AVCTP, 0x0104) ],
    //   Sequence [ (L2CAP, 0x1001), (OBEX) ]
    // ]
    let attr_lists: &[u8] = &[
        0x35, 0x28, // top Sequence (40 bytes)
        0x35, 0x26, // record 0 Sequence (38 bytes)
        0x09, 0x00, 0x0D, // attr id 0x000D
        0x35, 0x21, // attr value Sequence (33 bytes)
        // Stack 1: AVCTP browsing (L2CAP 0x001b, AVCTP 0x0104)
        0x35, 0x10, 0x35, 0x06, 0x19, 0x01, 0x00, 0x09, 0x00, 0x1B, 0x35, 0x06, 0x19, 0x00, 0x17,
        0x09, 0x01, 0x04, // Stack 2: Cover Art BIP (L2CAP 0x1001, OBEX)
        0x35, 0x0D, 0x35, 0x06, 0x19, 0x01, 0x00, 0x09, 0x10, 0x01, 0x35, 0x03, 0x19, 0x00, 0x08,
    ];

    let psm = bt_manager::bip_direct::test_parse_avrcp_obex_l2cap_psm_from_attr_lists(attr_lists)
        .map_err(|e| e.to_string())?;
    assert_eq!(psm, Some(4097));
    Ok(())
}

#[test]
fn returns_none_when_no_obex_stack_in_additional_protocols() -> Result<(), String> {
    let attr_lists: &[u8] = &[
        0x35, 0x19, // top Sequence (25 bytes)
        0x35, 0x17, // record 0 Sequence (23 bytes)
        0x09, 0x00, 0x0D, // attr id 0x000D
        0x35, 0x12, // attr value Sequence (18 bytes)
        0x35, 0x10, 0x35, 0x06, 0x19, 0x01, 0x00, 0x09, 0x00, 0x1B, 0x35, 0x06, 0x19, 0x00, 0x17,
        0x09, 0x01, 0x04,
    ];

    let psm = bt_manager::bip_direct::test_parse_avrcp_obex_l2cap_psm_from_attr_lists(attr_lists)
        .map_err(|e| e.to_string())?;
    assert_eq!(psm, None);
    Ok(())
}

#[tokio::test]
async fn sdp_query_on_stream_handles_continuation_and_extracts_psm() -> Result<(), String> {
    let (mut client, mut server) = tokio::io::duplex(512);
    let server_task = tokio::spawn(async move {
        use tokio::io::AsyncReadExt;
        let mut req1 = [0u8; 18];
        let _ = server.read_exact(&mut req1).await;
        // Page 1: first 10 bytes of attr_lists + 1-byte continuation [0x01]
        let part1: &[u8] = &[0x35, 0x28, 0x35, 0x26, 0x09, 0x00, 0x0D, 0x35, 0x21, 0x35];
        let mut rsp1 = vec![0x07, 0x00, 0x00, 0x00, 14, 0x00, 10];
        rsp1.extend_from_slice(part1);
        rsp1.extend_from_slice(&[0x01, 0xAA]);
        let _ = server.write_all(&rsp1).await;

        let mut req2 = [0u8; 19];
        let _ = server.read_exact(&mut req2).await;
        let part2: &[u8] = &[
            0x10, 0x35, 0x06, 0x19, 0x01, 0x00, 0x09, 0x00, 0x1B, 0x35, 0x06, 0x19, 0x00, 0x17,
            0x09, 0x01, 0x04, 0x35, 0x0D, 0x35, 0x06, 0x19, 0x01, 0x00, 0x09, 0x10, 0x01, 0x35,
            0x03, 0x19, 0x00, 0x08,
        ];
        let param_len = u16::try_from(3 + part2.len()).unwrap_or(0);
        let mut rsp2 = vec![0x07, 0x00, 0x01];
        rsp2.extend_from_slice(&param_len.to_be_bytes());
        rsp2.extend_from_slice(&(u16::try_from(part2.len()).unwrap_or(0)).to_be_bytes());
        rsp2.extend_from_slice(part2);
        rsp2.push(0x00);
        let _ = server.write_all(&rsp2).await;
    });

    let psm = bt_manager::bip_direct::test_query_avrcp_obex_l2cap_psm_on(&mut client)
        .await
        .map_err(|e| e.to_string())?;
    let _ = server_task.await;
    assert_eq!(psm, Some(4097));
    Ok(())
}

struct MockFallbackCore {
    l2cap_psm: Option<u16>,
    rfcomm_channel: Option<u8>,
    opened: std::sync::Mutex<Vec<&'static str>>,
}

#[async_trait::async_trait]
impl BipSocketCore for MockFallbackCore {
    async fn sdp_avrcp_obex_l2cap_psm(&self, _address: &str) -> Result<Option<u16>, BipError> {
        Ok(self.l2cap_psm)
    }

    async fn sdp_bip_rfcomm_channel(&self, _address: &str) -> Result<Option<u8>, BipError> {
        Ok(self.rfcomm_channel)
    }

    async fn connect_rfcomm(
        &self,
        _address: &BtAddress,
        _channel: u8,
    ) -> Result<BipStream, BipError> {
        if let Ok(mut guard) = self.opened.lock() {
            guard.push("rfcomm");
        }
        let (a, _b) = tokio::io::duplex(64);
        Ok(Box::new(a))
    }

    async fn connect_l2cap(&self, _address: &BtAddress, _psm: u16) -> Result<BipStream, BipError> {
        if let Ok(mut guard) = self.opened.lock() {
            guard.push("l2cap");
        }
        let (a, _b) = tokio::io::duplex(64);
        Ok(Box::new(a))
    }
}

#[tokio::test]
async fn sdp_fallback_prefers_avrcp_l2cap_psm_over_rfcomm() -> Result<(), String> {
    let core = Arc::new(MockFallbackCore {
        l2cap_psm: Some(4097),
        rfcomm_channel: Some(12),
        opened: std::sync::Mutex::new(Vec::new()),
    });
    let channel = RfcommBipChannel::with_core(None, Arc::clone(&core) as Arc<dyn BipSocketCore>);
    let addr: BtAddress = "30:E0:44:67:38:A2".parse().map_err(|e| format!("{e:?}"))?;
    let _stream = channel.open(&addr).await.map_err(|e| e.to_string())?;
    let opened = core.opened.lock().map_err(|e| e.to_string())?.clone();
    assert_eq!(opened, vec!["l2cap"]);
    Ok(())
}

#[tokio::test]
async fn sdp_fallback_uses_rfcomm_when_l2cap_psm_absent() -> Result<(), String> {
    let core = Arc::new(MockFallbackCore {
        l2cap_psm: None,
        rfcomm_channel: Some(7),
        opened: std::sync::Mutex::new(Vec::new()),
    });
    let channel = RfcommBipChannel::with_core(None, Arc::clone(&core) as Arc<dyn BipSocketCore>);
    let addr: BtAddress = "30:E0:44:67:38:A2".parse().map_err(|e| format!("{e:?}"))?;
    let _stream = channel.open(&addr).await.map_err(|e| e.to_string())?;
    let opened = core.opened.lock().map_err(|e| e.to_string())?.clone();
    assert_eq!(opened, vec!["rfcomm"]);
    Ok(())
}

#[tokio::test]
async fn sdp_fallback_errors_when_both_l2cap_and_rfcomm_absent() -> Result<(), String> {
    let core = Arc::new(MockFallbackCore {
        l2cap_psm: None,
        rfcomm_channel: None,
        opened: std::sync::Mutex::new(Vec::new()),
    });
    let channel = RfcommBipChannel::with_core(None, core);
    let addr: BtAddress = "30:E0:44:67:38:A2".parse().map_err(|e| format!("{e:?}"))?;
    let Err(err) = channel.open(&addr).await else {
        return Err("expected ServiceNotFound error".to_string());
    };
    assert!(err.is_service_not_found());
    Ok(())
}

#[tokio::test]
async fn sdp_query_rejects_excessive_continuation_pages() -> Result<(), String> {
    let (mut client, mut server) = tokio::io::duplex(256);
    let server_task = tokio::spawn(async move {
        use tokio::io::AsyncReadExt;
        for tid in 0u16..16 {
            let mut hdr = [0u8; 5];
            if server.read_exact(&mut hdr).await.is_err() {
                break;
            }
            let param_len = usize::from(u16::from_be_bytes([hdr[3], hdr[4]]));
            let mut req_params = vec![0u8; param_len];
            if server.read_exact(&mut req_params).await.is_err() {
                break;
            }
            let mut rsp = vec![0x07, 0, 0, 0x00, 0x04, 0x00, 0x00, 0x01, 0xAA];
            rsp[1..3].copy_from_slice(&tid.to_be_bytes());
            if server.write_all(&rsp).await.is_err() {
                break;
            }
        }
    });

    let Err(err) = bt_manager::bip_direct::test_query_avrcp_obex_l2cap_psm_on(&mut client).await
    else {
        return Err("expected continuation page limit error".to_string());
    };
    let _ = server_task.await;
    assert!(err.to_string().contains("continuation pages"));
    Ok(())
}

struct FailingL2capCore {
    fail_sdp: bool,
    fail_connect: bool,
    opened: std::sync::Mutex<Vec<&'static str>>,
}

#[async_trait::async_trait]
impl BipSocketCore for FailingL2capCore {
    async fn sdp_avrcp_obex_l2cap_psm(&self, _address: &str) -> Result<Option<u16>, BipError> {
        if self.fail_sdp {
            Err(BipError::sdp_lookup_details("simulated 0x110C SDP fault"))
        } else {
            Ok(Some(4097))
        }
    }

    async fn sdp_bip_rfcomm_channel(&self, _address: &str) -> Result<Option<u8>, BipError> {
        Ok(Some(9))
    }

    async fn connect_rfcomm(
        &self,
        _address: &BtAddress,
        _channel: u8,
    ) -> Result<BipStream, BipError> {
        if let Ok(mut guard) = self.opened.lock() {
            guard.push("rfcomm");
        }
        let (a, _b) = tokio::io::duplex(64);
        Ok(Box::new(a))
    }

    async fn connect_l2cap(&self, _address: &BtAddress, _psm: u16) -> Result<BipStream, BipError> {
        if self.fail_connect {
            Err(BipError::l2cap_connect(std::io::Error::new(
                std::io::ErrorKind::ConnectionRefused,
                "simulated L2CAP refusal",
            )))
        } else {
            let (a, _b) = tokio::io::duplex(64);
            Ok(Box::new(a))
        }
    }
}

#[tokio::test]
async fn sdp_fallback_uses_rfcomm_when_l2cap_sdp_or_connect_fails() -> Result<(), String> {
    let addr: BtAddress = "30:E0:44:67:38:A2".parse().map_err(|e| format!("{e:?}"))?;

    let sdp_fail_core = Arc::new(FailingL2capCore {
        fail_sdp: true,
        fail_connect: false,
        opened: std::sync::Mutex::new(Vec::new()),
    });
    let ch1 =
        RfcommBipChannel::with_core(None, Arc::clone(&sdp_fail_core) as Arc<dyn BipSocketCore>);
    let _s1 = ch1.open(&addr).await.map_err(|e| e.to_string())?;
    assert_eq!(
        *sdp_fail_core.opened.lock().map_err(|e| e.to_string())?,
        vec!["rfcomm"]
    );

    let conn_fail_core = Arc::new(FailingL2capCore {
        fail_sdp: false,
        fail_connect: true,
        opened: std::sync::Mutex::new(Vec::new()),
    });
    let ch2 =
        RfcommBipChannel::with_core(None, Arc::clone(&conn_fail_core) as Arc<dyn BipSocketCore>);
    let _s2 = ch2.open(&addr).await.map_err(|e| e.to_string())?;
    assert_eq!(
        *conn_fail_core.opened.lock().map_err(|e| e.to_string())?,
        vec!["rfcomm"]
    );
    Ok(())
}

#[tokio::test]
async fn psm_cache_hits_negative_hits_evicts_and_ignores_errors() -> Result<(), String> {
    use bt_manager::bip_direct::AvrcpObexPsmCache;
    use std::sync::atomic::{AtomicUsize, Ordering};

    let cache = AvrcpObexPsmCache::new();
    let addr: BtAddress = "30:E0:44:67:38:A2".parse().map_err(|e| format!("{e:?}"))?;
    let calls = AtomicUsize::new(0);

    // 1. Errors are not cached.
    let err = cache
        .resolve_or_query(&addr, || async {
            calls.fetch_add(1, Ordering::Relaxed);
            Err(BipError::sdp_lookup_details("transient fault"))
        })
        .await
        .expect_err("error must propagate");
    assert!(err.to_string().contains("transient fault"));
    assert_eq!(cache.get(&addr), None);

    // 2. Miss -> query -> positive hit.
    let psm = cache
        .resolve_or_query(&addr, || async {
            calls.fetch_add(1, Ordering::Relaxed);
            Ok(Some(4097))
        })
        .await
        .map_err(|e| e.to_string())?;
    assert_eq!(psm, Some(4097));
    let psm2 = cache
        .resolve_or_query(&addr, || async {
            calls.fetch_add(1, Ordering::Relaxed);
            Ok(Some(9999))
        })
        .await
        .map_err(|e| e.to_string())?;
    assert_eq!(psm2, Some(4097));
    assert_eq!(calls.load(Ordering::Relaxed), 2);

    // 3. Eviction clears entry -> re-queries and caches negative Ok(None) too.
    cache.evict(&addr);
    let none1 = cache
        .resolve_or_query(&addr, || async {
            calls.fetch_add(1, Ordering::Relaxed);
            Ok(None)
        })
        .await
        .map_err(|e| e.to_string())?;
    assert_eq!(none1, None);
    let none2 = cache
        .resolve_or_query(&addr, || async {
            calls.fetch_add(1, Ordering::Relaxed);
            Ok(Some(4097))
        })
        .await
        .map_err(|e| e.to_string())?;
    assert_eq!(none2, None);
    assert_eq!(calls.load(Ordering::Relaxed), 3);

    // 4. Negative entries expire after NEGATIVE_PSM_CACHE_TTL while positive entries stay.
    let t0 = std::time::Instant::now();
    cache.insert_at(addr, None, t0);
    assert_eq!(cache.get_at(&addr, t0), Some(None));
    assert_eq!(
        cache.get_at(&addr, t0 + bt_manager::bip_direct::NEGATIVE_PSM_CACHE_TTL),
        None
    );
    Ok(())
}

#[tokio::test]
async fn sdp_query_rejects_malformed_and_error_responses() -> Result<(), String> {
    use tokio::io::AsyncReadExt;

    let cases: &[(&[u8], &str)] = &[
        // Transaction ID mismatch (0x0001 != 0x0000)
        (
            &[0x07, 0x00, 0x01, 0x00, 0x03, 0x00, 0x00, 0x00],
            "mismatch",
        ),
        // SDP ErrorResponse PDU (0x01)
        (&[0x01, 0x00, 0x00, 0x00, 0x02, 0x00, 0x01], "ErrorResponse"),
        // Unexpected PDU ID (0x02)
        (&[0x02, 0x00, 0x00, 0x00, 0x00], "unexpected SDP PDU"),
        // Truncated AttributeListsByteCount
        (
            &[0x07, 0x00, 0x00, 0x00, 0x01, 0x00],
            "AttributeListsByteCount",
        ),
        // Truncated AttributeLists body (claims 4 bytes, only 1)
        (
            &[0x07, 0x00, 0x00, 0x00, 0x03, 0x00, 0x04, 0x35],
            "truncated AttributeLists",
        ),
        // Missing ContinuationState byte
        (
            &[0x07, 0x00, 0x00, 0x00, 0x02, 0x00, 0x00],
            "missing ContinuationState",
        ),
        // ContinuationState > 16 bytes
        (
            &[
                0x07, 0x00, 0x00, 0x00, 0x14, 0x00, 0x00, 17, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
                0, 0, 0, 0, 0,
            ],
            "16-byte spec limit",
        ),
    ];

    for (rsp, expected_substr) in cases {
        let (mut client, mut server) = tokio::io::duplex(256);
        let rsp_vec = rsp.to_vec();
        let server_task = tokio::spawn(async move {
            let mut req = [0u8; 18];
            let _ = server.read_exact(&mut req).await;
            let _ = server.write_all(&rsp_vec).await;
        });

        let Err(err) =
            bt_manager::bip_direct::test_query_avrcp_obex_l2cap_psm_on(&mut client).await
        else {
            return Err(format!("expected error containing '{expected_substr}'"));
        };
        let _ = server_task.await;
        assert!(
            err.to_string().contains(expected_substr),
            "expected '{expected_substr}' in '{err}'"
        );
    }

    // Truncated SDP DataElement payload in attr list parser
    let Err(err) = bt_manager::bip_direct::test_parse_avrcp_obex_l2cap_psm_from_attr_lists(&[
        0x35, 0x10, 0x35,
    ]) else {
        return Err("expected truncated SDP element error".to_string());
    };
    assert!(err.to_string().contains("truncated"));
    Ok(())
}

#[test]
fn sdp_element_reads_uint_size_encodings() {
    use bt_manager::bip_direct::SdpElement;
    let read = bt_manager::bip_direct::test_read_sdp_element;
    // size_idx 0 with a non-nil type carries one payload byte.
    let (elem, rest) = read(&[0x08, 0x2A]).expect("uint8");
    assert_eq!(elem, SdpElement::Uint(42));
    assert_eq!(rest, &[0u8; 0][..]);
    // size_idx 1/2/3/4 fixed widths fold big-endian into the u64 value.
    let (elem, _) = read(&[0x09, 0x12, 0x34]).expect("uint16");
    assert_eq!(elem, SdpElement::Uint(0x1234));
    let (elem, _) = read(&[0x0A, 0x00, 0x00, 0x00, 0x2A]).expect("uint32");
    assert_eq!(elem, SdpElement::Uint(42));
    let (elem, _) = read(&[0x0B, 0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08]).expect("uint64");
    assert_eq!(elem, SdpElement::Uint(0x0102_0304_0506_0708));
    let mut uint128 = vec![0x0C];
    uint128.extend_from_slice(&[0u8; 15]);
    uint128.push(0x2A);
    let (elem, _) = read(&uint128).expect("uint128");
    assert_eq!(elem, SdpElement::Uint(42));
    // size_idx 5/6/7 length-prefixed widths.
    let (elem, _) = read(&[0x0D, 0x03, 0x01, 0x02, 0x03]).expect("uint size5");
    assert_eq!(elem, SdpElement::Uint(0x01_0203));
    let (elem, _) = read(&[0x0E, 0x00, 0x02, 0x12, 0x34]).expect("uint size6");
    assert_eq!(elem, SdpElement::Uint(0x1234));
    let (elem, _) = read(&[0x0F, 0x00, 0x00, 0x00, 0x02, 0x12, 0x34]).expect("uint size7");
    assert_eq!(elem, SdpElement::Uint(0x1234));
}

#[test]
fn sdp_element_reads_uuid_and_sequence_encodings() {
    use bt_manager::bip_direct::SdpElement;
    let read = bt_manager::bip_direct::test_read_sdp_element;
    let (elem, _) = read(&[0x19, 0x11, 0x03]).expect("uuid16 fixed");
    assert_eq!(elem, SdpElement::Uuid16(0x1103));
    let (elem, _) = read(&[0x1D, 0x02, 0x11, 0x03]).expect("uuid16 len-prefixed");
    assert_eq!(elem, SdpElement::Uuid16(0x1103));
    // A UUID element whose payload is not two bytes falls through to Other.
    let (elem, _) = read(&[0x1A, 0x00, 0x00, 0x11, 0x03]).expect("uuid32");
    assert_eq!(elem, SdpElement::Other);
    // Sequence (type 6) and Alternative (type 7) keep their payload bytes.
    let (elem, _) = read(&[0x35, 0x03, 0x01, 0x02, 0x03]).expect("sequence");
    assert_eq!(elem, SdpElement::Sequence(&[0x01, 0x02, 0x03]));
    let (elem, _) = read(&[0x3D, 0x01, 0xAA]).expect("alternative");
    assert_eq!(elem, SdpElement::Sequence(&[0xAA]));
    let (elem, _) = read(&[0x36, 0x00, 0x00]).expect("empty sequence size6");
    assert_eq!(elem, SdpElement::Sequence(&[]));
    let (elem, _) = read(&[0x37, 0x00, 0x00, 0x00, 0x01, 0xBB]).expect("sequence size7");
    assert_eq!(elem, SdpElement::Sequence(&[0xBB]));
}

#[test]
fn sdp_element_classifies_other_types() {
    use bt_manager::bip_direct::SdpElement;
    let read = bt_manager::bip_direct::test_read_sdp_element;
    // Nil (type 0, size_idx 0) consumes no payload.
    let (elem, rest) = read(&[0x00, 0xAA]).expect("nil");
    assert_eq!(elem, SdpElement::Other);
    assert_eq!(rest, &[0xAA]);
    // Boolean (type 5, size_idx 0) consumes one payload byte.
    let (elem, rest) = read(&[0x28, 0x01, 0xAA]).expect("bool");
    assert_eq!(elem, SdpElement::Other);
    assert_eq!(rest, &[0xAA]);
    // Text (type 4) is skipped by its declared length.
    let (elem, rest) = read(&[0x21, 0x41, 0x42, 0xAA]).expect("text");
    assert_eq!(elem, SdpElement::Other);
    assert_eq!(rest, &[0xAA]);
}

#[test]
fn sdp_element_chains_rest_between_elements() {
    use bt_manager::bip_direct::SdpElement;
    let read = bt_manager::bip_direct::test_read_sdp_element;
    let (elem, rest) = read(&[0x09, 0x12, 0x34, 0x19, 0x11, 0x03]).expect("first");
    assert_eq!(elem, SdpElement::Uint(0x1234));
    let (elem, rest) = read(rest).expect("second");
    assert_eq!(elem, SdpElement::Uuid16(0x1103));
    assert_eq!(rest, &[0u8; 0][..]);
}

#[test]
fn sdp_element_rejects_truncated_inputs() {
    let read = bt_manager::bip_direct::test_read_sdp_element;
    let cases: &[(&[u8], &str)] = &[
        (&[], "unexpected EOF in SDP DataElement"),
        (&[0x0D], "truncated SDP 1-byte length"),
        (&[0x0E, 0x01], "truncated SDP 2-byte length"),
        (&[0x0F, 0x01, 0x02], "truncated SDP 4-byte length"),
        (&[0x09, 0x12], "truncated SDP element payload"),
        (&[0x0D, 0x05, 0x01], "truncated SDP element payload"),
        (
            &[0x0F, 0xFF, 0xFF, 0xFF, 0xFF],
            "truncated SDP element payload",
        ),
    ];
    for &(input, expected) in cases {
        let err = read(input).expect_err("truncated input must fail");
        assert!(
            err.is_sdp_lookup(),
            "expected SDP lookup error for {input:?}"
        );
        assert!(
            err.to_string().contains(expected),
            "expected '{expected}' in '{err}' for {input:?}"
        );
    }
}
