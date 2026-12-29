//! Windows named-pipe transport.

use std::io;
use std::pin::Pin;
use std::task::{Context, Poll};

use skein_types::{ErrorCode, SkeinError, SkeinResult};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::windows::named_pipe::{ClientOptions, NamedPipeServer};
use tokio::sync::Mutex as AsyncMutex;

use super::PeerIdentity;
use crate::paths::Endpoint;

trait AsyncStream: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T> AsyncStream for T where T: AsyncRead + AsyncWrite + Unpin + Send {}

pub(crate) struct PlatformStream {
    inner: Box<dyn AsyncStream>,
}

pub(crate) struct PlatformListener {
    name: String,
    next: AsyncMutex<Option<NamedPipeServer>>,
}

impl PlatformListener {
    pub async fn bind(endpoint: &Endpoint) -> SkeinResult<Self> {
        let name = endpoint.as_pipe_name()?.to_owned();
        let first = crate::windows_security::create_pipe_server(&name, true)
            .map_err(|error| pipe_error("create", &name, error))?;
        Ok(Self {
            name,
            next: AsyncMutex::new(Some(first)),
        })
    }

    pub async fn accept(&self) -> SkeinResult<(PlatformStream, PeerIdentity)> {
        let mut guard = self.next.lock().await;
        let server = guard
            .take()
            .ok_or_else(|| SkeinError::internal("named pipe listener is not ready"))?;
        if let Err(error) = server.connect().await {
            *guard = Some(server);
            return Err(SkeinError::unavailable(format!(
                "named pipe accept failed for {}: {error}",
                self.name
            ))
            .with_retryable(true));
        }
        let next = crate::windows_security::create_pipe_server(&self.name, false)
            .map_err(|error| pipe_error("create next instance", &self.name, error))?;
        *guard = Some(next);
        drop(guard);
        Ok((
            PlatformStream {
                inner: Box::new(server),
            },
            PeerIdentity {
                uid: None,
                pid: None,
                description: "windows:named-pipe".to_owned(),
            },
        ))
    }
}

impl PlatformStream {
    pub async fn connect(endpoint: &Endpoint) -> SkeinResult<Self> {
        let name = endpoint.as_pipe_name()?;
        let client = ClientOptions::new().open(name).map_err(|error| {
            SkeinError::unavailable(format!(
                "cannot connect to Skein daemon on named pipe {name}: {error}. Start skein-daemon first."
            ))
            .with_retryable(true)
        })?;
        Ok(Self {
            inner: Box::new(client),
        })
    }
}

impl AsyncRead for PlatformStream {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let inner = self.get_mut().inner.as_mut();
        Pin::new(inner).poll_read(cx, buf)
    }
}

impl AsyncWrite for PlatformStream {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        let inner = self.get_mut().inner.as_mut();
        Pin::new(inner).poll_write(cx, buf)
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let inner = self.get_mut().inner.as_mut();
        Pin::new(inner).poll_flush(cx)
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let inner = self.get_mut().inner.as_mut();
        Pin::new(inner).poll_shutdown(cx)
    }
}

pub fn prepare_endpoint(_endpoint: &Endpoint) -> SkeinResult<()> {
    // Named pipes are created exclusively by ServerOptions; first_pipe_instance
    // detects an existing daemon without touching another process's endpoint.
    Ok(())
}

fn pipe_error(action: &str, name: &str, error: io::Error) -> SkeinError {
    if error.kind() == io::ErrorKind::PermissionDenied || error.raw_os_error() == Some(5) {
        return SkeinError::new(
            ErrorCode::Conflict,
            format!("named pipe {name} already has an owner; another Skein daemon may be running"),
        );
    }
    SkeinError::internal(format!("cannot {action} named pipe {name}: {error}"))
}
