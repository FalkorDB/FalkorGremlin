//! Connections to the local Valkey server and, in a cluster, to the nodes it redirects to.

use crate::resp::{write_command, LargeReply, RespDecoder, RespReply, MAX_RESPONSE_BYTES};
use redis::Value as RedisValue;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, BufReader};
use tokio::net::TcpStream;
use tokio_rustls::rustls::pki_types::ServerName;
use tokio_rustls::TlsConnector;

/// Connections that one client keeps open, each to another node.
const MAX_OPEN_NODES: usize = 8;
const MAX_REDIRECTS: usize = 5;
const LOCAL_CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
/// Shorter, so that a query can still find the new primary after a node has failed.
const NODE_CONNECT_TIMEOUT: Duration = Duration::from_secs(2);

/// How to reach Valkey.
pub struct Valkey {
    pub port: u16,
    /// Used for all nodes, because a node only announces the TLS ports of others over TLS.
    pub tls: Option<TlsConnector>,
    /// Whether passwords and data may go to other hosts without TLS.
    pub cluster_plaintext: bool,
}

pub trait Transport: AsyncRead + AsyncWrite + Send + Sync + Unpin {}
impl<T: AsyncRead + AsyncWrite + Send + Sync + Unpin> Transport for T {}
pub type Stream = BufReader<Box<dyn Transport>>;

#[derive(Clone, Debug, PartialEq)]
enum Node {
    Local,
    Remote { host: String, port: u16 },
}

#[derive(Debug, PartialEq)]
pub enum CommandError {
    /// The command did not run.
    NotSent(String),
    /// The connection failed, so the command may have run.
    NoReply(String),
}

/// The connections of one client. All of them log in as its user, so each node checks its ACL.
pub struct BackendConnection {
    valkey: Arc<Valkey>,
    username: String,
    password: String,
    /// Idle connections, the most recently used last.
    open: Vec<(Node, Stream)>,
    /// The nodes of the slots that the local server has redirected.
    slots: HashMap<u16, Node>,
}

impl BackendConnection {
    pub async fn log_in(
        valkey: Arc<Valkey>,
        username: String,
        password: String,
    ) -> Result<Self, String> {
        let mut connection = Self {
            valkey,
            username,
            password,
            open: Vec::new(),
            slots: HashMap::new(),
        };
        let stream = connection.connect(&Node::Local).await?;
        connection.open.push((Node::Local, stream));
        Ok(connection)
    }

    /// Runs a command whose only key is `key`, on the node that has it. A large reply comes with its
    /// place among those, to be kept until the reply has been converted.
    pub async fn command(
        &mut self,
        key: &str,
        arguments: &[&[u8]],
    ) -> Result<(RespReply, Option<LargeReply>), CommandError> {
        let slot = slot(key.as_bytes());
        // Forgotten until the node has answered, so that after a query that fails or is canceled, the
        // next one asks the local server.
        let mut owner = self.slots.remove(&slot);
        let mut node = owner.clone().unwrap_or(Node::Local);
        // What an earlier redirect said may be outdated. The local server knows better.
        let mut remembered = owner.is_some();
        let mut asking = false;
        for _ in 0..=MAX_REDIRECTS {
            // The stream is put back only after a complete reply, so that a query that is canceled
            // or fails cannot leave a reply for the next one.
            let mut stream = match self.take_or_connect(&node).await {
                Ok(stream) => stream,
                Err(_) if remembered => {
                    (node, owner, remembered) = (Node::Local, None, false);
                    continue;
                }
                Err(error) => return Err(CommandError::NotSent(error)),
            };
            let (reply, large) = exchange(&mut stream, asking, arguments).await?;
            self.open.push((node.clone(), stream));
            // A node that has lost the cluster does not run commands. Another may have its slots now.
            if remembered
                && matches!(&reply, RespReply::Rejected(error) if error.starts_with("CLUSTERDOWN"))
            {
                (node, owner, remembered) = (Node::Local, None, false);
                continue;
            }
            let redirect = match &reply {
                RespReply::Rejected(error) => Redirect::parse(error, &node),
                RespReply::Value(_) => None,
            };
            let Some(redirect) = redirect else {
                if let Some(owner) = owner {
                    self.slots.insert(slot, owner);
                }
                return Ok((reply, large));
            };
            asking = redirect.ask;
            if !asking {
                if remembered {
                    (node, owner, remembered) = (Node::Local, None, false);
                    continue;
                }
                owner = Some(redirect.node.clone());
            }
            (node, remembered) = (redirect.node, false);
        }
        Err(CommandError::NotSent(
            "The Valkey cluster redirected the query too often".into(),
        ))
    }

