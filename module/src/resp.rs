//! The RESP protocol of Valkey, with limits on the size of replies.

use redis::Value as RedisValue;
use std::io;
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::sync::{Semaphore, SemaphorePermit};

pub const MAX_RESPONSE_BYTES: usize = 16 * 1024 * 1024;
const MAX_RESPONSE_VALUES: usize = 2_500_000;
const MAX_RESP_DEPTH: usize = 64;
const WIRE_LIMIT: &str = "FalkorDB response exceeds the 16 MiB wire limit";
/// A large reply is usually available without waiting, but its reader shares a thread with others.
/// A reply with more bytes than this is large.
const BYTES_BETWEEN_YIELDS: usize = 64 * 1024;
/// Large replies that are read and converted at the same time. Their values need much more memory
/// than their bytes, and the CPU is shared with the database.
static LARGE_REPLIES: Semaphore = Semaphore::const_new(2);

/// The place of a large reply among `LARGE_REPLIES`, held until its conversion is complete.
pub type LargeReply = SemaphorePermit<'static>;

pub async fn write_command<W: AsyncWrite + Unpin>(
    stream: &mut W,
    arguments: &[&[u8]],
) -> Result<(), io::Error> {
    let mut command = Vec::new();
    command.extend_from_slice(format!("*{}\r\n", arguments.len()).as_bytes());
    for argument in arguments {
        command.extend_from_slice(format!("${}\r\n", argument.len()).as_bytes());
        command.extend_from_slice(argument);
        command.extend_from_slice(b"\r\n");
    }
    stream.write_all(&command).await?;
    stream.flush().await
}

pub struct RespDecoder<'a, R> {
    reader: &'a mut R,
    remaining: usize,
    values_remaining: usize,
    /// The current line, without its end.
    line: Vec<u8>,
    /// Bytes read since other tasks could last run.
    unyielded: usize,
    /// Present once the reply has turned out to be large.
    pub large: Option<LargeReply>,
}

#[derive(Debug, PartialEq)]
pub enum RespReply {
    Value(RedisValue),
    Rejected(String),
}

