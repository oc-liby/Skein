//! Cross-platform data-directory, endpoint, and IPC token resolution.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

use directories::ProjectDirs;
use rand::RngCore;
use skein_types::{ErrorCode, SkeinError, SkeinResult};

const TOKEN_BYTES: usize = 32;
const TOKEN_HEX_LEN: usize = TOKEN_BYTES * 2;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Endpoint {
    /// Unix domain socket path.
    Path(PathBuf),
    /// Windows named pipe name, e.g. `\\.\pipe\skein-...`.
    NamedPipe(String),
}

impl Endpoint {
    pub fn parse(value: &str) -> Self {
        #[cfg(windows)]
        {
            let trimmed = value.trim();
            if trimmed.starts_with(r"\\.\pipe\") {
                Self::NamedPipe(trimmed.to_owned())
            } else {
                Self::NamedPipe(format!(r"\\.\pipe\{trimmed}"))
            }
        }
        #[cfg(not(windows))]
        {
            Self::Path(PathBuf::from(value))
        }
    }

    pub fn for_data_dir(data_dir: &Path) -> Self {
        #[cfg(windows)]
        {
            Self::NamedPipe(pipe_name_for_data_dir(data_dir))
        }
        #[cfg(not(windows))]
        {
            Self::Path(data_dir.join("run").join("daemon.sock"))
        }
    }

    pub fn display(&self) -> String {
        match self {
            Self::Path(path) => path.display().to_string(),
            Self::NamedPipe(name) => name.clone(),
        }
    }

    pub fn as_path(&self) -> SkeinResult<&Path> {
        match self {
            Self::Path(path) => Ok(path),
            Self::NamedPipe(_) => Err(SkeinError::invalid_request(
                "named pipe IPC endpoints are only supported on Windows",
            )),
        }
    }

    pub fn as_pipe_name(&self) -> SkeinResult<&str> {
        match self {
            Self::NamedPipe(name) => Ok(name),
            Self::Path(_) => Err(SkeinError::invalid_request(
                "Unix socket IPC endpoints are only supported on Unix platforms",
            )),
        }
    }
}

#[cfg(windows)]
fn pipe_name_for_data_dir(data_dir: &Path) -> String {
    use sha2::{Digest, Sha256};

    let digest = Sha256::digest(data_dir.to_string_lossy().as_bytes());
    let mut suffix = String::with_capacity(16);
    for byte in &digest[..8] {
        use std::fmt::Write as _;
        let _ = write!(suffix, "{byte:02x}");
    }
    format!(r"\\.\pipe\skein-{suffix}")
}

#[derive(Debug, Clone)]
pub struct AppPaths {
    pub data_dir: PathBuf,
    pub database_path: PathBuf,
    pub lock_path: PathBuf,
    pub token_path: PathBuf,
    pub endpoint: Endpoint,
}

impl AppPaths {
    /// Resolves paths using: explicit argument > environment > OS project dirs.
    pub fn resolve(
        data_dir_override: Option<&Path>,
        endpoint_override: Option<&str>,
    ) -> SkeinResult<Self> {
        let data_dir = match data_dir_override {
            Some(path) => absolute_path(path)?,
            None => match std::env::var_os("SKEIN_DATA_DIR") {
                Some(value) if !value.is_empty() => absolute_path(Path::new(&value))?,
                _ => default_data_dir()?,
            },
        };
        let endpoint = match endpoint_override {
            Some(value) => Endpoint::parse(value),
            None => match std::env::var("SKEIN_IPC_ENDPOINT") {
                Ok(value) if !value.trim().is_empty() => Endpoint::parse(&value),
                _ => Endpoint::for_data_dir(&data_dir),
            },
        };
        Ok(Self {
            database_path: data_dir.join("skein.db"),
            lock_path: data_dir.join("daemon.lock"),
            token_path: data_dir.join("run").join("ipc.token"),
            data_dir,
            endpoint,
        })
    }

    /// Creates the private data directory and runtime directory.
    pub fn ensure_directories(&self) -> SkeinResult<()> {
        create_private_dir(&self.data_dir)?;
        create_private_dir(&self.data_dir.join("run"))?;
        Ok(())
    }
}