    #[cfg(test)]
    pub fn is_open(&self) -> bool {
        !self.open.is_empty()
    }

    async fn take_or_connect(&mut self, node: &Node) -> Result<Stream, String> {
        if let Some(index) = self.open.iter().position(|(open, _)| open == node) {
            let (_, mut stream) = self.open.remove(index);
            if is_idle(&mut stream).await {
                return Ok(stream);
            }
        }
        if self.open.len() == MAX_OPEN_NODES {
            self.open.remove(0);
        }
        self.connect(node).await
    }

    async fn connect(&self, node: &Node) -> Result<Stream, String> {
        let (host, port, name, limit) = match node {
            Node::Local => (
                "127.0.0.1",
                self.valkey.port,
                "the local Valkey server",
                LOCAL_CONNECT_TIMEOUT,
            ),
            Node::Remote { host, port } => (
                host.as_str(),
                *port,
                "the Valkey node that has the graph",
                NODE_CONNECT_TIMEOUT,
            ),
        };
        tokio::time::timeout(limit, self.connect_to(host, port, name))
            .await
            .map_err(|_| format!("Timed out connecting to {name}"))?
    }

    async fn connect_to(&self, host: &str, port: u16, name: &str) -> Result<Stream, String> {
        let socket = TcpStream::connect((host, port))
            .await
            .map_err(|_| format!("Could not connect to {name}"))?;
        socket
            .set_nodelay(true)
            .map_err(|error| format!("Could not configure the connection to {name}: {error}"))?;
        let transport: Box<dyn Transport> = if let Some(tls) = &self.valkey.tls {
            let server = ServerName::try_from(host.to_owned())
                .map_err(|_| format!("The address of {name} is invalid"))?;
            let stream = tls
                .connect(server, socket)
                .await
                .map_err(|error| format!("Could not use TLS with {name}: {error}"))?;
            Box::new(stream)
        } else {
            let local = socket
                .peer_addr()
                .is_ok_and(|address| address.ip().to_canonical().is_loopback());
            if !local && !self.valkey.cluster_plaintext {
                return Err(format!(
                    "The graph is on another host. Connecting to {name} requires valkey-tls-ca-file, or cluster-plaintext true"
                ));
            }
            Box::new(socket)
        };
        let mut stream = BufReader::new(transport);
        let failed = || format!("Could not authenticate with {name}");
        write_command(
            stream.get_mut(),
            &[b"AUTH", self.username.as_bytes(), self.password.as_bytes()],
        )
        .await
        .map_err(|_| failed())?;
        match RespDecoder::new(&mut stream, 4096).decode().await {
            Ok(RespReply::Value(RedisValue::Okay)) => Ok(stream),
            _ => Err(failed()),
        }
    }
}

/// Whether nothing has arrived on a connection that waits for a command. Otherwise, the server has
/// closed it, for example because it restarted.
async fn is_idle(stream: &mut Stream) -> bool {
    tokio::select! {
        biased;
        _ = stream.fill_buf() => false,
        () = std::future::ready(()) => true,
    }
}

async fn exchange(
    stream: &mut Stream,
    asking: bool,
    arguments: &[&[u8]],
) -> Result<(RespReply, Option<LargeReply>), CommandError> {
    if asking {
        let not_sent = |error: String| CommandError::NotSent(format!("ASKING failed: {error}"));
        write_command(stream.get_mut(), &[b"ASKING"])
            .await
            .map_err(|error| not_sent(error.to_string()))?;
        let reply = RespDecoder::new(stream, 4096)
            .decode()
            .await
            .map_err(not_sent)?;
        if matches!(reply, RespReply::Rejected(_)) {
            return Ok((reply, None));
        }
    }
    write_command(stream.get_mut(), arguments)
        .await
        .map_err(|error| CommandError::NoReply(error.to_string()))?;
    let mut decoder = RespDecoder::new(stream, MAX_RESPONSE_BYTES);
    let reply = decoder.decode().await.map_err(CommandError::NoReply)?;
    Ok((reply, decoder.large))
}