impl<'a, R> RespDecoder<'a, R>
where
    R: AsyncBufRead + Unpin,
{
    pub fn new(reader: &'a mut R, max_bytes: usize) -> Self {
        Self {
            reader,
            remaining: max_bytes,
            values_remaining: MAX_RESPONSE_VALUES,
            line: Vec::new(),
            unyielded: 0,
            large: None,
        }
    }

    pub async fn decode(&mut self) -> Result<RespReply, String> {
        // The arrays around the next value, each with its length.
        let mut arrays: Vec<(Vec<RedisValue>, usize)> = Vec::new();
        loop {
            if arrays.len() > MAX_RESP_DEPTH {
                return Err("FalkorDB response nesting exceeds the limit".into());
            }
            if self.values_remaining == 0 {
                return Err("FalkorDB response contains too many values".into());
            }
            self.values_remaining -= 1;
            self.read_line().await?;
            let mut value = match self.line.split_first() {
                Some((b'+', text)) => {
                    let text = std::str::from_utf8(text)
                        .map_err(|_| "FalkorDB returned an invalid RESP string")?;
                    if text == "OK" {
                        RedisValue::Okay
                    } else {
                        RedisValue::SimpleString(text.to_owned())
                    }
                }
                Some((b'-', error)) => {
                    let error = String::from_utf8_lossy(error);
                    if arrays.is_empty() {
                        return Ok(RespReply::Rejected(error.into_owned()));
                    }
                    return Err(format!("Valkey command failed: {error}"));
                }
                Some((b':', number)) => RedisValue::Int(
                    integer(number).ok_or("FalkorDB returned an invalid RESP integer")?,
                ),
                Some((b'$', length)) => match self.length(length, "bulk")? {
                    None => RedisValue::Nil,
                    Some(length) => RedisValue::BulkString(self.bulk(length).await?),
                },
                Some((b'*', length)) => match self.length(length, "array")? {
                    None => RedisValue::Nil,
                    Some(0) => RedisValue::Array(Vec::new()),
                    Some(length) => {
                        if length > self.values_remaining || length > self.remaining / 3 {
                            return Err("FalkorDB response contains too many values".into());
                        }
                        // Room for all values would take memory before the reply has its place.
                        arrays.push((Vec::with_capacity(length.min(1024)), length));
                        continue;
                    }
                },
                _ => return Err("FalkorDB returned an unsupported RESP value".into()),
            };
            // A value can complete the array that it is in, and that array the next one.
            loop {
                let Some((values, length)) = arrays.last_mut() else {
                    return Ok(RespReply::Value(value));
                };
                values.push(value);
                if values.len() < *length {
                    break;
                }
                value = RedisValue::Array(std::mem::take(values));
                arrays.pop();
            }
        }
    }

    /// The length of a bulk string or array, or nothing for the null value.
    fn length(&self, length: &[u8], kind: &str) -> Result<Option<usize>, String> {
        match integer(length) {
            Some(-1) => Ok(None),
            length => length
                .and_then(|length| usize::try_from(length).ok())
                .map(Some)
                .ok_or_else(|| format!("FalkorDB returned an invalid RESP {kind} length")),
        }
    }

    async fn bulk(&mut self, length: usize) -> Result<Vec<u8>, String> {
        if length
            .checked_add(2)
            .is_none_or(|needed| needed > self.remaining)
        {
            return Err(WIRE_LIMIT.into());
        }
        if length >= BYTES_BETWEEN_YIELDS {
            self.admit().await;
        }
        let mut bytes = vec![0; length];
        let mut end = [0; 2];
        for part in bytes.chunks_mut(BYTES_BETWEEN_YIELDS).chain([&mut end[..]]) {
            self.reader.read_exact(part).await.map_err(unreadable)?;
            self.consumed(part.len()).await;
        }
        if end != *b"\r\n" {
            return Err("FalkorDB returned an invalid RESP bulk terminator".into());
        }
        Ok(bytes)
    }

    async fn read_line(&mut self) -> Result<(), String> {
        self.line.clear();
        loop {
            if self.remaining == 0 {
                return Err(WIRE_LIMIT.into());
            }
            let buffer = self.reader.fill_buf().await.map_err(unreadable)?;
            if buffer.is_empty() {
                return Err(unreadable(io::ErrorKind::UnexpectedEof.into()));
            }
            let buffer = &buffer[..buffer.len().min(self.remaining)];
            let end = buffer.iter().position(|byte| *byte == b'\n');
            let length = end.map_or(buffer.len(), |end| end + 1);
            self.line.extend_from_slice(&buffer[..length]);
            self.reader.consume(length);
            self.consumed(length).await;
            if end.is_some() {
                break;
            }
        }
        self.line.pop();
        if self.line.pop() != Some(b'\r') || self.line.contains(&b'\r') {
            return Err("FalkorDB returned an invalid RESP line".into());
        }
        Ok(())
    }

    /// Counts bytes that were read, and lets other tasks run from time to time.
    async fn consumed(&mut self, bytes: usize) {
        self.remaining -= bytes;
        self.unyielded += bytes;
        if self.unyielded >= BYTES_BETWEEN_YIELDS {
            self.unyielded = 0;
            tokio::task::yield_now().await;
            self.admit().await;
        }
    }

    /// Waits for a place among the large replies.
    async fn admit(&mut self) {
        if self.large.is_none() {
            let permit = LARGE_REPLIES.acquire().await;
            self.large = Some(permit.expect("the semaphore is never closed"));
        }
    }
}

fn integer(text: &[u8]) -> Option<i64> {
    std::str::from_utf8(text).ok()?.parse().ok()
}

