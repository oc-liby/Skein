//! Windows named-pipe transport.

use std::io;
use std::pin::Pin;
use std::task::{Context, Poll};

use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::windows::named_pipe::{ClientOptions, NamedPipeServer};
use tokio::sync::Mutex as AsyncMutex;
use vela_types::{ErrorCode, VelaError, VelaResult};

use super::PeerIdentity;
use crate::paths::Endpoint;

trait AsyncStream: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T> AsyncStream for T where T: AsyncRead + AsyncWrite + Unpin + Send {}

pub struct LocalStream {
    inner: Box<dyn AsyncStream>,
}

pub struct LocalListener {
    name: String,
    next: AsyncMutex<Option<NamedPipeServer>>,
}

impl LocalListener {
    pub async fn bind(endpoint: &Endpoint) -> VelaResult<Self> {
        let name = endpoint.as_pipe_name()?.to_owned();
        let first = crate::windows_security::create_pipe_server(&name, true)
            .map_err(|error| pipe_error("create", &name, error))?;
        Ok(Self {
            name,
            next: AsyncMutex::new(Some(first)),
        })
    }

    pub async fn accept(&self) -> VelaResult<(LocalStream, PeerIdentity)> {
        let mut guard = self.next.lock().await;
        let server = guard
            .take()
            .ok_or_else(|| VelaError::internal("named pipe listener is not ready"))?;
        if let Err(error) = server.connect().await {
            *guard = Some(server);
            return Err(VelaError::unavailable(format!(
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
            LocalStream {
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

impl LocalStream {
    pub async fn connect(endpoint: &Endpoint) -> VelaResult<Self> {
        let name = endpoint.as_pipe_name()?;
        let client = ClientOptions::new().open(name).map_err(|error| {
            VelaError::unavailable(format!(
                "cannot connect to Vela daemon on named pipe {name}: {error}. Start vela-daemon first."
            ))
            .with_retryable(true)
        })?;
        Ok(Self {
            inner: Box::new(client),
        })
    }
}

impl AsyncRead for LocalStream {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let inner = self.get_mut().inner.as_mut();
        Pin::new(inner).poll_read(cx, buf)
    }
}

impl AsyncWrite for LocalStream {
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

pub fn prepare_endpoint(_endpoint: &Endpoint) -> VelaResult<()> {
    // Named pipes are created exclusively by ServerOptions; first_pipe_instance
    // detects an existing daemon without touching another process's endpoint.
    Ok(())
}

fn pipe_error(action: &str, name: &str, error: io::Error) -> VelaError {
    if error.kind() == io::ErrorKind::PermissionDenied || error.raw_os_error() == Some(5) {
        return VelaError::new(
            ErrorCode::Conflict,
            format!("named pipe {name} already has an owner; another Vela daemon may be running"),
        );
    }
    VelaError::internal(format!("cannot {action} named pipe {name}: {error}"))
}
