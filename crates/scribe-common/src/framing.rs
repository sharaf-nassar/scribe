use serde::de::{SeqAccess, Visitor, value::SeqAccessDeserializer};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use crate::error::ScribeError;
use crate::ids::SessionId;
use crate::protocol::ServerMessage;
use crate::screen::CursorStyle;
use crate::screen_replay::SessionReplay;

/// Maximum size of a single length-prefixed protocol frame, in bytes.
///
/// 64 MiB accommodates compressed reattach payloads while limiting per-client
/// allocation. Exposed publicly so synchronous callers can enforce the same
/// upper bound.
pub const MAX_MESSAGE_SIZE: u32 = 64 * 1024 * 1024;

/// Read a single length-prefixed msgpack frame from an async reader.
///
/// # Errors
///
/// Returns `ScribeError::Io` on read failure, `ScribeError::Deserialization`
/// on decode failure, or `ScribeError::ProtocolError` if the message
/// exceeds the size limit.
///
/// A `Deserialization` error is recoverable at the framing layer: the length
/// prefix and its complete payload have already been consumed, so the next read
/// starts at the next frame. `Io` and oversized-frame errors are not recoverable
/// because the declared frame may remain only partly consumed.
pub async fn read_message<T, R>(reader: &mut R) -> Result<T, ScribeError>
where
    T: for<'de> Deserialize<'de>,
    R: AsyncReadExt + Unpin,
{
    let len = reader.read_u32().await.map_err(|e| ScribeError::Io { source: e })?;

    if len > MAX_MESSAGE_SIZE {
        return Err(ScribeError::ProtocolError {
            reason: format!("message size {len} exceeds limit {MAX_MESSAGE_SIZE}"),
        });
    }

    let mut buf = vec![0u8; len as usize];
    reader.read_exact(&mut buf).await.map_err(|e| ScribeError::Io { source: e })?;

    rmp_serde::from_slice(&buf).map_err(Into::into)
}

/// Write and flush a length-prefixed msgpack frame.
///
/// # Errors
///
/// Returns `ScribeError::Serialization` on encode failure or
/// `ScribeError::Io` on write failure.
pub async fn write_message<T, W>(writer: &mut W, msg: &T) -> Result<(), ScribeError>
where
    T: Serialize,
    W: AsyncWriteExt + Unpin,
{
    let payload = rmp_serde::to_vec_named(msg)?;

    if payload.len() > MAX_MESSAGE_SIZE as usize {
        return Err(ScribeError::ProtocolError {
            reason: format!(
                "outgoing message size {} exceeds limit {}",
                payload.len(),
                MAX_MESSAGE_SIZE
            ),
        });
    }

    let len: u32 = payload
        .len()
        .try_into()
        .map_err(|_| ScribeError::ProtocolError { reason: "message too large".to_owned() })?;

    let mut frame = Vec::with_capacity(4 + payload.len());
    frame.extend_from_slice(&len.to_be_bytes());
    frame.extend_from_slice(&payload);

    writer.write_all(&frame).await.map_err(|source| ScribeError::Io { source })?;
    // TLS can retain the last record after a short socket write, even as we wait for a reply.
    writer.flush().await.map_err(|source| ScribeError::Io { source })
}

/// Write a server frame, using `MessagePack` binary output only for an opted-in peer.
///
/// # Errors
/// Returns the same framing, serialization, and I/O errors as [`write_message`].
pub async fn write_server_message<W: AsyncWriteExt + Unpin>(
    writer: &mut W,
    msg: &ServerMessage,
    binary_output: bool,
) -> Result<(), ScribeError> {
    if binary_output {
        match msg {
            ServerMessage::PtyOutput { session_id, data } => {
                return write_message(writer, &BinaryOutput::PtyOutput { session_id, data }).await;
            }
            ServerMessage::SessionReplay { session_id, replay } => {
                return write_message(writer, &BinaryOutput::SessionReplay { session_id, replay })
                    .await;
            }
            _ => {}
        }
    }
    write_message(writer, msg).await
}

