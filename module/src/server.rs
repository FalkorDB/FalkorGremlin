use crate::backend::{self, QueryError};
use crate::limits::{Limits, PendingConnection, FAILED_LOGIN_DELAY};
use crate::metrics::{self, ActiveConnection, Outcome};
use crate::valkey::{BackendConnection, Valkey};
use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use futures_util::{SinkExt, StreamExt};
use gremlin_core::{
    compile_request, decode_request, encode_authenticate, encode_batches, encode_error,
    encode_success, is_graph_name, request_id, CompiledQuery, CompiledRequest, GraphValue, Request,
    Value,
};
use std::net::{IpAddr, Ipv4Addr};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;
use tokio::task::JoinSet;
use tokio::time::{sleep, timeout, timeout_at, Instant};
use tokio_rustls::rustls::pki_types::pem::PemObject;
use tokio_rustls::rustls::pki_types::{CertificateDer, PrivateKeyDer};
use tokio_rustls::rustls::{crypto::aws_lc_rs, ClientConfig, RootCertStore, ServerConfig};
use tokio_rustls::{TlsAcceptor, TlsConnector};
use tokio_tungstenite::tungstenite::handshake::server::Request as WsRequest;
use tokio_tungstenite::tungstenite::protocol::{Message, WebSocketConfig};
use tokio_tungstenite::WebSocketStream;

const MAX_REQUEST_BYTES: usize = 1024 * 1024;
const MAX_AUTH_BYTES: usize = 4096;
const MAX_RESULTS: usize = 100_000;
const MAX_CONNECTIONS: usize = 1024;
const MIN_TIMEOUT_MS: u64 = 10;
const MAX_TIMEOUT_MS: u64 = 60_000;
const MAX_IDLE_TIMEOUT_S: usize = 86_400;

#[derive(Clone, Debug)]
pub struct Config {
    /// The only graph to serve. Without it, each request names its graph.
    pub graph: Option<String>,
    pub bind: IpAddr,
    pub port: u16,
    pub tls: Option<TlsFiles>,
    pub valkey_port: u16,
    pub valkey_tls: Option<ValkeyTls>,
    pub cluster_plaintext: bool,
    pub max_connections: usize,
    pub max_results: usize,
    pub query_timeout_ms: u64,
    pub idle_timeout_s: u64,
    pub allow_writes: bool,
    pub allow_drop_all: bool,
}

/// Paths of PEM files.
#[derive(Clone, Debug, PartialEq)]
pub struct TlsFiles {
    pub certificate: String,
    pub key: String,
}

/// TLS for the connections to Valkey.
#[derive(Clone, Debug, PartialEq)]
pub struct ValkeyTls {
    /// Path of the PEM certificates that sign those of the Valkey nodes.
    pub ca: String,
    /// Shown to nodes that ask for a client certificate.
    pub identity: Option<TlsFiles>,
}

impl ValkeyTls {
    fn connector(&self) -> Result<TlsConnector, String> {
        let mut roots = RootCertStore::empty();
        for certificate in read_certificates("valkey-tls-ca-file", &self.ca)? {
            roots
                .add(certificate)
                .map_err(|error| format!("could not use valkey-tls-ca-file: {error}"))?;
        }
        let builder = ClientConfig::builder_with_provider(Arc::new(aws_lc_rs::default_provider()))
            .with_safe_default_protocol_versions()
            .map_err(|error| format!("could not use TLS for Valkey: {error}"))?
            .with_root_certificates(roots);
        let config = match &self.identity {
            Some(files) => {
                let (certificates, key) =
                    files.read("valkey-tls-cert-file", "valkey-tls-key-file")?;
                builder
                    .with_client_auth_cert(certificates, key)
                    .map_err(|error| format!("could not use valkey-tls-cert-file: {error}"))?
            }
            None => builder.with_no_client_auth(),
        };
        Ok(TlsConnector::from(Arc::new(config)))
    }
}

fn read_certificates(option: &str, path: &str) -> Result<Vec<CertificateDer<'static>>, String> {
    let certificates = CertificateDer::pem_file_iter(path)
        .and_then(Iterator::collect::<Result<Vec<_>, _>>)
        .map_err(|error| format!("could not read {option}: {error}"))?;
    if certificates.is_empty() {
        return Err(format!("{option} contains no certificate"));
    }
    Ok(certificates)
}

