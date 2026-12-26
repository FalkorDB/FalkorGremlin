use crate::backend;
use crate::limits::{Limits, PendingConnection, FAILED_LOGIN_DELAY};
use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use futures_util::{SinkExt, StreamExt};
use gremlin_core::{
    compile_with_result_limit, decode_request, encode_authenticate, encode_batches, encode_error,
    encode_success, graph_name, is_graph_name, request_id, request_options, CompiledQuery,
    GraphValue, Request, Value,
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
use tokio_rustls::rustls::{crypto::aws_lc_rs, ServerConfig};
use tokio_rustls::TlsAcceptor;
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

impl TlsFiles {
    /// Reads the files once. Renewed certificates need the module to be loaded again.
    pub fn acceptor(&self) -> Result<TlsAcceptor, String> {
        let certificates = CertificateDer::pem_file_iter(&self.certificate)
            .and_then(Iterator::collect::<Result<Vec<_>, _>>)
            .map_err(|error| format!("could not read tls-cert-file: {error}"))?;
        if certificates.is_empty() {
            return Err("tls-cert-file contains no certificate".into());
        }
        let key = PrivateKeyDer::from_pem_file(&self.key)
            .map_err(|error| format!("could not read tls-key-file: {error}"))?;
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
    shutdown: watch::Receiver<bool>,
) {
    let limits = Limits::new(config.max_connections);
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
                tasks.spawn(async move {
                    tokio::select! {
                        biased;
                        _ = connection_shutdown.changed() => {}
                        Ok(()) = evicted => {}
                        _ = serve_connection(stream, config, tls, pending) => {}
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
    connection: PendingConnection,
) {
    let mut unauthenticated = Some(connection);
    let mut _connection_permit = None;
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
    let mut pending: Vec<Request> = Vec::new();
    let mut pending_bytes = 0;
    let deadline = Instant::now() + AUTHENTICATION_TIMEOUT;
    let mut backend: Option<backend::BackendConnection> = None;
    let mut decode_errors = 0;

    loop {
        let received = if backend.is_some() {
            // Pooled driver connections stay idle between requests.
            timeout(Duration::from_secs(config.idle_timeout_s), socket.next()).await
        } else {
            timeout_at(deadline, socket.next()).await
        };
        let message = match received {
            Ok(Some(Ok(message))) => message,
            _ => return,
        };

        match message {
            Message::Binary(bytes) if bytes.len() <= MAX_REQUEST_BYTES => {
                let request = match decode_request(bytes.as_ref()) {
                    Ok(request) => request,
                    Err(error) => {
                        // WebSocket messages delimit requests, so a rejected one does not
                        // affect the next. Closing here would fail requests that a pooled
                        // driver connection has already sent.
                        let Some(id) = request_id(bytes.as_ref()) else {
                            return;
                        };
                        let response = encode_error(id, 498, &error);
                        if send_response(&mut socket, response).await.is_err() {
                            return;
                        }
                        decode_errors += 1;
                        if backend.is_none() && decode_errors >= MAX_UNAUTHENTICATED_DECODE_ERRORS {
                            return;
                        }
                        continue;
                    }
                };
                if let Some(connection) = backend.as_mut() {
                    let reply = execute_request(connection, &config, request).await;
                    if send_reply(&mut socket, reply).await.is_err() {
                        return;
                    }
                } else if request.op == "authentication" {
                    // The challenge names the first request, so its failure does too.
                    let Some(challenged) = pending.first().map(|request| request.id) else {
                        let _ = send_response(
                            &mut socket,
                            encode_error(request.id, 401, "Authentication is required"),
                        )
                        .await;
                        return;
                    };
                    let connection = unauthenticated
                        .take()
                        .expect("a connection authenticates once");
                    match authenticate_connection(&request, &config, &connection, deadline).await {
                        Ok(authenticated) => backend = Some(authenticated),
                        Err(message) => {
                            let response = encode_error(challenged, 401, &message);
                            let _ = send_response(&mut socket, response).await;
                            return;
                        }
                    }
                    _connection_permit = connection.log_in();
                    if _connection_permit.is_none() {
                        let message = "The server has reached max-connections";
                        let response = encode_error(challenged, 500, message);
                        let _ = send_response(&mut socket, response).await;
                        return;
                    }
                    pending_bytes = 0;
                    for request in std::mem::take(&mut pending) {
                        let reply = execute_request(
                            backend.as_mut().expect("authenticated connection exists"),
                            &config,
                            request,
                        )
                        .await;
                        if send_reply(&mut socket, reply).await.is_err() {
                            return;
                        }
                    }
                } else {
                    // Drivers send several requests at once on a new connection. Only the first is
                    // challenged; the others wait for the same authentication.
                    pending_bytes += bytes.len();
                    if pending.len() >= MAX_PENDING_REQUESTS || pending_bytes > MAX_REQUEST_BYTES {
                        let _ = send_response(
                            &mut socket,
                            encode_error(
                                request.id,
                                401,
                                "Too many requests before authentication",
                            ),
                        )
                        .await;
                        return;
                    }
                    let id = request.id;
                    pending.push(request);
                    if pending.len() == 1
                        && send_response(&mut socket, encode_authenticate(id))
                            .await
                            .is_err()
                    {
                        return;
                    }
                }
            }
            Message::Binary(_) => {
                return;
            }
            Message::Ping(payload) => {
                if !matches!(
                    timeout(Duration::from_secs(5), socket.send(Message::Pong(payload))).await,
                    Ok(Ok(()))
                ) {
                    return;
                }
            }
            Message::Pong(_) => {}
            Message::Close(_) => return,
            Message::Text(_) | Message::Frame(_) => return,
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
    config: &Config,
    connection: &PendingConnection,
    deadline: Instant,
) -> Result<backend::BackendConnection, String> {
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
    let (port, username, password) = (config.valkey_port, username.to_owned(), password.to_owned());
    let login_deadline = deadline.min(Instant::now() + Duration::from_secs(5));
    // A task of its own holds the permit, so that neither disconnecting nor an eviction shortens the
    // delay after a failed login.
    let checks = connection.login_checks();
    let login = tokio::spawn(async move {
        let check = async {
            let _check = checks.acquire().await;
            backend::authenticate(port, &username, &password).await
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

async fn execute_request(
    connection: &mut backend::BackendConnection,
    config: &Config,
    request: Request,
) -> Reply {
    let reject = |status, message: &str| Reply::Message(encode_error(request.id, status, message));
    let compiled = compile_with_result_limit(&request, config.max_results);
    let (compiled, options) = match (compiled, request_options(&request)) {
        (Ok(compiled), Ok(options)) => (compiled, options),
        (Err(error), _) | (_, Err(error)) => return reject(498, &error.to_string()),
    };
    let graph = match graph_name(&request) {
        Ok(name) => match config.served_graph(name) {
            Ok(graph) => graph,
            Err(error) => return reject(498, &error),
        },
        Err(error) => return reject(498, &error.to_string()),
    };
    if compiled.is_write && !config.allow_writes {
        return reject(498, "Gremlin writes are disabled");
    }
    if compiled.drops_all && !config.allow_drop_all {
        return reject(
            498,
            "Dropping every vertex or edge requires the allow-drop-all module option",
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
            Some(size) => Reply::Batches {
                id: request.id,
                values,
                size,
                compiled,
            },
            None => encode_success(request.id, &values).map_or_else(
                |error| reject(500, &backend::result_error(&compiled, error)),
                Reply::Message,
            ),
        },
        Ok(Err(error)) => reject(500, &error),
        Err(_) => {
            connection.reset();
            reject(
                500,
                if compiled.is_write {
                    "Traversal timed out; the write may have been applied"
                } else {
                    "Traversal exceeded its timeout"
                },
            )
        }
    }
}

async fn send_response(
    socket: &mut ClientSocket,
    bytes: Vec<u8>,
) -> Result<(), tokio_tungstenite::tungstenite::Error> {
    send_reply(socket, Reply::Message(bytes)).await
}

/// Sends all messages of a reply within one deadline, so that a client cannot hold its place longer
/// by asking for small batches. Batches are encoded one at a time, because together they can need
/// much more memory than their values.
async fn send_reply(
    socket: &mut ClientSocket,
    reply: Reply,
) -> Result<(), tokio_tungstenite::tungstenite::Error> {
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
                    let failed = batch.is_err();
                    let message = batch.unwrap_or_else(|error| {
                        encode_error(id, 500, &backend::result_error(&compiled, error))
                    });
                    socket.feed(Message::Binary(message.into())).await?;
                    // An error ends the reply.
                    if failed {
                        break;
                    }
                }
            }
        }
        socket.flush().await
    };
    timeout(Duration::from_secs(5), send)
        .await
        .map_err(|error| std::io::Error::new(std::io::ErrorKind::TimedOut, error))?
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
