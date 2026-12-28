//! Authenticated SOCKS5 and HTTP CONNECT proxy dialing.

use std::net::{Ipv4Addr, Ipv6Addr};
use std::time::Duration;

use base64::Engine as _;
use skein_types::{ErrorCode, SkeinError, SkeinResult};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use url::Url;
use zeroize::Zeroizing;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProxyScheme {
    Socks5,
    HttpConnect,
}

impl ProxyScheme {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Socks5 => "socks5",
            Self::HttpConnect => "http_connect",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedProxy {
    pub scheme: ProxyScheme,
    pub host: String,
    pub port: u16,
    pub username: Option<String>,
}

impl ParsedProxy {
    pub fn display_redacted(&self) -> String {
        match &self.username {
            Some(username) => format!(
                "{}://{username}@{}:{}",
                self.scheme.as_str(),
                self.host,
                self.port
            ),
            None => format!("{}://{}:{}", self.scheme.as_str(), self.host, self.port),
        }
    }
}

pub fn parse_proxy_url(raw: &str) -> SkeinResult<ParsedProxy> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(SkeinError::validation("proxy_url must not be empty"));
    }
    if trimmed
        .chars()
        .any(|ch| ch.is_control() || ch.is_whitespace())
    {
        return Err(SkeinError::validation(
            "proxy_url must not contain whitespace or control characters",
        ));
    }
    let url = Url::parse(trimmed).map_err(|_| {
        SkeinError::validation(
            "proxy_url must be a valid URL such as socks5://host:1080 or http://host:8080",
        )
    })?;
    let scheme = match url.scheme() {
        "socks5" => ProxyScheme::Socks5,
        "http" => ProxyScheme::HttpConnect,
        other => {
            return Err(SkeinError::validation(format!(
                "unsupported proxy_url scheme `{other}`; expected socks5:// or http:// (HTTP CONNECT)"
            )));
        }
    };
    if url.password().is_some() {
        return Err(SkeinError::validation(
            "proxy_url must not contain a plaintext password; use proxy_credential_ref",
        ));
    }
    if !matches!(url.path(), "" | "/") {
        return Err(SkeinError::validation("proxy_url must not include a path"));
    }
    if url.query().is_some() || url.fragment().is_some() {
        return Err(SkeinError::validation(
            "proxy_url must not include a query string or fragment",
        ));
    }
    let host = url
        .host_str()
        .map(|value| value.trim_matches(['[', ']']).to_owned())
        .filter(|value| !value.is_empty())
        .ok_or_else(|| SkeinError::validation("proxy_url must include a host"))?;
    let default_port = match scheme {
        ProxyScheme::Socks5 => 1080,
        ProxyScheme::HttpConnect => 8080,
    };
    let port = url.port().unwrap_or(default_port);
    if port == 0 {
        return Err(SkeinError::validation(
            "proxy_url port must be between 1 and 65535",
        ));
    }
    let username = if url.username().is_empty() {
        None
    } else {
        let decoded = percent_decode(url.username())?;
        if decoded.is_empty() || decoded.chars().any(|ch| ch.is_control()) {
            return Err(SkeinError::validation(
                "proxy_url username must be printable and non-empty",
            ));
        }
        Some(decoded)
    };
    Ok(ParsedProxy {
        scheme,
        host,
        port,
        username,
    })
}

fn percent_decode(input: &str) -> SkeinResult<String> {
    let bytes = input.as_bytes();
    let mut output = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' {
            if index + 2 >= bytes.len() {
                return Err(SkeinError::validation(
                    "proxy_url username contains invalid percent encoding",
                ));
            }
            let hex = std::str::from_utf8(&bytes[index + 1..index + 3]).map_err(|_| {
                SkeinError::validation("proxy_url username contains invalid percent encoding")
            })?;
            let value = u8::from_str_radix(hex, 16).map_err(|_| {
                SkeinError::validation("proxy_url username contains invalid percent encoding")
            })?;
            output.push(value);
            index += 3;
        } else {
            output.push(bytes[index]);
            index += 1;
        }
    }
    String::from_utf8(output)
        .map_err(|_| SkeinError::validation("proxy_url username must be valid UTF-8"))
}

