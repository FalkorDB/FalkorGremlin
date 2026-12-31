//! The RESP protocol of Valkey, with limits on the size of replies.

use redis::Value as RedisValue;
use std::io;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

pub const MAX_RESPONSE_BYTES: usize = 16 * 1024 * 1024;
const MAX_RESPONSE_VALUES: usize = 2_500_000;
const MAX_RESP_DEPTH: usize = 64;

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
}

#[derive(Debug, PartialEq)]
pub enum RespReply {
    Value(RedisValue),
    Rejected(String),
}

impl<'a, R> RespDecoder<'a, R>
where
    R: AsyncRead + Unpin,
{
    pub fn new(reader: &'a mut R, max_bytes: usize) -> Self {
        Self {
            reader,
            remaining: max_bytes,
            values_remaining: MAX_RESPONSE_VALUES,
        }
    }

    pub async fn decode(&mut self) -> Result<RespReply, String> {
        let prefix = self.byte().await?;
        if prefix == b'-' {
            let line = self.line().await?;
            return Ok(RespReply::Rejected(
                String::from_utf8_lossy(&line).into_owned(),
            ));
        }
        self.value(prefix, 0).await.map(RespReply::Value)
    }

    async fn value(&mut self, prefix: u8, depth: usize) -> Result<RedisValue, String> {
        if depth > MAX_RESP_DEPTH {
            return Err("FalkorDB response nesting exceeds the limit".into());
        }
        if self.values_remaining == 0 {
            return Err("FalkorDB response contains too many values".into());
        }
        self.values_remaining -= 1;
        match prefix {
            b'+' => {
                let line = self.line().await?;
                let value = String::from_utf8(line)
                    .map_err(|_| "FalkorDB returned an invalid RESP string")?;
                if value == "OK" {
                    Ok(RedisValue::Okay)
                } else {
                    Ok(RedisValue::SimpleString(value))
                }
            }
            b'-' => {
                let line = self.line().await?;
                Err(format!(
                    "Valkey command failed: {}",
                    String::from_utf8_lossy(&line)
                ))
            }
            b':' => {
                let line = self.line().await?;
                let value = std::str::from_utf8(&line)
                    .map_err(|_| "FalkorDB returned an invalid RESP integer")?
                    .parse::<i64>()
                    .map_err(|_| "FalkorDB returned an invalid RESP integer")?;
                Ok(RedisValue::Int(value))
            }
            b'$' => {
                let length = self.length().await?;
                if length == -1 {
                    return Ok(RedisValue::Nil);
                }
                let length = usize::try_from(length)
                    .map_err(|_| "FalkorDB returned an invalid RESP bulk length")?;
                if length
                    .checked_add(2)
                    .is_none_or(|needed| needed > self.remaining)
                {
                    return Err("FalkorDB response exceeds the 16 MiB wire limit".into());
                }
                let mut bytes = vec![0; length];
                self.reader
                    .read_exact(&mut bytes)
                    .await
                    .map_err(|error| format!("Could not read FalkorDB response: {error}"))?;
                self.remaining -= length;
                if self.byte().await? != b'\r' || self.byte().await? != b'\n' {
                    return Err("FalkorDB returned an invalid RESP bulk terminator".into());
                }
                Ok(RedisValue::BulkString(bytes))
            }
            b'*' => {
                let length = self.length().await?;
                if length == -1 {
                    return Ok(RedisValue::Nil);
                }
                let length = usize::try_from(length)
                    .map_err(|_| "FalkorDB returned an invalid RESP array length")?;
                if length > self.values_remaining || length > self.remaining / 3 {
                    return Err("FalkorDB response contains too many values".into());
                }
                let mut values = Vec::with_capacity(length);
                for _ in 0..length {
                    let prefix = self.byte().await?;
                    values.push(Box::pin(self.value(prefix, depth + 1)).await?);
                }
                Ok(RedisValue::Array(values))
            }
            _ => Err("FalkorDB returned an unsupported RESP value".into()),
        }
    }

    async fn length(&mut self) -> Result<i64, String> {
        let line = self.line().await?;
        std::str::from_utf8(&line)
            .map_err(|_| "FalkorDB returned an invalid RESP length")?
            .parse::<i64>()
            .map_err(|_| "FalkorDB returned an invalid RESP length".into())
    }

    async fn line(&mut self) -> Result<Vec<u8>, String> {
        let mut line = Vec::new();
        loop {
            let byte = self.byte().await?;
            if byte == b'\r' {
                if self.byte().await? != b'\n' {
                    return Err("FalkorDB returned an invalid RESP line".into());
                }
                return Ok(line);
            }
            line.push(byte);
        }
    }

    async fn byte(&mut self) -> Result<u8, String> {
        if self.remaining == 0 {
            return Err("FalkorDB response exceeds the 16 MiB wire limit".into());
        }
        let byte = self
            .reader
            .read_u8()
            .await
            .map_err(|error| format!("Could not read FalkorDB response: {error}"))?;
        self.remaining -= 1;
        Ok(byte)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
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
}