// These views change only the byte payloads. The ordinary serializers still
// serve old peers, JSON readers, and replay persistence.
#[derive(Serialize)]
#[serde(tag = "type")]
enum BinaryOutput<'a> {
    PtyOutput {
        session_id: &'a SessionId,
        #[serde(serialize_with = "serialize_output_bytes")]
        data: &'a [u8],
    },
    SessionReplay {
        session_id: &'a SessionId,
        #[serde(serialize_with = "BinarySessionReplay::serialize")]
        replay: &'a SessionReplay,
    },
}

#[derive(Serialize)]
#[serde(remote = "SessionReplay")]
struct BinarySessionReplay {
    cols: u16,
    rows: u16,
    scrollback_rows: u32,
    cursor_col: u16,
    cursor_row: u16,
    cursor_style: CursorStyle,
    cursor_visible: bool,
    alt_screen: bool,
    #[serde(serialize_with = "serialize_output_bytes")]
    replay_zstd: Vec<u8>,
}

fn serialize_output_bytes<S: Serializer>(data: &[u8], serializer: S) -> Result<S::Ok, S::Error> {
    serializer.serialize_bytes(data)
}

pub(crate) fn deserialize_output_bytes<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Vec<u8>, D::Error> {
    struct OutputBytes;

    impl<'de> Visitor<'de> for OutputBytes {
        type Value = Vec<u8>;

        fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            formatter.write_str("a byte array or a sequence of bytes")
        }

        fn visit_bytes<E: serde::de::Error>(self, bytes: &[u8]) -> Result<Self::Value, E> {
            Ok(bytes.to_vec())
        }

        fn visit_byte_buf<E: serde::de::Error>(self, bytes: Vec<u8>) -> Result<Self::Value, E> {
            Ok(bytes)
        }

        fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Self::Value, A::Error> {
            Vec::deserialize(SeqAccessDeserializer::new(seq))
        }
    }

    // The internally tagged ServerMessage buffers fields before Vec sees them,
    // so rmp-serde's direct binary-to-sequence fallback is unavailable here.
    deserializer.deserialize_any(OutputBytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Deserialize)]
    #[serde(tag = "type")]
    enum LegacyOutput {
        PtyOutput { data: Vec<u8> },
        SessionReplay { replay: LegacyReplay },
    }

    #[derive(Deserialize)]
    struct LegacyReplay {
        replay_zstd: Vec<u8>,
    }

    #[tokio::test]
    async fn write_server_message_gates_binary_pty_output_and_session_replay() {
        let session_id = SessionId::new();
        let bytes = [0, 127, 128, 255].repeat(1024);
        let messages = [
            ServerMessage::PtyOutput { session_id, data: bytes.clone() },
            ServerMessage::SessionReplay {
                session_id,
                replay: SessionReplay {
                    cols: 125,
                    rows: 21,
                    scrollback_rows: 600,
                    cursor_col: 89,
                    cursor_row: 12,
                    cursor_style: CursorStyle::Beam,
                    cursor_visible: true,
                    alt_screen: false,
                    replay_zstd: bytes.clone(),
                },
            },
        ];
        for message in messages {
            assert_binary_output_compatibility(&message, &bytes).await;
        }
    }

    async fn assert_binary_output_compatibility(message: &ServerMessage, bytes: &[u8]) {
        let mut original = Vec::new();
        write_message(&mut original, message).await.unwrap();
        for binary_output in [false, true] {
            let mut writer = tokio::io::BufWriter::with_capacity(8 * 1024, Vec::new());
            write_server_message(&mut writer, message, binary_output).await.unwrap();
            let frame = writer.into_inner();
            if binary_output {
                assert!(frame.len() < original.len());
                assert!(read_message::<LegacyOutput, _>(&mut frame.as_slice()).await.is_err());
            } else {
                assert_eq!(frame, original);
                let legacy = read_message::<LegacyOutput, _>(&mut frame.as_slice()).await.unwrap();
                let data = match legacy {
                    LegacyOutput::PtyOutput { data } => data,
                    LegacyOutput::SessionReplay { replay } => replay.replay_zstd,
                };
                assert_eq!(data, bytes);
            }
            let decoded = read_message::<ServerMessage, _>(&mut frame.as_slice()).await.unwrap();
            let mut decoded_as_original = Vec::new();
            write_message(&mut decoded_as_original, &decoded).await.unwrap();
            assert_eq!(decoded_as_original, original);
        }
    }
}