impl TlsFiles {
    fn read(
        &self,
        certificate_option: &str,
        key_option: &str,
    ) -> Result<(Vec<CertificateDer<'static>>, PrivateKeyDer<'static>), String> {
        let certificates = read_certificates(certificate_option, &self.certificate)?;
        let key = PrivateKeyDer::from_pem_file(&self.key)
            .map_err(|error| format!("could not read {key_option}: {error}"))?;
        Ok((certificates, key))
    }

    /// Reads the files once. Renewed certificates need the module to be loaded again.
    pub fn acceptor(&self) -> Result<TlsAcceptor, String> {
        let (certificates, key) = self.read("tls-cert-file", "tls-key-file")?;
        let config = ServerConfig::builder_with_provider(Arc::new(aws_lc_rs::default_provider()))
            .with_safe_default_protocol_versions()
            .and_then(|builder| {
                builder
                    .with_no_client_auth()
                    .with_single_cert(certificates, key)
            })
            .map_err(|error| format!("could not use the TLS certificate and key: {error}"))?;
        Ok(TlsAcceptor::from(Arc::new(config)))
    }
}

impl Config {
    pub fn parse(args: &[valkey_module::ValkeyString]) -> Result<Self, String> {
        let (pairs, remainder) = args.as_chunks::<2>();
        if !remainder.is_empty() {
            return Err("module options must be key/value pairs".into());
        }
        let pairs = pairs
            .iter()
            .map(|[key, value]| {
                let key = key
                    .try_as_str()
                    .map_err(|_| "module option names must be UTF-8".to_owned())?;
                let value = value
                    .try_as_str()
                    .map_err(|_| format!("value for '{key}' must be UTF-8"))?;
                Ok((key.to_owned(), value.to_owned()))
            })
            .collect::<Result<Vec<_>, String>>()?;
        Self::parse_pairs(&pairs)
    }

    fn parse_pairs(pairs: &[(String, String)]) -> Result<Self, String> {
        let mut graph = None;
        let mut bind = IpAddr::V4(Ipv4Addr::LOCALHOST);
        let mut port = 8182;
        let mut certificate = None;
        let mut tls_key = None;
        let mut valkey_port = 6379;
        let mut valkey_ca = None;
        let mut valkey_certificate = None;
        let mut valkey_key = None;
        let mut cluster_plaintext = false;
        let mut max_connections = 64;
        let mut max_results = 10_000;
        let mut query_timeout_ms = 5_000;
        let mut idle_timeout_s = 3_600;
        let mut allow_writes = false;
        let mut allow_drop_all = false;

        for (key, value) in pairs {
            match key.to_ascii_lowercase().as_str() {
                "graph" => {
                    if !is_graph_name(value) {
                        return Err(
                            "graph must be 1 to 1024 bytes and contain no control characters"
                                .into(),
                        );
                    }
                    graph = Some(value.clone());
                }
                "bind" => {
                    bind = value
                        .parse()
                        .map_err(|_| "bind must be an IPv4 or IPv6 address")?;
                }
                "port" => port = parse_port(key, value)?,
                "tls-cert-file" => certificate = Some(value.clone()),
                "tls-key-file" => tls_key = Some(value.clone()),
                "valkey-port" => valkey_port = parse_port(key, value)?,
                "valkey-tls-ca-file" => valkey_ca = Some(value.clone()),
                "valkey-tls-cert-file" => valkey_certificate = Some(value.clone()),
                "valkey-tls-key-file" => valkey_key = Some(value.clone()),
                "cluster-plaintext" => {
                    cluster_plaintext = value
                        .parse()
                        .map_err(|_| "cluster-plaintext must be true or false")?;
                }
                "max-connections" => {
                    max_connections = parse_bounded(key, value, 1, MAX_CONNECTIONS)?
                }
                "max-results" => max_results = parse_bounded(key, value, 1, MAX_RESULTS)?,
                "query-timeout-ms" => {
                    query_timeout_ms =
                        parse_bounded(key, value, MIN_TIMEOUT_MS as usize, MAX_TIMEOUT_MS as usize)?
                            as u64
                }
                "idle-timeout-s" => {
                    idle_timeout_s = parse_bounded(key, value, 1, MAX_IDLE_TIMEOUT_S)? as u64
                }
                "allow-writes" => {
                    allow_writes = value
                        .parse()
                        .map_err(|_| "allow-writes must be true or false")?;
                }
                "allow-drop-all" => {
                    allow_drop_all = value
                        .parse()
                        .map_err(|_| "allow-drop-all must be true or false")?;
                }
                _ => return Err(format!("unknown module option '{key}'")),
            }
        }

        let tls = match (certificate, tls_key) {
            (Some(certificate), Some(key)) => Some(TlsFiles { certificate, key }),
            (None, None) => None,
            _ => return Err("tls-cert-file and tls-key-file must be used together".into()),
        };
        let valkey_tls = match (valkey_ca, valkey_certificate, valkey_key) {
            (None, None, None) => None,
            (Some(ca), None, None) => Some(ValkeyTls { ca, identity: None }),
            (Some(ca), Some(certificate), Some(key)) => Some(ValkeyTls {
                ca,
                identity: Some(TlsFiles { certificate, key }),
            }),
            _ => {
                return Err(
                    "valkey-tls-cert-file and valkey-tls-key-file must be used together, and with valkey-tls-ca-file"
                        .into(),
                )
            }
        };
        if valkey_tls.is_some() && cluster_plaintext {
            return Err("cluster-plaintext cannot be used with valkey-tls-ca-file".into());
        }
        // Passwords and data would otherwise cross the network unencrypted.
        if !bind.is_loopback() && tls.is_none() {
            return Err(format!(
                "bind {bind} accepts remote connections, which require tls-cert-file and tls-key-file"
            ));
        }

        Ok(Self {
            graph,
            bind,
            port,
            tls,
            valkey_port,
            valkey_tls,
            cluster_plaintext,
            max_connections,
            max_results,
            query_timeout_ms,
            idle_timeout_s,
            allow_writes,
            allow_drop_all,
        })
    }
}

