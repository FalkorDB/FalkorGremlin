//! Connections to the local Valkey server and, in a cluster, to the nodes it redirects to.

use crate::backend::{write_command, RespDecoder, RespReply, MAX_RESPONSE_BYTES};
use redis::Value as RedisValue;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncWrite, BufReader};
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
        connection.keep(Node::Local, stream);
        Ok(connection)
    }

    /// Runs a command whose only key is `key`, on the node that has it.
    pub async fn command(
        &mut self,
        key: &str,
        arguments: &[&[u8]],
    ) -> Result<RespReply, CommandError> {
        let slot = slot(key.as_bytes());
        let mut node = self.slots.get(&slot).cloned().unwrap_or(Node::Local);
        // What an earlier redirect said may be outdated. The local server knows better.
        let mut remembered = node != Node::Local;
        let mut asking = false;
        for _ in 0..=MAX_REDIRECTS {
            // The stream is put back only after a complete reply, so that a query that is canceled
            // or fails cannot leave a reply for the next one.
            let mut stream = match self.take_or_connect(&node).await {
                Ok(stream) => stream,
                Err(error) => {
                    self.slots.remove(&slot);
                    if !remembered {
                        return Err(CommandError::NotSent(error));
                    }
                    (node, remembered) = (Node::Local, false);
                    continue;
                }
            };
            let reply = match exchange(&mut stream, asking, arguments).await {
                Ok(reply) => reply,
                Err(error) => {
                    self.slots.remove(&slot);
                    return Err(CommandError::NoReply(error));
                }
            };
            self.keep(node.clone(), stream);
            let redirect = match &reply {
                RespReply::Rejected(error) => Redirect::parse(error, &node),
                RespReply::Value(_) => None,
            };
            let Some(redirect) = redirect else {
                return Ok(reply);
            };
            asking = redirect.ask;
            if !asking {
                self.slots.remove(&slot);
                if remembered {
                    (node, remembered) = (Node::Local, false);
                    continue;
                }
                self.slots.insert(slot, redirect.node.clone());
            }
            (node, remembered) = (redirect.node, false);
        }
        self.slots.remove(&slot);
        Err(CommandError::NotSent(
            "The Valkey cluster redirected the query too often".into(),
        ))
    }

    #[cfg(test)]
    pub fn is_open(&self) -> bool {
        !self.open.is_empty()
    }

    async fn take_or_connect(&mut self, node: &Node) -> Result<Stream, String> {
        match self.open.iter().position(|(open, _)| open == node) {
            Some(index) => Ok(self.open.remove(index).1),
            None => self.connect(node).await,
        }
    }

    fn keep(&mut self, node: Node, stream: Stream) {
        if self.open.len() == MAX_OPEN_NODES {
            self.open.remove(0);
        }
        self.open.push((node, stream));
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

async fn exchange(
    stream: &mut Stream,
    asking: bool,
    arguments: &[&[u8]],
) -> Result<RespReply, String> {
    if asking {
        write_command(stream.get_mut(), &[b"ASKING"])
            .await
            .map_err(|error| error.to_string())?;
        let reply = RespDecoder::new(stream, 4096).decode().await?;
        if matches!(reply, RespReply::Rejected(_)) {
            return Ok(reply);
        }
    }
    write_command(stream.get_mut(), arguments)
        .await
        .map_err(|error| error.to_string())?;
    RespDecoder::new(stream, MAX_RESPONSE_BYTES).decode().await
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
mod tests {
    use super::*;
    use tokio::net::TcpListener;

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
                let (mut socket, _) = listener.accept().await.unwrap();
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
        BackendConnection::log_in(Arc::new(valkey), "user".into(), "password".into())
            .await
            .unwrap()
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
        assert_eq!(connection.command("social", &[b"READ"]).await, value(1));
        assert_eq!(connection.command("social", &[b"READ"]).await, value(2));
        assert_eq!(connection.command("fraud", &[b"READ"]).await, value(3));
        // The slot has not moved yet, so the next command asks the local server again.
        assert_eq!(connection.command("fraud", &[b"READ"]).await, value(4));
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
        assert_eq!(connection.command("social", &[b"READ"]).await, value(1));
        old_task.await.unwrap();
        connection.open.retain(|(node, _)| *node == Node::Local);
        assert_eq!(connection.command("social", &[b"READ"]).await, value(2));
        assert_eq!(connection.slots[&9628], remote("127.0.0.1", new));
    }

    #[tokio::test]
    async fn gives_up_on_failing_redirects() {
        // Port 1 refuses connections.
        let (local, _task) = node(vec![vec!["-MOVED 9628 127.0.0.1:1\r\n".into()]]).await;
        let mut connection = log_in(local).await;
        assert!(matches!(
            connection.command("social", &[b"READ"]).await,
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
            connection.command("social", &[b"READ"]).await,
            Err(CommandError::NotSent(
                "The Valkey cluster redirected the query too often".into()
            ))
        );
    }
}
