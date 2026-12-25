use serde::de::{
    SeqAccess, Visitor,
    value::{MapDeserializer, SeqAccessDeserializer},
};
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

/// One frame read off an aligned stream by [`read_frame`].
#[derive(Debug)]
pub enum Frame<T> {
    /// The payload decoded.
    Message(T),
    /// The payload was read in full but did not decode. The stream is still
    /// aligned on the next length prefix, so the reader may carry on.
    Undecodable(Undecodable),
}

/// A complete frame whose payload did not decode as the message being read.
#[derive(Debug)]
pub struct Undecodable {
    /// Why the payload did not decode.
    pub source: rmp_serde::decode::Error,
    /// The payload's `type` tag, when it names no variant of the message enum
    /// being read: a message from a newer peer that this build has no name
    /// for. `None` when the tag is one this build knows and the body is what
    /// failed, and when the payload carries no tag at all.
    ///
    /// The distinction is what a reader that pairs replies with requests needs:
    /// a message it has no name for cannot be an answer it is waiting on, while
    /// dropping a known one with a bad body could lose exactly such an answer.
    pub unknown_type: Option<String>,
}

/// Read one length-prefixed msgpack frame, separating the failures that leave
/// the stream aligned from the ones that do not.
///
/// This is the one place the framing layer says which read failures a
/// long-lived reader may survive. A payload that was consumed whole and did not
/// decode comes back as `Ok(Frame::Undecodable)`: the next read starts at the
/// next frame. Everything returned as `Err` is unrecoverable, because the
/// declared frame may be only partly consumed and the next boundary is unknown.
/// What to do with an undecodable frame stays the caller's policy.
///
/// # Errors
///
/// Returns `ScribeError::Io` on read failure, or `ScribeError::ProtocolError`
/// if the declared length exceeds [`MAX_MESSAGE_SIZE`].
pub async fn read_frame<T, R>(reader: &mut R) -> Result<Frame<T>, ScribeError>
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

    Ok(match rmp_serde::from_slice(&buf) {
        Ok(message) => Frame::Message(message),
        Err(source) => {
            Frame::Undecodable(Undecodable { unknown_type: unknown_type_tag::<T>(&buf), source })
        }
    })
}

/// Read a single length-prefixed msgpack frame from an async reader.
///
/// For one-shot callers that treat every failure alike. A long-lived reader
/// that has to tell a skippable frame from a broken stream uses [`read_frame`].
///
/// # Errors
///
/// Returns `ScribeError::Io` on read failure, `ScribeError::Deserialization`
/// on decode failure, or `ScribeError::ProtocolError` if the message
/// exceeds the size limit.
pub async fn read_message<T, R>(reader: &mut R) -> Result<T, ScribeError>
where
    T: for<'de> Deserialize<'de>,
    R: AsyncReadExt + Unpin,
{
    match read_frame(reader).await? {
        Frame::Message(message) => Ok(message),
        Frame::Undecodable(frame) => Err(frame.source.into()),
    }
}

/// The payload's `type` tag, if `T` is a tagged message enum with no variant
/// of that name.
///
/// The tag is tested against `T`'s own derived decoder rather than a list kept
/// beside it: `T` is handed a message holding only the tag, and serde reports
/// an unknown variant through its own typed hook. A known tag fails differently
/// (its fields are missing) or not at all, so nothing here depends on the
/// wording of an error or on a table that could drift from the enum.
fn unknown_type_tag<T>(payload: &[u8]) -> Option<String>
where
    T: for<'de> Deserialize<'de>,
{
    #[derive(Deserialize)]
    struct Tagged {
        #[serde(rename = "type")]
        tag: String,
    }

    let tag = rmp_serde::from_slice::<Tagged>(payload).ok()?.tag;
    let only_the_tag = MapDeserializer::<_, TagProbe>::new(std::iter::once(("type", tag.as_str())));
    matches!(T::deserialize(only_the_tag), Err(TagProbe::UnknownVariant)).then_some(tag)
}

/// The outcome of offering a bare `type` tag to a message enum's decoder.
#[derive(Debug)]
enum TagProbe {
    /// The enum has no variant under that tag.
    UnknownVariant,
    /// Any other failure, such as a known variant's missing fields.
    Other,
}

impl std::fmt::Display for TagProbe {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(match self {
            Self::UnknownVariant => "unknown message type",
            Self::Other => "message did not decode",
        })
    }
}

impl std::error::Error for TagProbe {}

impl serde::de::Error for TagProbe {
    fn custom<M: std::fmt::Display>(_message: M) -> Self {
        Self::Other
    }