pub fn default_data_dir() -> SkeinResult<PathBuf> {
    let project_dirs = ProjectDirs::from("dev", "Skein", "Skein").ok_or_else(|| {
        SkeinError::new(
            ErrorCode::Unavailable,
            "cannot determine an OS data directory; pass --data-dir or set SKEIN_DATA_DIR",
        )
    })?;
    Ok(project_dirs.data_dir().to_path_buf())
}

fn absolute_path(path: &Path) -> SkeinResult<PathBuf> {
    if path.is_absolute() {
        Ok(path.to_path_buf())
    } else {
        std::env::current_dir()
            .map(|cwd| cwd.join(path))
            .map_err(|error| {
                SkeinError::internal(format!("cannot resolve current directory: {error}"))
            })
    }
}

fn create_private_dir(path: &Path) -> SkeinResult<()> {
    fs::create_dir_all(path).map_err(|error| {
        SkeinError::internal(format!("cannot create {}: {error}", path.display()))
    })?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o700)).map_err(|error| {
            SkeinError::internal(format!(
                "cannot set permissions on {}: {error}",
                path.display()
            ))
        })?;
    }
    Ok(())
}

fn generate_token_hex() -> String {
    let mut bytes = [0_u8; TOKEN_BYTES];
    rand::rngs::OsRng.fill_bytes(&mut bytes);
    hex::encode(bytes)
}

fn decode_token(contents: &str, path: &Path) -> SkeinResult<Vec<u8>> {
    let trimmed = contents.trim();
    if trimmed.len() != TOKEN_HEX_LEN {
        return Err(SkeinError::new(
            ErrorCode::AuthFailed,
            format!(
                "IPC token at {} has invalid length; expected {TOKEN_HEX_LEN} hex characters",
                path.display()
            ),
        ));
    }
    let bytes = hex::decode(trimmed).map_err(|_| {
        SkeinError::new(
            ErrorCode::AuthFailed,
            format!("IPC token at {} is not valid hex", path.display()),
        )
    })?;
    if bytes.len() != TOKEN_BYTES {
        return Err(SkeinError::new(
            ErrorCode::AuthFailed,
            "IPC token must decode to 32 bytes",
        ));
    }
    Ok(bytes)
}

fn check_token_permissions(path: &Path) -> SkeinResult<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let metadata = fs::symlink_metadata(path).map_err(|error| {
            SkeinError::unavailable(format!("cannot stat IPC token: {error}")).with_retryable(true)
        })?;
        if !metadata.file_type().is_file() {
            return Err(SkeinError::new(
                ErrorCode::AuthFailed,
                format!(
                    "IPC token at {} must be a regular file, not a symlink or special file",
                    path.display()
                ),
            ));
        }
        let mode = metadata.permissions().mode();
        if mode & 0o077 != 0 {
            return Err(SkeinError::new(
                ErrorCode::AuthFailed,
                format!(
                    "IPC token at {} is accessible by other users (mode {:o}); expected 0600",
                    path.display(),
                    mode & 0o777
                ),
            ));
        }
    }
    #[cfg(windows)]
    {
        let metadata = fs::symlink_metadata(path).map_err(|error| {
            SkeinError::unavailable(format!("cannot stat IPC token: {error}")).with_retryable(true)
        })?;
        if !metadata.file_type().is_file() {
            return Err(SkeinError::new(
                ErrorCode::AuthFailed,
                format!("IPC token at {} must be a regular file", path.display()),
            ));
        }
        let private = crate::windows_security::check_private_file_acl(path).map_err(|error| {
            SkeinError::new(
                ErrorCode::AuthFailed,
                format!("cannot read IPC token ACL at {}: {error}", path.display()),
            )
        })?;
        if !private {
            return Err(SkeinError::new(
                ErrorCode::AuthFailed,
                format!(
                    "IPC token at {} grants access to another principal; expected an explicit current-user-only DACL",
                    path.display()
                ),
            ));
        }
    }
    #[cfg(not(any(unix, windows)))]
    let _ = path;
    Ok(())
}