#[derive(Debug, PartialEq)]
struct Redirect {
    /// The slot is moving: only this command goes to the node, after `ASKING`.
    ask: bool,
    node: Node,
}

impl Redirect {
    /// Reads `MOVED slot host:port` or `ASK slot host:port`, sent by `from`.
    fn parse(error: &str, from: &Node) -> Option<Self> {
        let mut words = error.split(' ');
        let ask = match words.next()? {
            "MOVED" => false,
            "ASK" => true,
            _ => return None,
        };
        words.next()?.parse::<u16>().ok()?;
        // IPv6 addresses have no brackets here.
        let (host, port) = words.next()?.rsplit_once(':')?;
        let port = port.parse().ok().filter(|port| *port != 0)?;
        let host = match (host, from) {
            // The node does not know its name. Valkey defines this as the host that was asked.
            ("", Node::Local) => "127.0.0.1",
            ("", Node::Remote { host, .. }) => host,
            ("?", _) => return None,
            (host, _) => host,
        };
        let node = Node::Remote {
            host: host.to_owned(),
            port,
        };
        Some(Self { ask, node })
    }
}

/// The cluster slot of a key: CRC-16/XMODEM of the key, or of its `{hash tag}`.
fn slot(key: &[u8]) -> u16 {
    let tag = key.iter().position(|byte| *byte == b'{').and_then(|open| {
        let rest = &key[open + 1..];
        let close = rest.iter().position(|byte| *byte == b'}')?;
        (close > 0).then(|| &rest[..close])
    });
    let crc = tag.unwrap_or(key).iter().fold(0_u16, |crc, byte| {
        (0..8).fold(crc ^ (u16::from(*byte) << 8), |crc, _| {
            (crc << 1) ^ if crc & 0x8000 == 0 { 0 } else { 0x1021 }
        })
    });
    crc % 16384
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use tokio::net::TcpListener;

    /// The servers in these tests accept every password.
    pub fn any_password() -> String {
        std::process::id().to_string()
    }

    fn remote(host: &str, port: u16) -> Node {
        Node::Remote {
            host: host.into(),
            port,
        }
    }

    #[test]
    fn computes_cluster_slots() {
        // From CLUSTER KEYSLOT.
        for (key, expected) in [("social", 9628), ("fraud", 3217), ("g", 7233)] {
            assert_eq!(slot(key.as_bytes()), expected, "{key}");
        }
        assert_eq!(slot(b"123456789"), 0x31C3);
        assert_eq!(slot(b"a{social}b"), 9628);
        assert_ne!(slot(b"{}social"), slot(b""));
    }

    #[test]
    fn parses_redirects() {
        let parse = |error: &str, from: &Node| Redirect::parse(error, from);
        let moved = |node| Some(Redirect { ask: false, node });
        assert_eq!(
            parse("MOVED 9628 10.0.0.2:6379", &Node::Local),
            moved(remote("10.0.0.2", 6379))
        );
        assert_eq!(
            parse("ASK 9628 node.example:6379", &Node::Local),
            Some(Redirect {
                ask: true,
                node: remote("node.example", 6379)
            })
        );
        assert_eq!(
            parse("MOVED 1 fd00::1:6379", &Node::Local),
            moved(remote("fd00::1", 6379))
        );
        assert_eq!(
            parse("MOVED 1 :7000", &Node::Local),
            moved(remote("127.0.0.1", 7000))
        );
        assert_eq!(
            parse("MOVED 1 :7000", &remote("10.0.0.2", 1)),
            moved(remote("10.0.0.2", 7000))
        );
        for error in [
            "MOVED 1 ?:7000",
            "MOVED 1 host:0",
            "MOVED 1 host",
            "MOVED x host:1",
            "MOVED",
            "ERR MOVED 1 host:1",
        ] {
            assert_eq!(parse(error, &Node::Local), None, "{error}");
        }
    }

    /// A server that answers each connection's commands, after `AUTH`, with the next replies.
    async fn node(connections: Vec<Vec<String>>) -> (u16, tokio::task::JoinHandle<Vec<String>>) {
        use tokio::io::AsyncWriteExt;
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let task = tokio::spawn(async move {
            let mut commands = Vec::new();
            for replies in connections {
                let (socket, _) = listener.accept().await.unwrap();
                let mut socket = BufReader::new(socket);
                for reply in std::iter::once("+OK\r\n".to_owned()).chain(replies) {
                    let command = RespDecoder::new(&mut socket, 1024).decode().await.unwrap();
                    let RespReply::Value(RedisValue::Array(words)) = command else {
                        panic!("expected a command");
                    };
                    let RedisValue::BulkString(name) = &words[0] else {
                        panic!("expected a command name");
                    };
                    commands.push(String::from_utf8(name.clone()).unwrap());
                    socket.write_all(reply.as_bytes()).await.unwrap();
                }
            }
            commands
        });
        (port, task)
    }

    async fn log_in(port: u16) -> BackendConnection {
        let valkey = Valkey {
            port,
            tls: None,
            cluster_plaintext: false,
        };
        BackendConnection::log_in(Arc::new(valkey), "user".into(), any_password())
            .await
            .unwrap()
    }

    async fn reply(
        connection: &mut BackendConnection,
        key: &str,
        arguments: &[&[u8]],
    ) -> Result<RespReply, CommandError> {
        connection
            .command(key, arguments)
            .await
            .map(|(reply, _)| reply)
    }

    fn value(number: i64) -> Result<RespReply, CommandError> {
        Ok(RespReply::Value(RedisValue::Int(number)))
    }

    #[tokio::test]
    async fn follows_redirects_and_remembers_moved_slots() {
        let (target, target_task) = node(vec![vec![":1\r\n".into(), ":2\r\n".into()]]).await;
        let (importing, importing_task) = node(vec![vec!["+OK\r\n".into(), ":3\r\n".into()]]).await;
        let (local, local_task) = node(vec![vec![
            format!("-MOVED 9628 127.0.0.1:{target}\r\n"),
            format!("-ASK 3217 127.0.0.1:{importing}\r\n"),
            ":4\r\n".into(),
        ]])
        .await;
        let mut connection = log_in(local).await;
        assert_eq!(reply(&mut connection, "social", &[b"READ"]).await, value(1));
        assert_eq!(reply(&mut connection, "social", &[b"READ"]).await, value(2));
        assert_eq!(reply(&mut connection, "fraud", &[b"READ"]).await, value(3));
        // The slot has not moved yet, so the next command asks the local server again.
        assert_eq!(reply(&mut connection, "fraud", &[b"READ"]).await, value(4));
        assert_eq!(target_task.await.unwrap(), ["AUTH", "READ", "READ"]);
        assert_eq!(importing_task.await.unwrap(), ["AUTH", "ASKING", "READ"]);
        assert_eq!(local_task.await.unwrap(), ["AUTH", "READ", "READ", "READ"]);
    }

    #[tokio::test]
    async fn asks_the_local_server_when_a_remembered_node_is_gone() {
        let (old, old_task) = node(vec![vec![":1\r\n".into()]]).await;
        let (new, _new_task) = node(vec![vec![":2\r\n".into()]]).await;
        let (local, _local_task) = node(vec![vec![
            format!("-MOVED 9628 127.0.0.1:{old}\r\n"),
            format!("-MOVED 9628 127.0.0.1:{new}\r\n"),
        ]])
        .await;
        let mut connection = log_in(local).await;
        assert_eq!(reply(&mut connection, "social", &[b"READ"]).await, value(1));
        old_task.await.unwrap();
        // Wait until the client has noticed that the connection is closed.
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(reply(&mut connection, "social", &[b"READ"]).await, value(2));
        assert_eq!(connection.slots[&9628], remote("127.0.0.1", new));
    }

    #[tokio::test]
    async fn asks_the_local_server_when_a_remembered_node_lost_the_cluster() {
        let down = "-CLUSTERDOWN The cluster is down\r\n".to_owned();
        let (old, _old_task) = node(vec![vec![down.clone()]]).await;
        let (local, _local_task) = node(vec![vec![":1\r\n".into(), down]]).await;
        let mut connection = log_in(local).await;
        connection.slots.insert(9628, remote("127.0.0.1", old));
        assert_eq!(reply(&mut connection, "social", &[b"READ"]).await, value(1));
        assert!(connection.slots.is_empty());
        // The local server's own answer is final.
        assert!(matches!(
            reply(&mut connection, "social", &[b"READ"]).await,
            Ok(RespReply::Rejected(_))
        ));
    }

    #[tokio::test]
    async fn replaces_a_connection_that_the_server_has_closed() {
        let (local, task) = node(vec![vec![":1\r\n".into()], vec![":2\r\n".into()]]).await;
        let mut connection = log_in(local).await;
        assert_eq!(
            reply(&mut connection, "social", &[b"WRITE"]).await,
            value(1)
        );
        // The node closes the first connection once it has answered.
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(
            reply(&mut connection, "social", &[b"WRITE"]).await,
            value(2)
        );
        assert_eq!(task.await.unwrap(), ["AUTH", "WRITE", "AUTH", "WRITE"]);
    }

    #[tokio::test]
    async fn gives_up_on_failing_redirects() {
        // Port 1 refuses connections.
        let (local, _task) = node(vec![vec!["-MOVED 9628 127.0.0.1:1\r\n".into()]]).await;
        let mut connection = log_in(local).await;
        assert!(matches!(
            reply(&mut connection, "social", &[b"READ"]).await,
            Err(CommandError::NotSent(_))
        ));
        assert!(connection.slots.is_empty());

        // Every node says that the next one has the slot.
        let mut next = 1;
        for _ in 0..=MAX_REDIRECTS {
            (next, _) = node(vec![vec![format!("-MOVED 9628 127.0.0.1:{next}\r\n")]]).await;
        }
        let mut connection = log_in(next).await;
        assert_eq!(
            reply(&mut connection, "social", &[b"READ"]).await,
            Err(CommandError::NotSent(
                "The Valkey cluster redirected the query too often".into()
            ))
        );
    }

    #[tokio::test]
    async fn a_canceled_query_forgets_its_node() {
        // A node that accepts connections but never answers, as one that has failed may do.
        let silent = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let old = silent.local_addr().unwrap().port();
        let (local, _task) = node(vec![vec![":1\r\n".into()]]).await;
        let mut connection = log_in(local).await;
        connection.slots.insert(9628, remote("127.0.0.1", old));
        let command = reply(&mut connection, "social", &[b"READ"]);
        assert!(tokio::time::timeout(Duration::from_millis(50), command)
            .await
            .is_err());
        assert_eq!(reply(&mut connection, "social", &[b"READ"]).await, value(1));
    }

    #[tokio::test]
    async fn a_failure_before_the_command_does_not_count_as_sent() {
        for (replies, sent) in [(vec![], false), (vec!["+OK\r\n".to_owned()], true)] {
            // The node disconnects after these replies.
            let (importing, _importing_task) = node(vec![replies]).await;
            let ask = format!("-ASK 9628 127.0.0.1:{importing}\r\n");
            let (local, _local_task) = node(vec![vec![ask]]).await;
            let error = log_in(local)
                .await
                .command("social", &[b"WRITE"])
                .await
                .unwrap_err();
            assert_eq!(matches!(error, CommandError::NoReply(_)), sent, "{error:?}");
        }
    }

    #[tokio::test]
    async fn closes_the_oldest_connection_before_opening_another() {
        let (local, _task) = node(vec![vec![]]).await;
        let mut connection = log_in(local).await;
        for _ in 0..MAX_OPEN_NODES + 1 {
            let (port, _task) = node(vec![vec![]]).await;
            let next = remote("127.0.0.1", port);
            let stream = connection.take_or_connect(&next).await.unwrap();
            assert!(connection.open.len() < MAX_OPEN_NODES);
            connection.open.push((next, stream));
        }
        assert!(connection.open.iter().all(|(node, _)| *node != Node::Local));
    }
}