    fn unknown_variant(_variant: &str, _expected: &'static [&'static str]) -> Self {
        Self::UnknownVariant
    }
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

    /// Messages a newer peer could send: one type this build has no name for,
    /// and one it knows whose body it cannot read.
    #[derive(Serialize)]
    #[serde(tag = "type")]
    enum NewerPeer {
        FromTheFuture { detail: String },
        SessionCreated { session_id: u8 },
    }

    async fn frames(messages: &[&NewerPeer]) -> Vec<u8> {
        let mut bytes = Vec::new();
        for message in messages {
            write_message(&mut bytes, message).await.unwrap();
        }
        write_message(&mut bytes, &ServerMessage::QuitRequested).await.unwrap();
        bytes
    }

    fn undecodable<T: std::fmt::Debug>(frame: Frame<T>) -> Undecodable {
        match frame {
            Frame::Undecodable(frame) => frame,
            Frame::Message(message) => panic!("expected an undecodable frame, got {message:?}"),
        }
    }

    // @lat: [[protocol#Transport#Frame Format#Undecodable frames keep the stream aligned]]
    #[tokio::test]
    async fn read_frame_reports_an_undecodable_frame_and_stays_aligned() {
        let future = NewerPeer::FromTheFuture { detail: "x".repeat(300) };
        let bad_body = NewerPeer::SessionCreated { session_id: 7 };
        let bytes = frames(&[&future, &bad_body]).await;
        let mut stream = bytes.as_slice();

        // A type this build has no name for is reported with its tag.
        let unknown = undecodable(read_frame::<ServerMessage, _>(&mut stream).await.unwrap());
        assert_eq!(unknown.unknown_type.as_deref(), Some("FromTheFuture"));
        // A type it knows, with a body it cannot read, is not.
        let known = undecodable(read_frame::<ServerMessage, _>(&mut stream).await.unwrap());
        assert_eq!(known.unknown_type, None, "{}", known.source);
        // Both payloads were consumed whole: the next frame decodes.
        assert!(matches!(
            read_frame::<ServerMessage, _>(&mut stream).await.unwrap(),
            Frame::Message(ServerMessage::QuitRequested)
        ));
        assert!(stream.is_empty());
    }

    // @lat: [[protocol#Transport#Frame Format#Undecodable frames keep the stream aligned]]
    #[tokio::test]
    async fn read_message_still_fails_on_a_frame_it_cannot_decode() {
        let future = NewerPeer::FromTheFuture { detail: String::new() };
        let bytes = frames(&[&future]).await;
        let mut stream = bytes.as_slice();
        assert!(matches!(
            read_message::<ServerMessage, _>(&mut stream).await,
            Err(ScribeError::Deserialization { .. })
        ));
        assert!(matches!(
            read_message::<ServerMessage, _>(&mut stream).await,
            Ok(ServerMessage::QuitRequested)
        ));
    }

    // @lat: [[protocol#Transport#Frame Format#Undecodable frames keep the stream aligned]]
    #[tokio::test]
    async fn only_a_tagged_message_of_an_unknown_type_is_reported_as_one() {
        async fn unknown_type<P: Serialize>(payload: &P) -> Option<String> {
            let mut bytes = Vec::new();
            write_message(&mut bytes, payload).await.unwrap();
            let frame = read_frame::<ServerMessage, _>(&mut bytes.as_slice()).await.unwrap();
            undecodable(frame).unknown_type
        }
        #[derive(Serialize)]
        struct Untagged {
            session_id: u8,
        }
        #[derive(Serialize)]
        struct NumericTag {
            r#type: u8,
        }

        assert_eq!(unknown_type(&Untagged { session_id: 1 }).await, None);
        assert_eq!(unknown_type(&NumericTag { r#type: 1 }).await, None);
        assert_eq!(unknown_type(&7_u8).await, None);
        assert_eq!(unknown_type(&"FromTheFuture").await, None);
        // The tag is matched as the enum itself would match it: exactly.
        assert_eq!(
            unknown_type(&std::collections::BTreeMap::from([("type", "sessioncreated")])).await,
            Some("sessioncreated".to_owned())
        );
    }

    // @lat: [[protocol#Transport#Frame Format#Undecodable frames keep the stream aligned]]
    #[tokio::test]
    async fn a_cut_or_oversized_frame_is_an_error_not_an_undecodable_frame() {
        let mut bytes = Vec::new();
        write_message(&mut bytes, &ServerMessage::QuitRequested).await.unwrap();
        let cut = &bytes[..bytes.len() - 1];
        assert!(matches!(
            read_frame::<ServerMessage, _>(&mut &*cut).await,
            Err(ScribeError::Io { .. })
        ));
        let oversized = (MAX_MESSAGE_SIZE + 1).to_be_bytes();
        assert!(matches!(
            read_frame::<ServerMessage, _>(&mut oversized.as_slice()).await,
            Err(ScribeError::ProtocolError { .. })
        ));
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
