//! Length-delimited `MessagePack` with caller-selected allocation limits.

use serde::{Serialize, de::DeserializeOwned};
use tokio::io::{AsyncRead, AsyncReadExt as _, AsyncWrite, AsyncWriteExt as _};

pub const REQUEST_LIMIT: u32 = 16 * 1024;
pub const RESPONSE_LIMIT: u32 = 8 * 1024 * 1024;

#[derive(Debug, thiserror::Error)]
pub enum WireError {
    #[error("connection I/O failed: {0}")]
    Io(#[from] std::io::Error),
    #[error("message exceeds its wire limit")]
    Limit,
    #[error("invalid session message: {0}")]
    Decode(#[from] rmp_serde::decode::Error),
    #[error("cannot encode session message: {0}")]
    Encode(#[from] rmp_serde::encode::Error),
}

pub async fn read<T: DeserializeOwned, R: AsyncRead + Unpin>(
    reader: &mut R,
    limit: u32,
) -> Result<T, WireError> {
    let length = reader.read_u32().await?;
    if length == 0 || length > limit {
        return Err(WireError::Limit);
    }
    let mut buffer = vec![0; usize::try_from(length).map_err(|_| WireError::Limit)?];
    reader.read_exact(&mut buffer).await?;
    Ok(rmp_serde::from_slice(&buffer)?)
}

pub async fn write<T: Serialize, W: AsyncWrite + Unpin>(
    writer: &mut W,
    message: &T,
    limit: u32,
) -> Result<(), WireError> {
    let payload = rmp_serde::to_vec_named(message)?;
    let length = u32::try_from(payload.len()).map_err(|_| WireError::Limit)?;
    if length > limit {
        return Err(WireError::Limit);
    }
    writer.write_u32(length).await?;
    writer.write_all(&payload).await?;
    writer.flush().await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn rejects_a_forged_length_without_waiting_for_payload() {
        let bytes = (REQUEST_LIMIT + 1).to_be_bytes();
        let mut reader = bytes.as_slice();
        let result = read::<String, _>(&mut reader, REQUEST_LIMIT).await;
        assert!(matches!(result, Err(WireError::Limit)));
    }
}