fn unreadable(error: io::Error) -> String {
    format!("Could not read FalkorDB response: {error}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::future::Future;
    use std::io::Cursor;

    #[tokio::test]
    async fn bounds_resp_bytes_before_allocating_bulk_payloads() {
        let reply = b"$2\r\nok\r\n";
        assert_eq!(
            RespDecoder::new(&mut Cursor::new(reply), reply.len())
                .decode()
                .await
                .unwrap(),
            RespReply::Value(RedisValue::BulkString(b"ok".to_vec()))
        );
        assert!(RespDecoder::new(&mut Cursor::new(reply), reply.len() - 1)
            .decode()
            .await
            .unwrap_err()
            .contains("wire limit"));
        assert!(RespDecoder::new(&mut Cursor::new(b"$1000000000\r\n"), 16)
            .decode()
            .await
            .unwrap_err()
            .contains("wire limit"));
        let multiple_values = b"*2\r\n$4\r\n1234\r\n$4\r\n5678\r\n";
        assert!(RespDecoder::new(&mut Cursor::new(multiple_values), 18)
            .decode()
            .await
            .unwrap_err()
            .contains("wire limit"));
    }

    #[tokio::test]
    async fn bounds_resp_collection_count_and_nesting() {
        assert!(RespDecoder::new(&mut Cursor::new(b"*1000000\r\n"), 128)
            .decode()
            .await
            .unwrap_err()
            .contains("too many values"));
        let nested = format!("{}:1\r\n", "*1\r\n".repeat(MAX_RESP_DEPTH + 2));
        assert!(
            RespDecoder::new(&mut Cursor::new(nested.into_bytes()), 1024)
                .decode()
                .await
                .unwrap_err()
                .contains("nesting")
        );
    }

    async fn decoded(reply: &[u8], capacity: usize, max_bytes: usize) -> Result<RespReply, String> {
        let mut reader = tokio::io::BufReader::with_capacity(capacity, reply);
        RespDecoder::new(&mut reader, max_bytes).decode().await
    }

    #[tokio::test]
    async fn reads_every_type_from_buffers_of_any_size() {
        use RedisValue::{Array, BulkString, Int, Nil, Okay, SimpleString};
        let reply = b"*9\r\n:-12\r\n$3\r\na\r\n\r\n$0\r\n\r\n$-1\r\n*-1\r\n*0\r\n+OK\r\n+yes\r\n*2\r\n*1\r\n:1\r\n:2\r\n";
        // The 3-byte payload is "a\r\n", which must not end it early.
        let expected = Array(vec![
            Int(-12),
            BulkString(b"a\r\n".to_vec()),
            BulkString(vec![]),
            Nil,
            Nil,
            Array(vec![]),
            Okay,
            SimpleString("yes".into()),
            Array(vec![Array(vec![Int(1)]), Int(2)]),
        ]);
        for capacity in 1..=reply.len() {
            assert_eq!(
                decoded(reply, capacity, reply.len()).await,
                Ok(RespReply::Value(expected.clone())),
                "{capacity}"
            );
            assert!(decoded(reply, capacity, reply.len() - 1).await.is_err());
            for end in 0..reply.len() {
                assert!(
                    decoded(&reply[..end], capacity, 1024).await.is_err(),
                    "{end}"
                );
            }
        }
        for capacity in [1, 64] {
            assert_eq!(
                decoded(b"-ERR no\r\n", capacity, 64).await,
                Ok(RespReply::Rejected("ERR no".into()))
            );
            for invalid in [
                &b"*1\r\n-ERR no\r\n"[..],
                b"\r\n",
                b"?1\r\n",
                b":1\rx\n",
                b":x\r\n",
                b"$x\r\n",
                b"$-2\r\n",
                b"*-2\r\n",
                b"$1\r\nabc\r\n",
            ] {
                assert!(decoded(invalid, capacity, 64).await.is_err(), "{invalid:?}");
            }
        }
    }

    #[tokio::test]
    async fn bounds_the_large_replies_in_memory() {
        let length = 100_000;
        let part = format!("*{length}\r\n{}", ":1\r\n".repeat(length - 1));
        // Three replies that lack their last value.
        let mut replies = Vec::new();
        for _ in 0..3 {
            let (mut server, client) = tokio::io::duplex(1024);
            let part = part.clone();
            let server = tokio::spawn(async move {
                server.write_all(part.as_bytes()).await.unwrap();
                server
            });
            let reply = tokio::spawn(async move {
                let mut reader = tokio::io::BufReader::new(client);
                let mut decoder = RespDecoder::new(&mut reader, MAX_RESPONSE_BYTES);
                decoder.decode().await.map(|_| decoder.large)
            });
            replies.push((server, reply));
        }
        let waiting = || {
            replies
                .iter()
                .filter(|(server, _)| !server.is_finished())
                .count()
        };
        // Another test can hold a place for a moment.
        for _ in 0..1000 {
            if waiting() == 1 {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        assert_eq!(waiting(), 1, "a third reply must not be read yet");
        assert_eq!(
            decoded(b":1\r\n", 64, 64).await,
            Ok(RespReply::Value(RedisValue::Int(1)))
        );
        // Ending the first ones, in any order, lets the other continue.
        replies.sort_by_key(|(server, _)| !server.is_finished());
        for (server, reply) in replies {
            server.await.unwrap().write_all(b":1\r\n").await.unwrap();
            assert!(reply.await.unwrap().unwrap().is_some());
        }
    }

    #[tokio::test]
    async fn lets_other_tasks_run_while_a_large_reply_is_read() {
        let count = 200_000;
        let text = "x".repeat(2_000_000);
        for reply in [
            format!("*{count}\r\n{}", ":1234567\r\n".repeat(count)),
            format!("${}\r\n{text}\r\n", text.len()),
            format!("+{text}\r\n"),
            format!("*1\r\n${}\r\n{text}\r\n", text.len()),
        ] {
            // All 2 MB are available at once, so only the decoder itself can pause.
            let mut reader = tokio::io::BufReader::new(reply.as_bytes());
            let mut decoder = RespDecoder::new(&mut reader, MAX_RESPONSE_BYTES);
            let mut polls = 0;
            {
                let mut decode = std::pin::pin!(decoder.decode());
                let value = std::future::poll_fn(|context| {
                    polls += 1;
                    decode.as_mut().poll(context)
                })
                .await;
                assert!(matches!(value, Ok(RespReply::Value(_))));
            }
            assert!(polls >= 10, "{polls}: {}", &reply[..20]);
            assert!(decoder.large.is_some(), "{}", &reply[..20]);
        }
    }
}