/// Reads an existing token. CLI/GUI clients call this; they never create tokens.
pub fn read_token(path: &Path) -> SkeinResult<Vec<u8>> {
    if !path.exists() {
        return Err(SkeinError::unavailable(format!(
            "Skein daemon is not initialized or not running: missing IPC token at {}",
            path.display()
        )));
    }
    check_token_permissions(path)?;
    let contents = fs::read_to_string(path).map_err(|error| {
        SkeinError::unavailable(format!(
            "cannot read IPC token at {}: {error}",
            path.display()
        ))
    })?;
    decode_token(&contents, path)
}

/// Loads the daemon's token or atomically creates a new random one with 0600
/// permissions on Unix. The daemon must hold its single-instance lock first.
pub fn load_or_create_token(path: &Path) -> SkeinResult<Vec<u8>> {
    if path.exists() {
        return read_token(path);
    }
    let parent = path.parent().ok_or_else(|| {
        SkeinError::internal(format!("IPC token path {} has no parent", path.display()))
    })?;
    create_private_dir(parent)?;

    let token_hex = generate_token_hex();
    let temp_name = format!(".ipc.token.tmp-{:016x}", rand::rngs::OsRng.next_u64());
    let temp_path = parent.join(temp_name);

    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(&temp_path).map_err(|error| {
        SkeinError::internal(format!(
            "cannot create temporary IPC token at {}: {error}",
            temp_path.display()
        ))
    })?;
    file.write_all(token_hex.as_bytes())
        .and_then(|_| file.write_all(b"\n"))
        .and_then(|_| file.sync_all())
        .map_err(|error| SkeinError::internal(format!("cannot write IPC token: {error}")))?;
    drop(file);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&temp_path, fs::Permissions::from_mode(0o600));
    }
    #[cfg(windows)]
    {
        crate::windows_security::set_private_file_acl(&temp_path).map_err(|error| {
            let _ = fs::remove_file(&temp_path);
            SkeinError::internal(format!(
                "cannot apply private ACL to temporary IPC token: {error}"
            ))
        })?;
    }
    fs::rename(&temp_path, path).map_err(|error| {
        let _ = fs::remove_file(&temp_path);
        SkeinError::internal(format!(
            "cannot install IPC token at {}: {error}",
            path.display()
        ))
    })?;
    decode_token(&token_hex, path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn resolves_explicit_data_dir_and_endpoint() {
        let dir = tempdir().unwrap();
        let endpoint = if cfg!(windows) {
            r"\\.\pipe\skein-test"
        } else {
            "/tmp/custom-skein.sock"
        };
        let paths = AppPaths::resolve(Some(dir.path()), Some(endpoint)).unwrap();
        assert_eq!(paths.data_dir, dir.path());
        assert_eq!(paths.database_path, dir.path().join("skein.db"));
        #[cfg(windows)]
        assert_eq!(paths.endpoint, Endpoint::NamedPipe(endpoint.to_owned()));
        #[cfg(not(windows))]
        assert_eq!(paths.endpoint, Endpoint::Path(PathBuf::from(endpoint)));
    }

    #[test]
    fn token_round_trip_and_permissions() {
        let dir = tempdir().unwrap();
        let token_path = dir.path().join("run").join("ipc.token");
        let first = load_or_create_token(&token_path).unwrap();
        assert_eq!(first.len(), 32);
        let second = read_token(&token_path).unwrap();
        assert_eq!(first, second);
        let reloaded = load_or_create_token(&token_path).unwrap();
        assert_eq!(first, reloaded);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&token_path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }
    }

    #[test]
    fn client_never_creates_a_missing_token() {
        let dir = tempdir().unwrap();
        let token_path = dir.path().join("missing.token");
        assert_eq!(
            read_token(&token_path).unwrap_err().code,
            ErrorCode::Unavailable
        );
        assert!(!token_path.exists());
    }

    #[cfg(unix)]
    #[test]
    fn insecure_token_permissions_are_rejected() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempdir().unwrap();
        let token_path = dir.path().join("ipc.token");
        load_or_create_token(&token_path).unwrap();
        fs::set_permissions(&token_path, fs::Permissions::from_mode(0o644)).unwrap();
        assert_eq!(
            read_token(&token_path).unwrap_err().code,
            ErrorCode::AuthFailed
        );
    }
}