pub async fn connect_via_proxy(
    proxy: &ParsedProxy,
    credentials: Option<(&str, &str)>,
    target_host: &str,
    target_port: u16,
    timeout: Duration,
) -> SkeinResult<TcpStream> {
    if timeout.is_zero() {
        return Err(SkeinError::new(
            ErrorCode::Timeout,
            "proxy connection timeout must be greater than zero",
        ));
    }
    let mut stream = match tokio::time::timeout(
        timeout,
        TcpStream::connect((proxy.host.as_str(), proxy.port)),
    )
    .await
    {
        Ok(Ok(stream)) => stream,
        Ok(Err(error)) => {
            return Err(SkeinError::new(
                ErrorCode::Unavailable,
                format!(
                    "cannot connect to {} proxy {}:{}: {error}",
                    proxy.scheme.as_str(),
                    proxy.host,
                    proxy.port
                ),
            )
            .with_details(serde_json::json!({
                "stage": "proxy_connect",
                "proxy_scheme": proxy.scheme.as_str(),
                "proxy_host": proxy.host,
                "proxy_port": proxy.port,
            })));
        }
        Err(_) => {
            return Err(SkeinError::new(
                ErrorCode::Timeout,
                format!(
                    "connecting to {} proxy {}:{} timed out",
                    proxy.scheme.as_str(),
                    proxy.host,
                    proxy.port
                ),
            )
            .with_retryable(true)
            .with_details(serde_json::json!({
                "stage": "proxy_connect",
                "proxy_scheme": proxy.scheme.as_str(),
            })));
        }
    };
    let _ = stream.set_nodelay(true);

    let handshake = async {
        match proxy.scheme {
            ProxyScheme::Socks5 => {
                socks5_connect(&mut stream, proxy, credentials, target_host, target_port).await
            }
            ProxyScheme::HttpConnect => {
                http_connect(&mut stream, proxy, credentials, target_host, target_port).await
            }
        }
    };
    match tokio::time::timeout(timeout, handshake).await {
        Ok(Ok(())) => Ok(stream),
        Ok(Err(error)) => Err(error),
        Err(_) => Err(SkeinError::new(
            ErrorCode::Timeout,
            format!(
                "{} proxy handshake timed out after {} ms",
                proxy.scheme.as_str(),
                timeout.as_millis()
            ),
        )
        .with_retryable(true)
        .with_details(serde_json::json!({
            "stage": "proxy_handshake",
            "proxy_scheme": proxy.scheme.as_str(),
        }))),
    }
}