impl Config {
    pub fn valkey(&self) -> Result<Valkey, String> {
        Ok(Valkey {
            port: self.valkey_port,
            tls: self
                .valkey_tls
                .as_ref()
                .map(ValkeyTls::connector)
                .transpose()?,
            cluster_plaintext: self.cluster_plaintext,
        })
    }

    /// The graph for a request that names `requested`. `g` is what drivers send by default.
    fn served_graph<'a>(&'a self, requested: &'a str) -> Result<&'a str, String> {
        match self.graph.as_deref() {
            None => Ok(requested),
            Some(graph) if requested == "g" || requested == graph => Ok(graph),
            Some(graph) => Err(format!("This server only serves the graph '{graph}'")),
        }
    }
}

fn parse_port(name: &str, value: &str) -> Result<u16, String> {
    let port = value
        .parse::<u16>()
        .map_err(|_| format!("{name} must be a port between 1 and 65535"))?;
    if port == 0 {
        return Err(format!("{name} must be a port between 1 and 65535"));
    }
    Ok(port)
}

fn parse_bounded(name: &str, value: &str, min: usize, max: usize) -> Result<usize, String> {
    let number = value
        .parse::<usize>()
        .map_err(|_| format!("{name} must be an integer between {min} and {max}"))?;
    if !(min..=max).contains(&number) {
        return Err(format!("{name} must be an integer between {min} and {max}"));
    }
    Ok(number)
}

pub async fn serve(
    listener: TcpListener,
    config: Config,
    tls: Option<TlsAcceptor>,
    valkey: Valkey,
    shutdown: watch::Receiver<bool>,
) {
    let limits = Limits::new(config.max_connections);
    let valkey = Arc::new(valkey);
    let mut tasks = JoinSet::new();
    let mut shutdown = shutdown;

    loop {
        tokio::select! {
            changed = shutdown.changed() => {
                let _ = changed;
                break;
            }
            Some(_) = tasks.join_next(), if !tasks.is_empty() => {}
            accepted = listener.accept() => {
                let Ok((stream, peer)) = accepted else {
                    // Errors such as running out of file descriptors repeat until a connection
                    // closes, so retrying at once would keep a CPU core busy.
                    sleep(Duration::from_millis(100)).await;
                    continue;
                };
                let (pending, evicted) = limits.admit(peer.ip());
                let mut connection_shutdown = shutdown.clone();
                let config = config.clone();
                let tls = tls.clone();
                let valkey = valkey.clone();
                tasks.spawn(async move {
                    tokio::select! {
                        biased;
                        _ = connection_shutdown.changed() => {}
                        Ok(()) = evicted => {}
                        _ = serve_connection(stream, config, tls, valkey, pending) => {}
                    }
                });
            }
        }
    }

    while tasks.join_next().await.is_some() {}
}

/// Undecodable requests tolerated before a client authenticates, which leaves room for requests
/// that a driver pipelines on a new connection.
const MAX_UNAUTHENTICATED_DECODE_ERRORS: usize = 8;

