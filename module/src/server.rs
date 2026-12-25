use crate::backend;
use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use futures_util::{SinkExt, StreamExt};
use gremlin_core::{
    compile_with_result_limit, decode_request, encode_authenticate, encode_error, encode_success,
    request_id, Request, Value,
};
use std::sync::Arc;
use std::time::Duration;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{watch, Semaphore};
use tokio::task::JoinSet;
use tokio::time::{timeout, timeout_at, Instant};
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
    pub graph: String,
    pub port: u16,
    pub valkey_port: u16,
    pub max_connections: usize,
    pub max_results: usize,
    pub query_timeout_ms: u64,
    pub idle_timeout_s: u64,
    pub allow_writes: bool,
    pub allow_drop_all: bool,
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
        let mut port = 8182;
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
                    if value.is_empty() || value.chars().any(char::is_control) {
                        return Err(
                            "graph must be non-empty and contain no control characters".into()
                        );
                    }
                    graph = Some(value.clone());
                }
                "port" => port = parse_port(key, value)?,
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

        Ok(Self {
            graph: graph.ok_or("the 'graph' module option is required")?,
            port,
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

pub async fn serve(listener: TcpListener, config: Config, shutdown: watch::Receiver<bool>) {
    let connections = Arc::new(Semaphore::new(config.max_connections));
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
                let Ok((stream, _)) = accepted else {
                    // Errors such as running out of file descriptors repeat until a connection
                    // closes, so retrying at once would keep a CPU core busy.
                    tokio::time::sleep(Duration::from_millis(100)).await;
                    continue;
                };
                let permit = match connections.clone().try_acquire_owned() {
                    Ok(permit) => permit,
                    Err(_) => {
                        drop(stream);
                        continue;
                    }
                };
                let mut connection_shutdown = shutdown.clone();
                let config = config.clone();
                tasks.spawn(async move {
                    let _permit = permit;
                    tokio::select! {
                        biased;
                        _ = connection_shutdown.changed() => {}
                        _ = serve_connection(stream, config) => {}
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

async fn serve_connection(stream: TcpStream, config: Config) {
    let mut socket = match timeout(Duration::from_secs(3), accept_websocket(stream)).await {
        Ok(Ok(socket)) => socket,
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
                    let response = execute_request(connection, &config, request).await;
                    if send_response(&mut socket, response).await.is_err() {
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
                    let auth_result = timeout_at(
                        deadline.min(Instant::now() + Duration::from_secs(5)),
                        authenticate_connection(&request, &mut backend, &config),
                    )
                    .await;
                    let auth_result = match auth_result {
                        Ok(result) => result,
                        Err(_) => Err("Valkey authentication timed out".into()),
                    };
                    if let Err(message) = auth_result {
                        let _ = send_response(&mut socket, encode_error(challenged, 401, &message))
                            .await;
                        return;
                    }
                    pending_bytes = 0;
                    for request in std::mem::take(&mut pending) {
                        let response = execute_request(
                            backend.as_mut().expect("authenticated connection exists"),
                            &config,
                            request,
                        )
                        .await;
                        if send_response(&mut socket, response).await.is_err() {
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
    stream: TcpStream,
) -> Result<WebSocketStream<TcpStream>, tokio_tungstenite::tungstenite::Error> {
    let config = WebSocketConfig::default()
        .max_message_size(Some(MAX_REQUEST_BYTES))
        .max_frame_size(Some(MAX_REQUEST_BYTES));
    tokio_tungstenite::accept_hdr_async_with_config(
        stream,
        |request: &WsRequest, response| {
            if let Some(origin) = request.headers().get("origin") {
                let origin = origin.to_str().unwrap_or_default();
                if !is_loopback_origin(origin) {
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
    backend: &mut Option<backend::BackendConnection>,
    config: &Config,
) -> Result<(), String> {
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
    *backend = Some(backend::authenticate(config.valkey_port, username, password).await?);
    Ok(())
}

async fn execute_request(
    connection: &mut backend::BackendConnection,
    config: &Config,
    request: Request,
) -> Vec<u8> {
    let compiled = match compile_with_result_limit(&request, config.max_results) {
        Ok(compiled) => compiled,
        Err(error) => return encode_error(request.id, 498, &error.to_string()),
    };
    if compiled.is_write && !config.allow_writes {
        return encode_error(request.id, 498, "Gremlin writes are disabled");
    }
    if compiled.drops_all && !config.allow_drop_all {
        return encode_error(
            request.id,
            498,
            "Dropping every vertex or edge requires the allow-drop-all module option",
        );
    }
    let query = backend::query(
        connection,
        &config.graph,
        &compiled,
        config.query_timeout_ms,
    );
    let result = timeout(Duration::from_millis(config.query_timeout_ms), query).await;
    match result {
        Ok(Ok(values)) => match encode_success(request.id, &values) {
            Ok(response) => response,
            Err(error) => encode_error(request.id, 500, &backend::result_error(&compiled, error)),
        },
        Ok(Err(error)) => encode_error(request.id, 500, &error),
        Err(_) => {
            connection.reset();
            let message = if compiled.is_write {
                "Traversal timed out; the write may have been applied"
            } else {
                "Traversal exceeded the configured timeout"
            };
            encode_error(request.id, 500, message)
        }
    }
}

async fn send_response(
    socket: &mut WebSocketStream<TcpStream>,
    bytes: Vec<u8>,
) -> Result<(), tokio_tungstenite::tungstenite::Error> {
    timeout(
        Duration::from_secs(5),
        socket.send(Message::Binary(bytes.into())),
    )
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
    fn requires_a_graph_and_bounds_configuration() {
        assert!(Config::parse_pairs(&[]).unwrap_err().contains("required"));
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