async fn socks5_connect(
    stream: &mut TcpStream,
    proxy: &ParsedProxy,
    credentials: Option<(&str, &str)>,
    target_host: &str,
    target_port: u16,
) -> SkeinResult<()> {
    let offered: &[u8] = if credentials.is_some() {
        &[0x02]
    } else {
        &[0x00]
    };
    let mut greeting = Vec::with_capacity(3);
    greeting.push(0x05);
    greeting.push(offered.len() as u8);
    greeting.extend_from_slice(offered);
    write_all(stream, &greeting, "socks5_greeting").await?;

    let mut choice = [0_u8; 2];
    read_exact(stream, &mut choice, "socks5_method").await?;
    if choice[0] != 0x05 {
        return Err(proxy_protocol_error(
            "SOCKS5 proxy returned an invalid protocol version",
            "socks5_method",
        ));
    }
    if choice[1] == 0xFF {
        return Err(SkeinError::new(
            ErrorCode::AuthFailed,
            "SOCKS5 proxy rejected all offered authentication methods",
        )
        .with_details(serde_json::json!({
            "stage": "proxy_auth",
            "proxy_scheme": "socks5",
        })));
    }
    if !offered.contains(&choice[1]) {
        return Err(proxy_protocol_error(
            "SOCKS5 proxy selected an authentication method that was not offered",
            "socks5_method",
        ));
    }

    if choice[1] == 0x02 {
        let Some((username, password)) = credentials else {
            return Err(SkeinError::new(
                ErrorCode::AuthFailed,
                "SOCKS5 proxy requested credentials but none were configured",
            )
            .with_details(serde_json::json!({
                "stage": "proxy_auth",
                "proxy_scheme": "socks5",
            })));
        };
        if username.is_empty() || username.len() > 255 || password.len() > 255 {
            return Err(SkeinError::validation(
                "SOCKS5 username must be 1-255 bytes and password at most 255 bytes",
            ));
        }
        let mut auth = Vec::with_capacity(3 + username.len() + password.len());
        auth.push(0x01);
        auth.push(username.len() as u8);
        auth.extend_from_slice(username.as_bytes());
        auth.push(password.len() as u8);
        auth.extend_from_slice(password.as_bytes());
        write_all(stream, &auth, "socks5_auth").await?;
        let mut reply = [0_u8; 2];
        read_exact(stream, &mut reply, "socks5_auth_reply").await?;
        if reply[0] != 0x01 || reply[1] != 0x00 {
            return Err(SkeinError::new(
                ErrorCode::AuthFailed,
                "SOCKS5 username/password authentication failed",
            )
            .with_details(serde_json::json!({
                "stage": "proxy_auth",
                "proxy_scheme": "socks5",
            })));
        }
    }

    let mut request = vec![0x05, 0x01, 0x00];
    if let Ok(ipv4) = target_host.parse::<Ipv4Addr>() {
        request.push(0x01);
        request.extend_from_slice(&ipv4.octets());
    } else if let Ok(ipv6) = target_host.parse::<Ipv6Addr>() {
        request.push(0x04);
        request.extend_from_slice(&ipv6.octets());
    } else {
        let domain = target_host.as_bytes();
        if domain.is_empty() || domain.len() > 255 {
            return Err(SkeinError::validation(
                "target hostname is too long for SOCKS5",
            ));
        }
        request.push(0x03);
        request.push(domain.len() as u8);
        request.extend_from_slice(domain);
    }
    request.extend_from_slice(&target_port.to_be_bytes());
    write_all(stream, &request, "socks5_connect").await?;

    let mut header = [0_u8; 4];
    read_exact(stream, &mut header, "socks5_connect_reply").await?;
    if header[0] != 0x05 || header[2] != 0x00 {
        return Err(proxy_protocol_error(
            "SOCKS5 proxy returned an invalid CONNECT reply",
            "socks5_connect",
        ));
    }
    if header[1] != 0x00 {
        let code = match header[1] {
            0x01 => ErrorCode::Unavailable,
            0x02 => ErrorCode::PermissionDenied,
            0x03..=0x06 => ErrorCode::Unavailable,
            0x07 | 0x08 => ErrorCode::ProtocolUnsupported,
            _ => ErrorCode::Unavailable,
        };
        return Err(SkeinError::new(
            code,
            format!(
                "SOCKS5 CONNECT to {target_host}:{target_port} via {} failed with reply 0x{:02x}",
                proxy.display_redacted(),
                header[1]
            ),
        )
        .with_details(serde_json::json!({
            "stage": "proxy_connect",
            "proxy_scheme": "socks5",
            "socks5_reply": header[1],
        })));
    }
    let remaining = match header[3] {
        0x01 => 4 + 2,
        0x04 => 16 + 2,
        0x03 => {
            let mut len = [0_u8; 1];
            read_exact(stream, &mut len, "socks5_bound_address").await?;
            usize::from(len[0]) + 2
        }
        _ => {
            return Err(proxy_protocol_error(
                "SOCKS5 proxy returned an unknown address type",
                "socks5_connect",
            ));
        }
    };
    let mut discard = vec![0_u8; remaining];
    read_exact(stream, &mut discard, "socks5_bound_address").await?;
    Ok(())
}