/// Requests held while a connection authenticates.
const MAX_PENDING_REQUESTS: usize = 64;
/// Total time to authenticate, which pings and other messages do not extend.
const AUTHENTICATION_TIMEOUT: Duration = Duration::from_secs(10);

/// A client connection, with or without TLS.
trait ClientStream: AsyncRead + AsyncWrite + Send + Unpin {}
impl<S: AsyncRead + AsyncWrite + Send + Unpin> ClientStream for S {}
type ClientSocket = WebSocketStream<Box<dyn ClientStream>>;

/// Total time for the TLS and WebSocket handshakes.
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(5);

async fn serve_connection(
    stream: TcpStream,
    config: Config,
    tls: Option<TlsAcceptor>,
    valkey: Arc<Valkey>,
    connection: PendingConnection,
) {
    let handshake = async {
        let secure = tls.is_some();
        let stream: Box<dyn ClientStream> = match tls {
            Some(tls) => Box::new(tls.accept(stream).await.ok()?),
            None => Box::new(stream),
        };
        accept_websocket(stream, secure).await.ok()
    };
    let mut socket = match timeout(HANDSHAKE_TIMEOUT, handshake).await {
        Ok(Some(socket)) => socket,
        _ => return,
    };
    let Some(Authenticated {
        mut backend,
        _permit,
        pending,
    }) = authenticate(&mut socket, &valkey, connection).await
    else {
        return;
    };
    for request in pending {
        if handle_request(&mut socket, &mut backend, &config, request)
            .await
            .is_err()
        {
            return;
        }
    }

    // Pooled driver connections stay idle between requests.
    let idle_timeout = Duration::from_secs(config.idle_timeout_s);
    while let Some(received) = receive(&mut socket, || Instant::now() + idle_timeout).await {
        let sent = match received {
            Received::Request(request, _) => {
                handle_request(&mut socket, &mut backend, &config, request)
                    .await
                    .is_ok()
            }
            Received::Undecodable(id, error) => {
                metrics::record(Outcome::Rejected);
                send_response(&mut socket, encode_error(id, 498, &error))
                    .await
                    .is_ok()
            }
        };
        if !sent {
            return;
        }
    }
}

/// What a client gets by logging in.
struct Authenticated {
    backend: BackendConnection,
    /// Holds the place among the active connections.
    _permit: ActiveConnection,
    /// The requests that arrived before the login, in order.
    pending: Vec<Request>,
}

/// Challenges the first request and waits for the login. Returns nothing if the connection must
/// close, after telling the client why where the protocol allows it.
async fn authenticate(
    socket: &mut ClientSocket,
    valkey: &Arc<Valkey>,
    connection: PendingConnection,
) -> Option<Authenticated> {
    let deadline = Instant::now() + AUTHENTICATION_TIMEOUT;
    let mut pending: Vec<Request> = Vec::new();
    let mut pending_bytes = 0;
    let mut decode_errors = 0;
    loop {
        let (request, size) = match receive(socket, || deadline).await? {
            Received::Request(request, size) => (request, size),
            Received::Undecodable(id, error) => {
                send_response(socket, encode_error(id, 498, &error))
                    .await
                    .ok()?;
                decode_errors += 1;
                if decode_errors >= MAX_UNAUTHENTICATED_DECODE_ERRORS {
                    return None;
                }
                continue;
            }
        };
        if request.op != "authentication" {
            // Drivers send several requests at once on a new connection. Only the first is
            // challenged; the others wait for the same authentication.
            pending_bytes += size;
            if pending.len() >= MAX_PENDING_REQUESTS || pending_bytes > MAX_REQUEST_BYTES {
                let message = "Too many requests before authentication";
                let _ = send_response(socket, encode_error(request.id, 401, message)).await;
                return None;
            }
            let id = request.id;
            pending.push(request);
            if pending.len() == 1 {
                send_response(socket, encode_authenticate(id)).await.ok()?;
            }
            continue;
        }

        // The challenge names the first request, so its failure does too.
        let Some(challenged) = pending.first().map(|request| request.id) else {
            let message = "Authentication is required";
            let _ = send_response(socket, encode_error(request.id, 401, message)).await;
            return None;
        };
        let backend = match authenticate_connection(&request, valkey, &connection, deadline).await {
            Ok(backend) => backend,
            Err(message) => {
                let _ = send_response(socket, encode_error(challenged, 401, &message)).await;
                return None;
            }
        };
        let Some(permit) = connection.log_in() else {
            let message = "The server has reached max-connections";
            let _ = send_response(socket, encode_error(challenged, 500, message)).await;
            return None;
        };
        return Some(Authenticated {
            backend,
            _permit: ActiveConnection::new(permit),
            pending,
        });
    }
}

