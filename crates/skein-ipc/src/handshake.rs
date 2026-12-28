//! Mutual HMAC-SHA256 handshake and IPC protocol version negotiation.

use std::time::Duration;

use hmac::{Hmac, Mac};
use rand::RngCore;
use serde::{Deserialize, Serialize};
use sha2::Sha256;
use skein_types::{
    ErrorCode, SessionId, SkeinError, SkeinResult,
    version::{IPC_PROTOCOL_MAX, IPC_PROTOCOL_MIN},
};
use tokio::io::{AsyncRead, AsyncWrite};

use crate::frame::{Frame, FrameKind, read_frame, write_frame};

pub const AUTH_SCHEME: &str = "hmac-sha256-v1";
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(5);
const HANDSHAKE_FRAME_VERSION: u16 = 1;
const NONCE_BYTES: usize = 32;
// IPC proof domains are part of wire protocol v1 and remain stable across the rename.
const CLIENT_PROOF_DOMAIN: &[u8] = b"vela-ipc-v1/client\0";
const SERVER_PROOF_DOMAIN: &[u8] = b"vela-ipc-v1/server\0";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InstanceInfo {
    pub product: String,
    pub version: String,
    pub protocol_min: u16,
    pub protocol_max: u16,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ServerChallenge {
    pub protocol_min: u16,
    pub protocol_max: u16,
    pub server_nonce: String,
    pub auth_scheme: String,
    pub server: InstanceInfo,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ClientHello {
    pub protocol_min: u16,
    pub protocol_max: u16,
    pub client_nonce: String,
    pub client_name: String,
    pub proof: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ServerHello {
    pub protocol_version: u16,
    pub session_id: SessionId,
    pub server_nonce: String,
    pub proof: String,
    pub server_version: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClientHandshake {
    pub protocol_version: u16,
    pub session_id: SessionId,
    pub server_version: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerHandshake {
    pub protocol_version: u16,
    pub session_id: SessionId,
    pub client_name: String,
}

pub fn negotiate_version(
    client_min: u16,
    client_max: u16,
    server_min: u16,
    server_max: u16,
) -> Option<u16> {
    if client_min > client_max || server_min > server_max {
        return None;
    }
    let low = client_min.max(server_min);
    let high = client_max.min(server_max);
    if low <= high { Some(high) } else { None }
}

pub async fn server_handshake<S>(
    stream: &mut S,
    token: &[u8],
    server: InstanceInfo,
) -> SkeinResult<ServerHandshake>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let server_nonce = generate_nonce_hex();
    let challenge = ServerChallenge {
        protocol_min: IPC_PROTOCOL_MIN,
        protocol_max: IPC_PROTOCOL_MAX,
        server_nonce: server_nonce.clone(),
        auth_scheme: AUTH_SCHEME.to_owned(),
        server: server.clone(),
    };
    write_handshake_frame(
        stream,
        &Frame::encode_json(HANDSHAKE_FRAME_VERSION, FrameKind::Challenge, 0, &challenge)?,
    )
    .await?;

    let hello_frame = read_handshake_frame(stream).await?;
    if hello_frame.kind == FrameKind::Goodbye {
        return Err(decode_goodbye(&hello_frame));
    }
    if hello_frame.kind != FrameKind::ClientHello {
        return reject(
            stream,
            SkeinError::new(
                ErrorCode::ProtocolUnsupported,
                "expected ClientHello during IPC handshake",
            ),
        )
        .await;
    }
    let hello: ClientHello = match hello_frame.decode_json() {
        Ok(hello) => hello,
        Err(error) => return reject(stream, error).await,
    };
    if let Err(error) = validate_nonce_hex("client_nonce", &hello.client_nonce) {
        return reject(stream, error).await;
    }
    if hello.client_name.trim().is_empty() || hello.client_name.chars().count() > 128 {
        return reject(
            stream,
            SkeinError::invalid_request("client_name must be 1-128 characters"),
        )
        .await;
    }
    let protocol_version = match negotiate_version(
        hello.protocol_min,
        hello.protocol_max,
        IPC_PROTOCOL_MIN,
        IPC_PROTOCOL_MAX,
    ) {
        Some(version) => version,
        None => {
            return reject(
                stream,
                SkeinError::new(
                    ErrorCode::ProtocolUnsupported,
                    format!(
                        "no common IPC protocol version: client [{}..={}], server [{IPC_PROTOCOL_MIN}..={IPC_PROTOCOL_MAX}]",
                        hello.protocol_min, hello.protocol_max
                    ),
                )
                .with_details(serde_json::json!({
                    "client_min": hello.protocol_min,
                    "client_max": hello.protocol_max,
                    "server_min": IPC_PROTOCOL_MIN,
                    "server_max": IPC_PROTOCOL_MAX,
                })),
            )
            .await;
        }
    };

    let client_proof_message = client_proof_message(
        &server_nonce,
        &hello.client_nonce,
        &hello.client_name,
        hello.protocol_min,
        hello.protocol_max,
    );
    if let Err(error) = verify_proof(token, &client_proof_message, &hello.proof) {
        return reject(stream, error).await;
    }

    let session_id = SessionId::new();
    let server_proof = compute_proof(
        token,
        &server_proof_message(
            &hello.client_nonce,
            &server_nonce,
            session_id.as_str(),
            protocol_version,
        ),
    );
    let server_hello = ServerHello {
        protocol_version,
        session_id: session_id.clone(),
        server_nonce,
        proof: hex::encode(server_proof),
        server_version: server.version,
    };
    write_handshake_frame(
        stream,
        &Frame::encode_json(
            HANDSHAKE_FRAME_VERSION,
            FrameKind::ServerHello,
            0,
            &server_hello,
        )?,
    )
    .await?;

    Ok(ServerHandshake {
        protocol_version,
        session_id,
        client_name: hello.client_name,
    })
}

pub async fn client_handshake<S>(
    stream: &mut S,
    token: &[u8],
    client_name: String,
) -> SkeinResult<ClientHandshake>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let challenge_frame = read_handshake_frame(stream).await?;
    if challenge_frame.kind == FrameKind::Goodbye {
        return Err(decode_goodbye(&challenge_frame));
    }
    if challenge_frame.kind != FrameKind::Challenge {
        return Err(SkeinError::new(
            ErrorCode::ProtocolUnsupported,
            "expected ServerChallenge during IPC handshake",
        ));
    }
    let challenge: ServerChallenge = challenge_frame.decode_json()?;
    if challenge.auth_scheme != AUTH_SCHEME {
        return Err(SkeinError::new(
            ErrorCode::ProtocolUnsupported,
            format!("unsupported IPC auth scheme: {}", challenge.auth_scheme),
        ));
    }
    validate_nonce_hex("server_nonce", &challenge.server_nonce)?;
    let protocol_version = negotiate_version(
        IPC_PROTOCOL_MIN,
        IPC_PROTOCOL_MAX,
        challenge.protocol_min,
        challenge.protocol_max,
    )
    .ok_or_else(|| {
        SkeinError::new(
            ErrorCode::ProtocolUnsupported,
            format!(
                "no common IPC protocol version: client [{IPC_PROTOCOL_MIN}..={IPC_PROTOCOL_MAX}], server [{}..={}]",
                challenge.protocol_min, challenge.protocol_max
            ),
        )
    })?;

    let client_nonce = generate_nonce_hex();
    let proof = compute_proof(
        token,
        &client_proof_message(
            &challenge.server_nonce,
            &client_nonce,
            &client_name,
            IPC_PROTOCOL_MIN,
            IPC_PROTOCOL_MAX,
        ),
    );
    let hello = ClientHello {
        protocol_min: IPC_PROTOCOL_MIN,
        protocol_max: IPC_PROTOCOL_MAX,
        client_nonce: client_nonce.clone(),
        client_name,
        proof: hex::encode(proof),
    };
    write_handshake_frame(
        stream,
        &Frame::encode_json(HANDSHAKE_FRAME_VERSION, FrameKind::ClientHello, 0, &hello)?,
    )
    .await?;

    let reply_frame = read_handshake_frame(stream).await?;
    if reply_frame.kind == FrameKind::Goodbye {
        return Err(decode_goodbye(&reply_frame));
    }
    if reply_frame.kind != FrameKind::ServerHello {
        return Err(SkeinError::new(
            ErrorCode::ProtocolUnsupported,
            "expected ServerHello during IPC handshake",
        ));
    }
    let reply: ServerHello = reply_frame.decode_json()?;
    if reply.protocol_version != protocol_version {
        return Err(SkeinError::new(
            ErrorCode::ProtocolUnsupported,
            format!(
                "server selected unexpected IPC protocol version {} (client chose {protocol_version})",
                reply.protocol_version
            ),
        ));
    }
    if reply.server_nonce != challenge.server_nonce {
        return Err(SkeinError::new(
            ErrorCode::AuthFailed,
            "server handshake nonce changed unexpectedly",
        ));
    }
    let expected_message = server_proof_message(
        &client_nonce,
        &challenge.server_nonce,
        reply.session_id.as_str(),
        reply.protocol_version,
    );
    verify_proof(token, &expected_message, &reply.proof)?;

    Ok(ClientHandshake {
        protocol_version: reply.protocol_version,
        session_id: reply.session_id,
        server_version: reply.server_version,
    })
}

fn client_proof_message(
    server_nonce: &str,
    client_nonce: &str,
    client_name: &str,
    min_version: u16,
    max_version: u16,
) -> Vec<u8> {
    let mut message = Vec::with_capacity(160);
    message.extend_from_slice(CLIENT_PROOF_DOMAIN);
    message.extend_from_slice(server_nonce.as_bytes());
    message.push(0);
    message.extend_from_slice(client_nonce.as_bytes());
    message.push(0);
    message.extend_from_slice(client_name.as_bytes());
    message.push(0);
    message.extend_from_slice(&min_version.to_be_bytes());
    message.push(0);
    message.extend_from_slice(&max_version.to_be_bytes());
    message
}

fn server_proof_message(
    client_nonce: &str,
    server_nonce: &str,
    session_id: &str,
    protocol_version: u16,
) -> Vec<u8> {
    let mut message = Vec::with_capacity(160);
    message.extend_from_slice(SERVER_PROOF_DOMAIN);
    message.extend_from_slice(client_nonce.as_bytes());
    message.push(0);
    message.extend_from_slice(server_nonce.as_bytes());
    message.push(0);
    message.extend_from_slice(session_id.as_bytes());
    message.push(0);
    message.extend_from_slice(&protocol_version.to_be_bytes());
    message
}

fn compute_proof(token: &[u8], message: &[u8]) -> [u8; 32] {
    let mut mac =
        Hmac::<Sha256>::new_from_slice(token).expect("HMAC-SHA256 accepts keys of any length");
    mac.update(message);
    mac.finalize().into_bytes().into()
}

fn verify_proof(token: &[u8], message: &[u8], provided_hex: &str) -> SkeinResult<()> {
    if provided_hex.len() != 64 {
        return Err(SkeinError::new(
            ErrorCode::AuthFailed,
            "IPC authentication proof must be 64 hex characters",
        ));
    }
    let provided = hex::decode(provided_hex).map_err(|_| {
        SkeinError::new(
            ErrorCode::AuthFailed,
            "IPC authentication proof is not valid hex",
        )
    })?;
    let mut mac =
        Hmac::<Sha256>::new_from_slice(token).expect("HMAC-SHA256 accepts keys of any length");
    mac.update(message);
    mac.verify_slice(&provided)
        .map_err(|_| SkeinError::new(ErrorCode::AuthFailed, "IPC authentication failed"))
}

fn generate_nonce_hex() -> String {
    let mut bytes = [0_u8; NONCE_BYTES];
    rand::rngs::OsRng.fill_bytes(&mut bytes);
    hex::encode(bytes)
}

fn validate_nonce_hex(field: &str, value: &str) -> SkeinResult<()> {
    if value.len() != NONCE_BYTES * 2
        || value.bytes().any(|byte| !byte.is_ascii_hexdigit())
        || value != value.to_ascii_lowercase()
    {
        return Err(SkeinError::new(
            ErrorCode::AuthFailed,
            format!("{field} must be {NONCE_BYTES} random bytes encoded as lowercase hex"),
        ));
    }
    Ok(())
}

fn decode_goodbye(frame: &Frame) -> SkeinError {
    frame.decode_json::<SkeinError>().unwrap_or_else(|_| {
        SkeinError::unavailable("IPC peer closed the connection during handshake")
    })
}

async fn reject<S>(stream: &mut S, error: SkeinError) -> SkeinResult<ServerHandshake>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let _ = write_handshake_frame(
        stream,
        &Frame::encode_json(HANDSHAKE_FRAME_VERSION, FrameKind::Goodbye, 0, &error)?,
    )
    .await;
    Err(error)
}

async fn read_handshake_frame<S>(stream: &mut S) -> SkeinResult<Frame>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let frame = tokio::time::timeout(HANDSHAKE_TIMEOUT, read_frame(stream))
        .await
        .map_err(|_| {
            SkeinError::new(ErrorCode::Timeout, "IPC handshake timed out").with_retryable(true)
        })??;
    frame.ok_or_else(|| SkeinError::unavailable("IPC peer closed the connection during handshake"))
}

async fn write_handshake_frame<S>(stream: &mut S, frame: &Frame) -> SkeinResult<()>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    tokio::time::timeout(HANDSHAKE_TIMEOUT, write_frame(stream, frame))
        .await
        .map_err(|_| {
            SkeinError::new(ErrorCode::Timeout, "IPC handshake timed out").with_retryable(true)
        })?
}