async fn http_connect(
    stream: &mut TcpStream,
    proxy: &ParsedProxy,
    credentials: Option<(&str, &str)>,
    target_host: &str,
    target_port: u16,
) -> SkeinResult<()> {
    let authority = if target_host.contains(':') && !target_host.starts_with('[') {
        format!("[{target_host}]:{target_port}")
    } else {
        format!("{target_host}:{target_port}")
    };
    let mut request = format!(
        "CONNECT {authority} HTTP/1.1\r\nHost: {authority}\r\nProxy-Connection: keep-alive\r\n"
    );
    if let Some((username, password)) = credentials {
        let encoded = Zeroizing::new(
            base64::engine::general_purpose::STANDARD.encode(format!("{username}:{password}")),
        );
        request.push_str(&format!(
            "Proxy-Authorization: Basic {}\r\n",
            encoded.as_str()
        ));
    }
    request.push_str("\r\n");
    write_all(stream, request.as_bytes(), "http_connect_request").await?;
    drop(request);

    let mut response = Vec::with_capacity(256);
    let mut byte = [0_u8; 1];
    while response.len() < 16 * 1024 {
        read_exact(stream, &mut byte, "http_connect_reply").await?;
        response.push(byte[0]);
        if response.ends_with(b"\r\n\r\n") {
            break;
        }
    }
    if !response.ends_with(b"\r\n\r\n") {
        return Err(proxy_protocol_error(
            "HTTP proxy response headers exceed 16 KiB or are incomplete",
            "http_connect",
        ));
    }
    let text = String::from_utf8_lossy(&response);
    let status_line = text.lines().next().unwrap_or_default();
    let mut parts = status_line.split_whitespace();
    let protocol = parts.next().unwrap_or_default();
    let status = parts
        .next()
        .and_then(|value| value.parse::<u16>().ok())
        .ok_or_else(|| {
            proxy_protocol_error(
                "HTTP proxy returned a malformed status line",
                "http_connect",
            )
        })?;
    if !protocol.starts_with("HTTP/1.") {
        return Err(proxy_protocol_error(
            "HTTP proxy returned an unsupported protocol",
            "http_connect",
        ));
    }
    if (200..300).contains(&status) {
        return Ok(());
    }
    let code = match status {
        407 => ErrorCode::AuthFailed,
        403 => ErrorCode::PermissionDenied,
        _ => ErrorCode::Unavailable,
    };
    Err(SkeinError::new(
        code,
        format!(
            "HTTP CONNECT to {authority} via {} failed with status {status}",
            proxy.display_redacted()
        ),
    )
    .with_details(serde_json::json!({
        "stage": if status == 407 { "proxy_auth" } else { "proxy_connect" },
        "proxy_scheme": "http_connect",
        "http_status": status,
    })))
}

async fn write_all(stream: &mut TcpStream, bytes: &[u8], stage: &str) -> SkeinResult<()> {
    stream.write_all(bytes).await.map_err(|error| {
        proxy_io_error(format!("failed to write during {stage}: {error}"), stage)
    })?;
    stream
        .flush()
        .await
        .map_err(|error| proxy_io_error(format!("failed to flush during {stage}: {error}"), stage))
}

async fn read_exact(stream: &mut TcpStream, bytes: &mut [u8], stage: &str) -> SkeinResult<()> {
    stream
        .read_exact(bytes)
        .await
        .map(|_| ())
        .map_err(|error| proxy_io_error(format!("failed to read during {stage}: {error}"), stage))
}

fn proxy_io_error(message: String, stage: &str) -> SkeinError {
    SkeinError::new(ErrorCode::Unavailable, message)
        .with_retryable(true)
        .with_details(serde_json::json!({ "stage": stage }))
}