enum Received {
    /// A request and the size of its message.
    Request(Request, usize),
    /// The ID of a request that cannot be decoded, and why.
    Undecodable([u8; 16], String),
}

/// Waits for the next request and answers pings. `deadline` is asked before each message. Returns
/// nothing if the connection must close.
async fn receive(socket: &mut ClientSocket, deadline: impl Fn() -> Instant) -> Option<Received> {
    loop {
        match timeout_at(deadline(), socket.next()).await {
            Ok(Some(Ok(Message::Binary(bytes)))) if bytes.len() <= MAX_REQUEST_BYTES => {
                return match decode_request(bytes.as_ref()) {
                    Ok(request) => Some(Received::Request(request, bytes.len())),
                    // WebSocket messages delimit requests, so a rejected one does not affect the
                    // next. Closing here would fail requests that a pooled driver connection has
                    // already sent.
                    Err(error) => {
                        request_id(bytes.as_ref()).map(|id| Received::Undecodable(id, error))
                    }
                };
            }
            Ok(Some(Ok(Message::Ping(payload)))) => {
                timeout(Duration::from_secs(5), socket.send(Message::Pong(payload)))
                    .await
                    .ok()?
                    .ok()?;
            }
            Ok(Some(Ok(Message::Pong(_)))) => {}
            _ => return None,
        }
    }
}

async fn accept_websocket(
    stream: Box<dyn ClientStream>,
    secure: bool,
) -> Result<ClientSocket, tokio_tungstenite::tungstenite::Error> {
    let config = WebSocketConfig::default()
        .max_message_size(Some(MAX_REQUEST_BYTES))
        .max_frame_size(Some(MAX_REQUEST_BYTES));
    tokio_tungstenite::accept_hdr_async_with_config(
        stream,
        |request: &WsRequest, response| {
            if let Some(origin) = request.headers().get("origin") {
                let origin = origin.to_str().unwrap_or_default();
                let host = request
                    .headers()
                    .get("host")
                    .and_then(|host| host.to_str().ok())
                    .unwrap_or_default();
                if !is_allowed_origin(origin, host, secure) {
                    let response = tokio_tungstenite::tungstenite::http::Response::builder()
                        .status(403)
                        .body(Some("Origin is not allowed".to_owned()))
                        .expect("static response is valid");
                    return Err(response);
                }
            }
            Ok(response)
        },
        Some(config),
    )
    .await
}

/// The Java driver sends the address it connects to as its origin. Over TLS that is safe to accept,
/// because another site cannot present a trusted certificate for its own name on this server.
/// Without TLS it could, by pointing its name at a loopback address.
fn is_allowed_origin(origin: &str, host: &str, secure: bool) -> bool {
    if secure {
        // Clients may leave out the default port.
        let without_port = |host: &str| host.strip_suffix(":443").unwrap_or(host).to_owned();
        let origin_host = origin.strip_prefix("https://").map(without_port);
        let host = without_port(host);
        return !host.is_empty()
            && origin_host.is_some_and(|origin_host| origin_host.eq_ignore_ascii_case(&host));
    }
    is_loopback_origin(origin)
}

fn is_loopback_origin(origin: &str) -> bool {
    ["http://localhost", "http://127.0.0.1", "http://[::1]"]
        .iter()
        .any(|base| {
            let Some(suffix) = origin.strip_prefix(base) else {
                return false;
            };
            suffix.is_empty()
                || suffix
                    .strip_prefix(':')
                    .is_some_and(|port| port.parse::<u16>().is_ok_and(|port| port != 0))
        })
}

