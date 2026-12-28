//! Unix domain socket transport.

use std::io;
use std::os::unix::fs::{FileTypeExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::task::{Context, Poll};

use skein_types::{ErrorCode, SkeinError, SkeinResult};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::{UnixListener, UnixStream};

use super::PeerIdentity;
use crate::paths::Endpoint;

const MAX_UNIX_SOCKET_PATH_BYTES: usize = 100;

pub struct LocalStream {
    inner: UnixStream,
}

pub struct LocalListener {
    inner: UnixListener,
    path: PathBuf,
}

impl LocalListener {
    pub async fn bind(endpoint: &Endpoint) -> SkeinResult<Self> {
        let path = endpoint.as_path()?.to_path_buf();
        validate_socket_path(&path)?;
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|error| {
                SkeinError::internal(format!(
                    "cannot create IPC runtime directory {}: {error}",
                    parent.display()
                ))
            })?;
        }
        let inner = UnixListener::bind(&path).map_err(|error| bind_error(&path, error))?;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).map_err(
            |error| {
                SkeinError::internal(format!(
                    "cannot set permissions on IPC socket {}: {error}",
                    path.display()
                ))
            },
        )?;
        Ok(Self { inner, path })
    }

    pub async fn accept(&self) -> SkeinResult<(LocalStream, PeerIdentity)> {
        let (stream, _) = self.inner.accept().await.map_err(|error| {
            SkeinError::unavailable(format!("IPC accept failed: {error}")).with_retryable(true)
        })?;
        let credentials = stream.peer_cred().map_err(|error| {
            SkeinError::new(
                ErrorCode::AuthFailed,
                format!("cannot read IPC peer credentials: {error}"),
            )
        })?;
        let uid = credentials.uid();
        let pid = credentials.pid().map(|value| value.max(0) as u32);
        let identity = PeerIdentity {
            uid: Some(uid),
            pid,
            description: format!("unix:uid={uid},pid={pid:?}"),
        };
        Ok((LocalStream { inner: stream }, identity))
    }

    pub fn local_path(&self) -> &Path {
        &self.path
    }
}

impl LocalStream {
    pub async fn connect(endpoint: &Endpoint) -> SkeinResult<Self> {
        let path = endpoint.as_path()?;
        validate_socket_path(path)?;
        let inner = UnixStream::connect(path).await.map_err(|error| {
            SkeinError::unavailable(format!(
                "cannot connect to Skein daemon at {}: {error}. Start skein-daemon first.",
                path.display()
            ))
            .with_retryable(true)
        })?;
        Ok(Self { inner })
    }
}

impl AsyncRead for LocalStream {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_read(cx, buf)
    }
}

impl AsyncWrite for LocalStream {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.inner).poll_write(cx, buf)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}

pub fn prepare_endpoint(endpoint: &Endpoint) -> SkeinResult<()> {
    let path = endpoint.as_path()?;
    validate_socket_path(path)?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|error| {
            SkeinError::internal(format!(
                "cannot create IPC runtime directory {}: {error}",
                parent.display()
            ))
        })?;
    }
    match std::fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_socket() => {
            std::fs::remove_file(path).map_err(|error| {
                SkeinError::internal(format!(
                    "cannot remove stale IPC socket {}: {error}",
                    path.display()
                ))
            })
        }
        Ok(_) => Err(SkeinError::new(
            ErrorCode::Conflict,
            format!(
                "IPC endpoint {} exists but is not a Unix socket",
                path.display()
            ),
        )),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(SkeinError::internal(format!(
            "cannot inspect IPC endpoint {}: {error}",
            path.display()
        ))),
    }
}

fn validate_socket_path(path: &Path) -> SkeinResult<()> {
    let length = path.as_os_str().as_encoded_bytes().len();
    if length > MAX_UNIX_SOCKET_PATH_BYTES {
        return Err(SkeinError::invalid_request(format!(
            "Unix socket path {} is {length} bytes; maximum is {MAX_UNIX_SOCKET_PATH_BYTES}. Use a shorter --data-dir or --ipc path",
            path.display()
        )));
    }
    Ok(())
}

fn bind_error(path: &Path, error: io::Error) -> SkeinError {
    if error.kind() == io::ErrorKind::AddrInUse {
        SkeinError::new(
            ErrorCode::Conflict,
            format!(
                "IPC socket {} is already in use; another Skein daemon may be running",
                path.display()
            ),
        )
    } else {
        SkeinError::internal(format!(
            "cannot bind IPC socket {}: {error}",
            path.display()
        ))
    }
}