fn proxy_protocol_error(message: &str, stage: &str) -> SkeinError {
    SkeinError::new(ErrorCode::ProtocolUnsupported, message.to_owned())
        .with_details(serde_json::json!({ "stage": stage }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::net::TcpListener;

    #[test]
    fn parses_supported_proxy_urls_and_rejects_plaintext_passwords() {
        let parsed = parse_proxy_url("socks5://alice@127.0.0.1:1080").unwrap();
        assert_eq!(parsed.scheme, ProxyScheme::Socks5);
        assert_eq!(parsed.username.as_deref(), Some("alice"));
        assert_eq!(parsed.port, 1080);

        let http = parse_proxy_url("http://proxy.example:8080").unwrap();
        assert_eq!(http.scheme, ProxyScheme::HttpConnect);
        assert_eq!(http.username, None);

        let error = parse_proxy_url("socks5://alice:secret@127.0.0.1:1080").unwrap_err();
        assert_eq!(error.code, ErrorCode::ValidationFailed);
        assert_eq!(
            parse_proxy_url("ftp://127.0.0.1:21").unwrap_err().code,
            ErrorCode::ValidationFailed
        );
    }

    #[tokio::test]
    async fn socks5_no_auth_and_userpass_handshake_forward_bytes() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            for require_auth in [false, true] {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut greeting = [0_u8; 2];
                stream.read_exact(&mut greeting).await.unwrap();
                let mut methods = vec![0_u8; greeting[1] as usize];
                stream.read_exact(&mut methods).await.unwrap();
                if require_auth {
                    assert_eq!(methods, vec![0x02]);
                    stream.write_all(&[0x05, 0x02]).await.unwrap();
                    let mut header = [0_u8; 2];
                    stream.read_exact(&mut header).await.unwrap();
                    let mut user = vec![0_u8; header[1] as usize];
                    stream.read_exact(&mut user).await.unwrap();
                    let mut plen = [0_u8; 1];
                    stream.read_exact(&mut plen).await.unwrap();
                    let mut pass = vec![0_u8; plen[0] as usize];
                    stream.read_exact(&mut pass).await.unwrap();
                    assert_eq!(user, b"alice");
                    assert_eq!(pass, b"s3cret");
                    stream.write_all(&[0x01, 0x00]).await.unwrap();
                } else {
                    assert_eq!(methods, vec![0x00]);
                    stream.write_all(&[0x05, 0x00]).await.unwrap();
                }
                let mut request = [0_u8; 4];
                stream.read_exact(&mut request).await.unwrap();
                assert_eq!(&request, &[0x05, 0x01, 0x00, 0x03]);
                let mut len = [0_u8; 1];
                stream.read_exact(&mut len).await.unwrap();
                let mut host = vec![0_u8; len[0] as usize];
                stream.read_exact(&mut host).await.unwrap();
                let mut port = [0_u8; 2];
                stream.read_exact(&mut port).await.unwrap();
                assert_eq!(host, b"example.test");
                assert_eq!(u16::from_be_bytes(port), 2222);
                stream
                    .write_all(&[0x05, 0x00, 0x00, 0x01, 127, 0, 0, 1, 0, 80])
                    .await
                    .unwrap();
                let mut payload = [0_u8; 4];
                stream.read_exact(&mut payload).await.unwrap();
                stream.write_all(&payload).await.unwrap();
            }
        });

        let proxy = parse_proxy_url(&format!("socks5://{}", addr)).unwrap();
        let mut stream =
            connect_via_proxy(&proxy, None, "example.test", 2222, Duration::from_secs(2))
                .await
                .unwrap();
        stream.write_all(b"ping").await.unwrap();
        let mut echo = [0_u8; 4];
        stream.read_exact(&mut echo).await.unwrap();
        assert_eq!(&echo, b"ping");

        let auth_proxy = parse_proxy_url(&format!("socks5://alice@{}", addr)).unwrap();
        let mut stream = connect_via_proxy(
            &auth_proxy,
            Some(("alice", "s3cret")),
            "example.test",
            2222,
            Duration::from_secs(2),
        )
        .await
        .unwrap();
        stream.write_all(b"pong").await.unwrap();
        let mut echo = [0_u8; 4];
        stream.read_exact(&mut echo).await.unwrap();
        assert_eq!(&echo, b"pong");
        server.await.unwrap();
    }

    #[tokio::test]
    async fn http_connect_authenticates_and_tunnels_bytes() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut request = Vec::new();
            let mut byte = [0_u8; 1];
            while !request.ends_with(b"\r\n\r\n") {
                stream.read_exact(&mut byte).await.unwrap();
                request.push(byte[0]);
            }
            let text = String::from_utf8(request).unwrap();
            assert!(text.starts_with("CONNECT example.test:2222 HTTP/1.1\r\n"));
            let expected = base64::engine::general_purpose::STANDARD.encode("alice:s3cret");
            assert!(text.contains(&format!("Proxy-Authorization: Basic {expected}\r\n")));
            stream
                .write_all(b"HTTP/1.1 200 Connection established\r\n\r\n")
                .await
                .unwrap();
            let mut payload = [0_u8; 4];
            stream.read_exact(&mut payload).await.unwrap();
            stream.write_all(&payload).await.unwrap();
        });
        let proxy = parse_proxy_url(&format!("http://alice@{}", addr)).unwrap();
        let mut stream = connect_via_proxy(
            &proxy,
            Some(("alice", "s3cret")),
            "example.test",
            2222,
            Duration::from_secs(2),
        )
        .await
        .unwrap();
        stream.write_all(b"ping").await.unwrap();
        let mut echo = [0_u8; 4];
        stream.read_exact(&mut echo).await.unwrap();
        assert_eq!(&echo, b"ping");
        server.await.unwrap();
    }
}