async fn authenticate_connection(
    request: &Request,
    valkey: &Arc<Valkey>,
    connection: &PendingConnection,
    deadline: Instant,
) -> Result<BackendConnection, String> {
    if !matches!(request.processor.as_str(), "" | "traversal")
        || request.args.len() > 2
        || !request.args.contains_key("sasl")
        || request
            .args
            .keys()
            .any(|key| !matches!(key.as_str(), "sasl" | "saslMechanism"))
    {
        return Err("Invalid authentication request".into());
    }
    if let Some(mechanism) = request.args.get("saslMechanism") {
        if mechanism != &Value::String("PLAIN".into()) {
            return Err("Only SASL PLAIN authentication is supported".into());
        }
    }
    let Some(Value::String(sasl)) = request.args.get("sasl") else {
        return Err("Invalid SASL credentials".into());
    };
    if sasl.len() > MAX_AUTH_BYTES {
        return Err("SASL credentials exceed the size limit".into());
    }
    let decoded = STANDARD
        .decode(sasl)
        .map_err(|_| "Invalid SASL credentials".to_owned())?;
    let credentials = decoded.split(|byte| *byte == 0).collect::<Vec<_>>();
    if credentials.len() != 3 || !credentials[0].is_empty() {
        return Err("SASL PLAIN credentials must contain an empty authorization id".into());
    }
    let username = std::str::from_utf8(credentials[1])
        .map_err(|_| "SASL username must be UTF-8".to_owned())?;
    let password = std::str::from_utf8(credentials[2])
        .map_err(|_| "SASL password must be UTF-8".to_owned())?;
    if username.is_empty() || password.is_empty() {
        return Err("SASL username and password are required".into());
    }
    let Ok(permit) = timeout_at(deadline, connection.login_permit()).await else {
        return Err("Too many failed logins from this address; try again later".into());
    };
    let (valkey, username, password) = (valkey.clone(), username.to_owned(), password.to_owned());
    let login_deadline = deadline.min(Instant::now() + Duration::from_secs(5));
    // A task of its own holds the permit, so that neither disconnecting nor an eviction shortens the
    // delay after a failed login.
    let checks = connection.login_checks();
    let login = tokio::spawn(async move {
        let check = async {
            let _check = checks.acquire().await;
            BackendConnection::log_in(valkey, username, password).await
        };
        let result = timeout_at(login_deadline, check)
            .await
            .unwrap_or_else(|_| Err("Valkey authentication timed out".into()));
        if result.is_err() {
            sleep(FAILED_LOGIN_DELAY).await;
        }
        drop(permit);
        result
    });
    login
        .await
        .unwrap_or_else(|_| Err("Valkey authentication failed".into()))
}

enum Reply {
    Message(Vec<u8>),
    Batches {
        id: [u8; 16],
        values: Vec<GraphValue>,
        size: usize,
        compiled: CompiledQuery,
    },
}

async fn handle_request(
    socket: &mut ClientSocket,
    connection: &mut BackendConnection,
    config: &Config,
    request: Request,
) -> Result<(), tokio_tungstenite::tungstenite::Error> {
    let (reply, outcome) = execute_request(connection, config, request).await;
    let (sent, batch_encoding_failed) = send_reply(socket, reply).await;
    metrics::record(if batch_encoding_failed {
        Outcome::BackendFailure
    } else {
        outcome
    });
    sent
}

async fn execute_request(
    connection: &mut BackendConnection,
    config: &Config,
    request: Request,
) -> (Reply, Outcome) {
    let failure = |status, message: &str, outcome| {
        (
            Reply::Message(encode_error(request.id, status, message)),
            outcome,
        )
    };
    let reject = |message: &str| failure(498, message, Outcome::Rejected);
    let CompiledRequest {
        query: compiled,
        options,
        graph,
    } = match compile_request(&request, config.max_results) {
        Ok(compiled) => compiled,
        Err(error) => return reject(&error.to_string()),
    };
    let graph = match config.served_graph(graph) {
        Ok(graph) => graph,
        Err(error) => return reject(&error),
    };
    if compiled.is_write && !config.allow_writes {
        return reject("Gremlin writes are disabled");
    }
    if compiled.drops_all && !config.allow_drop_all {
        return reject(
            "Dropping every vertex, edge, or property requires the allow-drop-all module option",
        );
    }
    // A client may lower the configured timeout, but not raise it.
    let timeout_ms = options
        .evaluation_timeout_ms
        .map_or(config.query_timeout_ms, |requested| {
            requested.min(config.query_timeout_ms)
        });
    let query = backend::query(connection, graph, &compiled, timeout_ms);
    let result = timeout(Duration::from_millis(timeout_ms), query).await;
    match result {
        Ok(Ok(values)) => match options.batch_size {
            Some(size) => (
                Reply::Batches {
                    id: request.id,
                    values,
                    size,
                    compiled,
                },
                Outcome::Completed,
            ),
            None => encode_success(request.id, &values).map_or_else(
                |error| {
                    let (status, message) = error_status(backend::result_error(&compiled, error));
                    failure(status, &message, Outcome::BackendFailure)
                },
                |bytes| (Reply::Message(bytes), Outcome::Completed),
            ),
        },
        Ok(Err(error)) => {
            let outcome = match error {
                QueryError::TimedOut(_) => Outcome::TimedOut,
                QueryError::Failed(_) | QueryError::Applied(_) => Outcome::BackendFailure,
            };
            let (status, message) = error_status(error);
            failure(status, &message, outcome)
        }
        Err(_) => failure(
            500,
            if compiled.is_write {
                "Traversal timed out; the write may have been applied"
            } else {
                "Traversal exceeded its timeout"
            },
            Outcome::TimedOut,
        ),
    }
}