#[cfg(test)]
mod tests {
    use super::*;
    use skein_types::version::VERSION;
    use tokio::io::duplex;

    fn server_info() -> InstanceInfo {
        InstanceInfo {
            product: "skein".to_owned(),
            version: VERSION.to_owned(),
            protocol_min: IPC_PROTOCOL_MIN,
            protocol_max: IPC_PROTOCOL_MAX,
        }
    }

    #[test]
    fn version_negotiation_picks_highest_common() {
        assert_eq!(negotiate_version(1, 3, 2, 4), Some(3));
        assert_eq!(negotiate_version(1, 1, 2, 2), None);
        assert_eq!(negotiate_version(3, 2, 1, 1), None);
    }

    #[tokio::test]
    async fn successful_mutual_handshake() {
        let token = [7_u8; 32];
        let (mut client, mut server) = duplex(16 * 1024);
        let server_token = token;
        let server_task = tokio::spawn(async move {
            server_handshake(&mut server, &server_token, server_info()).await
        });
        let client_result = client_handshake(&mut client, &token, "test-client/1.0".to_owned())
            .await
            .unwrap();
        let server_result = server_task.await.unwrap().unwrap();
        assert_eq!(client_result.protocol_version, 1);
        assert_eq!(client_result.session_id, server_result.session_id);
        assert_eq!(server_result.client_name, "test-client/1.0");
    }

