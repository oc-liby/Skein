//! Length-prefixed binary framing for local IPC.
//!
//! Header layout (16 bytes, network byte order):
//! `magic[4]="VELA" | version u16 | kind u8 | flags u8 | correlation_id u32 | payload_len u32`

use serde::{Serialize, de::DeserializeOwned};
use skein_types::{ErrorCode, SkeinError, SkeinResult, version::MAX_IPC_FRAME_BYTES};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

// The IPC framing magic is part of wire protocol v1 and stays stable across the rename.
pub const FRAME_MAGIC: [u8; 4] = *b"VELA";
pub const FRAME_HEADER_LEN: usize = 16;
const SUPPORTED_FRAME_VERSION: u16 = 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum FrameKind {
    Challenge = 0x01,
    ClientHello = 0x02,
    ServerHello = 0x03,
    Request = 0x10,
    Response = 0x11,
    Event = 0x20,
    Ping = 0x30,
    Pong = 0x31,
    Goodbye = 0x7F,
}

impl FrameKind {
    pub fn from_u8(value: u8) -> Option<Self> {
        match value {
            0x01 => Some(Self::Challenge),
            0x02 => Some(Self::ClientHello),
            0x03 => Some(Self::ServerHello),
            0x10 => Some(Self::Request),
            0x11 => Some(Self::Response),
            0x20 => Some(Self::Event),
            0x30 => Some(Self::Ping),
            0x31 => Some(Self::Pong),
            0x7F => Some(Self::Goodbye),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Frame {
    pub version: u16,
    pub kind: FrameKind,
    pub flags: u8,
    pub correlation_id: u32,
    pub payload: Vec<u8>,
}

impl Frame {
    pub fn new(
        version: u16,
        kind: FrameKind,
        correlation_id: u32,
        payload: impl Into<Vec<u8>>,
    ) -> Self {
        Self {
            version,
            kind,
            flags: 0,
            correlation_id,
            payload: payload.into(),
        }
    }

    pub fn encode_json<T: Serialize>(
        version: u16,
        kind: FrameKind,
        correlation_id: u32,
        value: &T,
    ) -> SkeinResult<Self> {
        let payload = serde_json::to_vec(value).map_err(|error| {
            SkeinError::internal(format!("failed to encode IPC frame payload: {error}"))
        })?;
        Ok(Self::new(version, kind, correlation_id, payload))
    }

    pub fn decode_json<T: DeserializeOwned>(&self) -> SkeinResult<T> {
        serde_json::from_slice(&self.payload).map_err(|error| {
            SkeinError::invalid_request(format!("invalid JSON in IPC frame payload: {error}"))
        })
    }

    pub fn to_bytes(&self) -> SkeinResult<Vec<u8>> {
        if self.payload.len() > MAX_IPC_FRAME_BYTES {
            return Err(SkeinError::invalid_request(format!(
                "IPC frame payload exceeds {MAX_IPC_FRAME_BYTES} bytes"
            )));
        }
        let payload_len = u32::try_from(self.payload.len()).map_err(|_| {
            SkeinError::invalid_request("IPC frame payload length does not fit in u32")
        })?;
        let mut output = Vec::with_capacity(FRAME_HEADER_LEN + self.payload.len());
        output.extend_from_slice(&FRAME_MAGIC);
        output.extend_from_slice(&self.version.to_be_bytes());
        output.push(self.kind as u8);
        output.push(self.flags);
        output.extend_from_slice(&self.correlation_id.to_be_bytes());
        output.extend_from_slice(&payload_len.to_be_bytes());
        output.extend_from_slice(&self.payload);
        Ok(output)
    }

    pub fn decode(bytes: &[u8]) -> SkeinResult<Self> {
        if bytes.len() < FRAME_HEADER_LEN {
            return Err(SkeinError::invalid_request(
                "IPC frame is shorter than the fixed header",
            ));
        }
        let header = &bytes[..FRAME_HEADER_LEN];
        if header[..4] != FRAME_MAGIC {
            return Err(SkeinError::new(
                ErrorCode::ProtocolUnsupported,
                "invalid IPC frame magic",
            ));
        }
        let version = u16::from_be_bytes([header[4], header[5]]);
        if version != SUPPORTED_FRAME_VERSION {
            return Err(SkeinError::new(
                ErrorCode::ProtocolUnsupported,
                format!("unsupported IPC frame version {version}"),
            )
            .with_details(serde_json::json!({
                "supported_frame_versions": [SUPPORTED_FRAME_VERSION]
            })));
        }
        let kind = FrameKind::from_u8(header[6]).ok_or_else(|| {
            SkeinError::new(
                ErrorCode::ProtocolUnsupported,
                format!("unknown IPC frame kind 0x{:02x}", header[6]),
            )
        })?;
        let flags = header[7];
        if flags != 0 {
            return Err(SkeinError::new(
                ErrorCode::ProtocolUnsupported,
                format!("unsupported IPC frame flags 0x{flags:02x}"),
            ));
        }
        let correlation_id = u32::from_be_bytes([header[8], header[9], header[10], header[11]]);
        let payload_len =
            u32::from_be_bytes([header[12], header[13], header[14], header[15]]) as usize;
        if payload_len > MAX_IPC_FRAME_BYTES {
            return Err(SkeinError::invalid_request(format!(
                "IPC frame payload exceeds {MAX_IPC_FRAME_BYTES} bytes"
            )));
        }
        if bytes.len() != FRAME_HEADER_LEN + payload_len {
            return Err(SkeinError::invalid_request(
                "IPC frame length does not match its header",
            ));
        }
        Ok(Self {
            version,
            kind,
            flags,
            correlation_id,
            payload: bytes[FRAME_HEADER_LEN..].to_vec(),
        })
    }
}

pub async fn write_frame<W>(writer: &mut W, frame: &Frame) -> SkeinResult<()>
where
    W: AsyncWrite + Unpin,
{
    let bytes = frame.to_bytes()?;
    writer.write_all(&bytes).await.map_err(|error| {
        SkeinError::unavailable(format!("failed to write IPC frame: {error}")).with_retryable(true)
    })?;
    writer.flush().await.map_err(|error| {
        SkeinError::unavailable(format!("failed to flush IPC frame: {error}")).with_retryable(true)
    })
}

pub async fn read_frame<R>(reader: &mut R) -> SkeinResult<Option<Frame>>
where
    R: AsyncRead + Unpin,
{
    let mut header = [0_u8; FRAME_HEADER_LEN];
    let first = reader.read(&mut header[..1]).await.map_err(|error| {
        SkeinError::unavailable(format!("failed to read IPC frame: {error}")).with_retryable(true)
    })?;
    if first == 0 {
        return Ok(None);
    }
    reader
        .read_exact(&mut header[1..])
        .await
        .map_err(|error| match error.kind() {
            std::io::ErrorKind::UnexpectedEof => {
                SkeinError::unavailable("IPC peer closed while reading frame header")
            }
            _ => SkeinError::unavailable(format!("failed to read IPC frame header: {error}")),
        })?;
    let bytes = Frame::decode_header(&header)?;
    let payload_len = bytes.payload_len;
    let mut payload = vec![0_u8; payload_len];
    if payload_len > 0 {
        reader
            .read_exact(&mut payload)
            .await
            .map_err(|error| match error.kind() {
                std::io::ErrorKind::UnexpectedEof => {
                    SkeinError::unavailable("IPC peer closed while reading frame payload")
                }
                _ => SkeinError::unavailable(format!("failed to read IPC frame payload: {error}")),
            })?;
    }
    Ok(Some(Frame {
        version: bytes.version,
        kind: bytes.kind,
        flags: bytes.flags,
        correlation_id: bytes.correlation_id,
        payload,
    }))
}

struct DecodedHeader {
    version: u16,
    kind: FrameKind,
    flags: u8,
    correlation_id: u32,
    payload_len: usize,
}

impl Frame {
    fn decode_header(header: &[u8; FRAME_HEADER_LEN]) -> SkeinResult<DecodedHeader> {
        if header[..4] != FRAME_MAGIC {
            return Err(SkeinError::new(
                ErrorCode::ProtocolUnsupported,
                "invalid IPC frame magic",
            ));
        }
        let version = u16::from_be_bytes([header[4], header[5]]);
        if version != SUPPORTED_FRAME_VERSION {
            return Err(SkeinError::new(
                ErrorCode::ProtocolUnsupported,
                format!("unsupported IPC frame version {version}"),
            )
            .with_details(serde_json::json!({
                "supported_frame_versions": [SUPPORTED_FRAME_VERSION]
            })));
        }
        let kind = FrameKind::from_u8(header[6]).ok_or_else(|| {
            SkeinError::new(
                ErrorCode::ProtocolUnsupported,
                format!("unknown IPC frame kind 0x{:02x}", header[6]),
            )
        })?;
        let flags = header[7];
        if flags != 0 {
            return Err(SkeinError::new(
                ErrorCode::ProtocolUnsupported,
                format!("unsupported IPC frame flags 0x{flags:02x}"),
            ));
        }
        let correlation_id = u32::from_be_bytes([header[8], header[9], header[10], header[11]]);
        let payload_len =
            u32::from_be_bytes([header[12], header[13], header[14], header[15]]) as usize;
        if payload_len > MAX_IPC_FRAME_BYTES {
            return Err(SkeinError::invalid_request(format!(
                "IPC frame payload exceeds {MAX_IPC_FRAME_BYTES} bytes"
            )));
        }
        Ok(DecodedHeader {
            version,
            kind,
            flags,
            correlation_id,
            payload_len,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use tokio::io::duplex;

    #[test]
    fn header_layout_is_stable() {
        let frame = Frame::new(
            1,
            FrameKind::Request,
            0x0102_0304,
            b"{\"ok\":true}".to_vec(),
        );
        let bytes = frame.to_bytes().unwrap();
        assert_eq!(&bytes[0..4], b"VELA");
        assert_eq!(&bytes[4..6], &[0, 1]);
        assert_eq!(bytes[6], 0x10);
        assert_eq!(bytes[7], 0);
        assert_eq!(&bytes[8..12], &[1, 2, 3, 4]);
        assert_eq!(&bytes[12..16], &[0, 0, 0, 11]);
        assert_eq!(Frame::decode(&bytes).unwrap(), frame);
    }

    #[test]
    fn malformed_frames_are_rejected() {
        let mut bytes = Frame::new(1, FrameKind::Ping, 7, b"{}".to_vec())
            .to_bytes()
            .unwrap();
        bytes[0] = b'X';
        assert_eq!(
            Frame::decode(&bytes).unwrap_err().code,
            ErrorCode::ProtocolUnsupported
        );
        let mut bytes = Frame::new(1, FrameKind::Ping, 7, b"{}".to_vec())
            .to_bytes()
            .unwrap();
        bytes[4..6].copy_from_slice(&2_u16.to_be_bytes());
        assert_eq!(
            Frame::decode(&bytes).unwrap_err().code,
            ErrorCode::ProtocolUnsupported
        );
    }

    #[tokio::test]
    async fn async_round_trip_over_duplex() {
        let (mut client, mut server) = duplex(4096);
        let payload = json!({"hello": "世界"});
        let frame = Frame::encode_json(1, FrameKind::Request, 42, &payload).unwrap();
        let writer = tokio::spawn(async move {
            write_frame(&mut client, &frame).await.unwrap();
        });
        let received = read_frame(&mut server).await.unwrap().unwrap();
        writer.await.unwrap();
        assert_eq!(received.correlation_id, 42);
        assert_eq!(
            received.decode_json::<serde_json::Value>().unwrap(),
            payload
        );
    }

    #[tokio::test]
    async fn eof_returns_none() {
        let (client, mut server) = duplex(64);
        drop(client);
        assert!(read_frame(&mut server).await.unwrap().is_none());
    }
}