/// The status code and message that a client receives.
fn error_status(error: QueryError) -> (i32, String) {
    match error {
        QueryError::TimedOut(message) | QueryError::Failed(message) => (500, message),
        // "Server serialization error" in the drivers: the traversal is complete, its result is not.
        QueryError::Applied(message) => (599, message),
    }
}

async fn send_response(
    socket: &mut ClientSocket,
    bytes: Vec<u8>,
) -> Result<(), tokio_tungstenite::tungstenite::Error> {
    send_reply(socket, Reply::Message(bytes)).await.0
}

/// Sends all messages of a reply within one deadline, so that a client cannot hold its place longer
/// by asking for small batches. Batches are encoded one at a time, because together they can need
/// much more memory than their values.
async fn send_reply(
    socket: &mut ClientSocket,
    reply: Reply,
) -> (Result<(), tokio_tungstenite::tungstenite::Error>, bool) {
    let mut encoding_failed = false;
    let send = async {
        match reply {
            Reply::Message(bytes) => socket.feed(Message::Binary(bytes.into())).await?,
            Reply::Batches {
                id,
                values,
                size,
                compiled,
            } => {
                for batch in encode_batches(id, &values, size) {
                    encoding_failed = batch.is_err();
                    let message = batch.unwrap_or_else(|error| {
                        let (status, message) =
                            error_status(backend::result_error(&compiled, error));
                        encode_error(id, status, &message)
                    });
                    socket.feed(Message::Binary(message.into())).await?;
                    // An error ends the reply.
                    if encoding_failed {
                        break;
                    }
                }
            }
        }
        socket.flush().await
    };
    let sent = timeout(Duration::from_secs(5), send)
        .await
        .unwrap_or_else(|error| {
            Err(std::io::Error::new(std::io::ErrorKind::TimedOut, error).into())
        });
    (sent, encoding_failed)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pairs(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
        pairs
            .iter()
            .map(|(key, value)| ((*key).into(), (*value).into()))
            .collect()
    }

    #[test]
    fn origins_match_the_server() {
        let host = "db.example.com:8182";
        assert!(is_allowed_origin("https://DB.example.com:8182", host, true));
        for origin in [
            "https://db.example.com",
            "http://db.example.com:8182",
            "https://evil.example",
            "https://db.example.com:8182.evil.example",
            "null",
            "",
        ] {
            assert!(!is_allowed_origin(origin, host, true), "{origin}");
        }
        assert!(!is_allowed_origin("https://", "", true));
        for (origin, host) in [
            ("https://db.example.com:443", "db.example.com"),
            ("https://db.example.com", "db.example.com:443"),
        ] {
            assert!(is_allowed_origin(origin, host, true), "{origin}");
        }
        assert!(!is_allowed_origin("https://:443", ":443", true));
        // Without TLS a matching host proves nothing.
        assert!(!is_allowed_origin(
            "http://evil.example:8182",
            "evil.example:8182",
            false
        ));
        assert!(is_allowed_origin(
            "http://localhost:8182",
            "localhost:8182",
            false
        ));
    }

    #[test]
    fn valkey_tls_options_belong_together() {
        let parse = |options: &[(&str, &str)]| Config::parse_pairs(&pairs(options));
        let config = parse(&[]).unwrap();
        assert!(config.valkey_tls.is_none() && !config.cluster_plaintext);
        assert!(
            parse(&[("cluster-plaintext", "true")])
                .unwrap()
                .cluster_plaintext
        );
        let ca = ("valkey-tls-ca-file", "ca.pem");
        let certificate = ("valkey-tls-cert-file", "node.pem");
        let key = ("valkey-tls-key-file", "node.key");
        let tls = |options: &[(&str, &str)]| parse(options).unwrap().valkey_tls.unwrap();
        assert_eq!(tls(&[ca]).identity, None);
        assert_eq!(
            tls(&[ca, certificate, key]).identity,
            Some(TlsFiles {
                certificate: "node.pem".into(),
                key: "node.key".into()
            })
        );
        for (index, options) in [
            &[certificate, key][..],
            &[ca, key],
            &[ca, certificate],
            &[ca, ("cluster-plaintext", "true")],
            &[("cluster-plaintext", "maybe")],
        ]
        .into_iter()
        .enumerate()
        {
            assert!(parse(options).is_err(), "combination {index}");
        }
        assert!(
            parse(&[ca]).unwrap().valkey().is_err(),
            "a missing file must be an error"
        );
    }

    #[test]
    fn remote_connections_require_tls() {
        let parse = |options: &[(&str, &str)]| {
            Config::parse_pairs(&pairs(&[&[("graph", "g")], options].concat()))
        };
        let tls = [("tls-cert-file", "/c.pem"), ("tls-key-file", "/k.pem")];
        assert!(parse(&[]).unwrap().bind.is_loopback());
        assert!(parse(&tls).unwrap().tls.is_some());
        for address in ["0.0.0.0", "::", "192.0.2.1", "::ffff:127.0.0.1"] {
            let error = parse(&[("bind", address)]).unwrap_err();
            assert!(error.contains("require tls-cert-file"), "{error}");
            let config = parse(&[&[("bind", address)], &tls[..]].concat()).unwrap();
            assert_eq!(config.bind.to_string(), address);
        }
        assert!(parse(&[("bind", "::1")]).unwrap().tls.is_none());
        assert!(parse(&[("bind", "localhost")]).is_err());
        assert!(parse(&tls[..1]).is_err() && parse(&tls[1..]).is_err());
    }

    #[test]
    fn serves_the_configured_or_the_requested_graph() {
        let any = Config::parse_pairs(&[]).unwrap();
        assert_eq!(any.served_graph("g").unwrap(), "g");
        assert_eq!(any.served_graph("social").unwrap(), "social");
        let one = Config::parse_pairs(&pairs(&[("graph", "social")])).unwrap();
        assert_eq!(one.served_graph("g").unwrap(), "social");
        assert_eq!(one.served_graph("social").unwrap(), "social");
        assert!(one.served_graph("fraud").unwrap_err().contains("'social'"));
    }

    #[test]
    fn idle_timeout_is_bounded() {
        let parse = |value: &str| {
            Config::parse_pairs(&[
                ("graph".to_owned(), "g".to_owned()),
                ("idle-timeout-s".to_owned(), value.to_owned()),
            ])
        };
        assert_eq!(parse("60").unwrap().idle_timeout_s, 60);
        assert!(parse("0").is_err() && parse("86401").is_err());
    }

    #[test]
    fn dropping_every_element_is_opt_in() {
        let parse = |options: &[(&str, &str)]| {
            let pairs = options
                .iter()
                .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
                .collect::<Vec<_>>();
            Config::parse_pairs(&pairs)
        };
        let writable = parse(&[("graph", "g"), ("allow-writes", "true")]).unwrap();
        assert!(writable.allow_writes && !writable.allow_drop_all);
        assert!(
            parse(&[("graph", "g"), ("allow-drop-all", "true")])
                .unwrap()
                .allow_drop_all
        );
        assert!(parse(&[("graph", "g"), ("allow-drop-all", "yes")]).is_err());
    }

    #[test]
    fn bounds_configuration() {
        let config = Config::parse_pairs(&pairs(&[
            ("graph", "social"),
            ("port", "8182"),
            ("max-results", "25"),
        ]))
        .unwrap();
        assert_eq!(config.port, 8182);
        assert_eq!(config.max_results, 25);
        assert!(Config::parse_pairs(&pairs(&[("graph", "social"), ("port", "0")])).is_err());
        assert!(Config::parse_pairs(&pairs(&[("graph", "social"), ("bind", "0.0.0.0")])).is_err());
    }

    #[test]
    fn permits_only_loopback_browser_origins() {
        assert!(is_loopback_origin("http://localhost:3000"));
        assert!(is_loopback_origin("http://127.0.0.1:8080"));
        assert!(!is_loopback_origin("http://localhost.attacker.test"));
        assert!(!is_loopback_origin("http://localhost:attacker.test"));
        assert!(!is_loopback_origin("http://localhost:0"));
        assert!(!is_loopback_origin("http://localhost:8182/path"));
        assert!(!is_loopback_origin("https://example.com"));
    }
}