    #[tokio::test]
    async fn wrong_token_is_rejected_by_server() {
        let (mut client, mut server) = duplex(16 * 1024);
        let server_task =
            tokio::spawn(
                async move { server_handshake(&mut server, &[1_u8; 32], server_info()).await },
            );
        let client_error = client_handshake(&mut client, &[2_u8; 32], "intruder".to_owned())
            .await
            .unwrap_err();
        let server_error = server_task.await.unwrap().unwrap_err();
        assert_eq!(client_error.code, ErrorCode::AuthFailed);
        assert_eq!(server_error.code, ErrorCode::AuthFailed);
    }

    #[tokio::test]
    async fn tampered_server_proof_is_rejected_by_client() {
        let token = [9_u8; 32];
        let (mut client, mut server) = duplex(16 * 1024);
        let server_task = tokio::spawn(async move {
            let challenge = ServerChallenge {
                protocol_min: 1,
                protocol_max: 1,
                server_nonce: generate_nonce_hex(),
                auth_scheme: AUTH_SCHEME.to_owned(),
                server: server_info(),
            };
            write_handshake_frame(
                &mut server,
                &Frame::encode_json(1, FrameKind::Challenge, 0, &challenge).unwrap(),
            )
            .await
            .unwrap();
            let hello_frame = read_handshake_frame(&mut server).await.unwrap();
            let hello: ClientHello = hello_frame.decode_json().unwrap();
            let reply = ServerHello {
                protocol_version: 1,
                session_id: SessionId::new(),
                server_nonce: challenge.server_nonce,
                proof: "00".repeat(32),
                server_version: "test".to_owned(),
            };
            write_handshake_frame(
                &mut server,
                &Frame::encode_json(1, FrameKind::ServerHello, 0, &reply).unwrap(),
            )
            .await
            .unwrap();
            let _ = hello;
        });
        let error = client_handshake(&mut client, &token, "client".to_owned())
            .await
            .unwrap_err();
        assert_eq!(error.code, ErrorCode::AuthFailed);
        server_task.await.unwrap();
    }
}
