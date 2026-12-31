//! Cross-platform data-directory, endpoint, and IPC token resolution.

use std::ffi::OsString;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};

use directories::ProjectDirs;
use fs2::FileExt;
use rand::RngCore;
use skein_types::{ErrorCode, SkeinError, SkeinResult};

const TOKEN_BYTES: usize = 32;
const TOKEN_HEX_LEN: usize = TOKEN_BYTES * 2;
const DATABASE_FILE: &str = "skein.db";
const DATABASE_WAL_FILE: &str = "skein.db-wal";
const DATABASE_SHM_FILE: &str = "skein.db-shm";
const LEGACY_DATABASE_FILE: &str = "vela.db";
const LEGACY_DATABASE_WAL_FILE: &str = "vela.db-wal";
const LEGACY_DATABASE_SHM_FILE: &str = "vela.db-shm";
const VAULT_DIR: &str = "vault";
const WINDOW_STATE_FILE: &str = "gui-window-state.json";
const MIGRATION_LOCK_FILE: &str = ".legacy-migration.lock";
const MIGRATION_STAGING_DIR: &str = ".legacy-migration-staging";
const DISCOVERED_ENDPOINT_FILE: &str = "wsl-ipc.endpoint";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Endpoint {
    /// Unix domain socket path.
    Path(PathBuf),
    /// Windows named pipe name, e.g. `\\.\pipe\skein-...`.
    NamedPipe(String),
    /// Loopback-only TCP endpoint used by remote WSL Linux daemons.
    Tcp(SocketAddr),
}

impl Endpoint {
    pub fn parse(value: &str) -> SkeinResult<Self> {
        let trimmed = value.trim();
        if trimmed
            .get(..6)
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case("tcp://"))
        {
            let address = &trimmed[6..];
            let parsed = address.parse::<SocketAddr>().map_err(|_| {
                SkeinError::validation(format!(
                    "invalid loopback TCP IPC endpoint `{trimmed}`; expected tcp://127.0.0.1:<port>"
                ))
            })?;
            if parsed.ip() != IpAddr::V4(Ipv4Addr::LOCALHOST) || parsed.port() == 0 {
                return Err(SkeinError::validation(format!(
                    "loopback TCP IPC endpoint `{trimmed}` must use 127.0.0.1 and a non-zero port"
                )));
            }
            return Ok(Self::Tcp(parsed));
        }
        #[cfg(windows)]
        {
            if trimmed.starts_with(r"\\.\pipe\") {
                Ok(Self::NamedPipe(trimmed.to_owned()))
            } else {
                Ok(Self::NamedPipe(format!(r"\\.\pipe\{trimmed}")))
            }
        }
        #[cfg(not(windows))]
        {
            Ok(Self::Path(PathBuf::from(trimmed)))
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

    /// Resolves the endpoint recorded for a data directory, falling back to the
    /// platform default when no valid discovery record exists.
    pub fn discover_for_data_dir(data_dir: &Path) -> Self {
        let path = runtime_endpoint_path(data_dir);
        let Ok(contents) = fs::read_to_string(path) else {
            return Self::for_data_dir(data_dir);
        };
        contents
            .lines()
            .map(str::trim)
            .find(|line| !line.is_empty())
            .and_then(|value| Self::parse(value).ok())
            .unwrap_or_else(|| Self::for_data_dir(data_dir))
    }

    pub fn display(&self) -> String {
        match self {
            Self::Path(path) => path.display().to_string(),
            Self::NamedPipe(name) => name.clone(),
            Self::Tcp(address) => format!("tcp://{address}"),
        }
    }

    pub fn as_path(&self) -> SkeinResult<&Path> {
        match self {
            Self::Path(path) => Ok(path),
            Self::NamedPipe(_) | Self::Tcp(_) => Err(SkeinError::invalid_request(
                "the configured IPC endpoint is not a Unix domain socket",
            )),
        }
    }

    pub fn as_pipe_name(&self) -> SkeinResult<&str> {
        match self {
            Self::NamedPipe(name) => Ok(name),
            Self::Path(_) | Self::Tcp(_) => Err(SkeinError::invalid_request(
                "the configured IPC endpoint is not a Windows named pipe",
            )),
        }
    }

    pub fn as_tcp(&self) -> SkeinResult<SocketAddr> {
        match self {
            Self::Tcp(address) => Ok(*address),
            Self::Path(_) | Self::NamedPipe(_) => Err(SkeinError::invalid_request(
                "the configured IPC endpoint is not a loopback TCP address",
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
        Self::resolve_with_discovery(data_dir_override, endpoint_override, false)
    }

    /// Resolves client paths, preferring a daemon-published runtime endpoint
    /// over the platform default when neither an explicit endpoint nor an
    /// environment override is present.
    pub fn resolve_client(
        data_dir_override: Option<&Path>,
        endpoint_override: Option<&str>,
    ) -> SkeinResult<Self> {
        Self::resolve_with_discovery(data_dir_override, endpoint_override, true)
    }

    fn resolve_with_discovery(
        data_dir_override: Option<&Path>,
        endpoint_override: Option<&str>,
        discover_endpoint: bool,
    ) -> SkeinResult<Self> {
        let explicit_data_dir = match data_dir_override {
            Some(path) => Some(absolute_path(path)?),
            None => match env_os_from_process("SKEIN_DATA_DIR", "VELA_DATA_DIR") {
                Some(value) => Some(absolute_path(Path::new(&value))?),
                None => None,
            },
        };
        let data_dir = match explicit_data_dir {
            Some(path) => resolve_data_dir(Some(&path), &path, None)?,
            None => {
                let default = default_data_dir()?;
                let legacy = legacy_default_data_dir();
                resolve_data_dir(None, &default, legacy.as_deref())?
            }
        };
        let endpoint = match endpoint_override {
            Some(value) => Endpoint::parse(value)?,
            None => match env_string_with_legacy("SKEIN_IPC_ENDPOINT", "VELA_IPC_ENDPOINT") {
                Some(value) => Endpoint::parse(&value)?,
                None if discover_endpoint => Endpoint::discover_for_data_dir(&data_dir),
                None => Endpoint::for_data_dir(&data_dir),
            },
        };
        Ok(Self {
            database_path: data_dir.join(DATABASE_FILE),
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

pub fn runtime_endpoint_path(data_dir: &Path) -> PathBuf {
    data_dir.join("run").join(DISCOVERED_ENDPOINT_FILE)
}

/// Atomically publishes the daemon's runtime endpoint for CLI and GUI clients.
pub fn write_runtime_endpoint(data_dir: &Path, endpoint: &Endpoint) -> SkeinResult<()> {
    let path = runtime_endpoint_path(data_dir);
    let parent = path.parent().ok_or_else(|| {
        SkeinError::internal(format!(
            "runtime IPC endpoint path {} has no parent",
            path.display()
        ))
    })?;
    create_private_dir(parent)?;

    let temp_name = format!(
        ".wsl-ipc.endpoint.tmp-{:016x}",
        rand::rngs::OsRng.next_u64()
    );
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
            "cannot create temporary runtime IPC endpoint at {}: {error}",
            temp_path.display()
        ))
    })?;
    file.write_all(endpoint.display().as_bytes())
        .and_then(|_| file.write_all(b"\n"))
        .and_then(|_| file.sync_all())
        .map_err(|error| {
            SkeinError::internal(format!("cannot write runtime IPC endpoint: {error}"))
        })?;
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
                "cannot apply private ACL to runtime IPC endpoint: {error}"
            ))
        })?;
        remove_any_if_exists(&path)?;
    }
    fs::rename(&temp_path, &path).map_err(|error| {
        let _ = fs::remove_file(&temp_path);
        SkeinError::internal(format!(
            "cannot publish runtime IPC endpoint at {}: {error}",
            path.display()
        ))
    })?;
    Ok(())
}

pub fn remove_runtime_endpoint(data_dir: &Path) -> SkeinResult<()> {
    remove_any_if_exists(&runtime_endpoint_path(data_dir))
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

fn legacy_default_data_dir() -> Option<PathBuf> {
    ProjectDirs::from("dev", "Vela", "Vela").map(|dirs| dirs.data_dir().to_path_buf())
}

fn env_os_with_legacy(
    preferred: &str,
    legacy: &str,
    lookup: impl Fn(&str) -> Option<OsString>,
) -> Option<OsString> {
    lookup(preferred)
        .filter(|value| !value.is_empty())
        .or_else(|| lookup(legacy).filter(|value| !value.is_empty()))
}

fn env_os_from_process(preferred: &str, legacy: &str) -> Option<OsString> {
    env_os_with_legacy(preferred, legacy, |name| std::env::var_os(name))
}

fn env_string_with_legacy(preferred: &str, legacy: &str) -> Option<String> {
    env_os_from_process(preferred, legacy)
        .and_then(|value| value.into_string().ok())
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
}

fn resolve_data_dir(
    explicit: Option<&Path>,
    default_dir: &Path,
    legacy_dir: Option<&Path>,
) -> SkeinResult<PathBuf> {
    if let Some(path) = explicit {
        migrate_legacy_database_in_place(path)?;
        return Ok(path.to_path_buf());
    }
    if let Some(legacy_dir) = legacy_dir {
        migrate_legacy_data_if_needed(legacy_dir, default_dir)?;
    }
    migrate_legacy_database_in_place(default_dir)?;
    Ok(default_dir.to_path_buf())
}

fn acquire_migration_lock(dir: &Path) -> SkeinResult<fs::File> {
    let lock_file = OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .open(dir.join(MIGRATION_LOCK_FILE))
        .map_err(|error| {
            SkeinError::internal(format!(
                "cannot open legacy migration lock in {}: {error}",
                dir.display()
            ))
        })?;
    lock_file.lock_exclusive().map_err(|error| {
        SkeinError::internal(format!(
            "cannot acquire legacy migration lock in {}: {error}",
            dir.display()
        ))
    })?;
    Ok(lock_file)
}

fn stage_legacy_database(source_dir: &Path, staging: &Path) -> SkeinResult<()> {
    let legacy_db = source_dir.join(LEGACY_DATABASE_FILE);
    fs::copy(&legacy_db, staging.join(DATABASE_FILE)).map_err(|error| {
        SkeinError::internal(format!(
            "cannot copy legacy database {}: {error}",
            legacy_db.display()
        ))
    })?;
    copy_if_exists(
        &source_dir.join(LEGACY_DATABASE_WAL_FILE),
        &staging.join(DATABASE_WAL_FILE),
        "database WAL",
    )?;
    copy_if_exists(
        &source_dir.join(LEGACY_DATABASE_SHM_FILE),
        &staging.join(DATABASE_SHM_FILE),
        "database SHM",
    )?;
    Ok(())
}

fn migrate_legacy_data_if_needed(legacy_dir: &Path, new_dir: &Path) -> SkeinResult<()> {
    if legacy_dir == new_dir {
        return Ok(());
    }
    let legacy_db = legacy_dir.join(LEGACY_DATABASE_FILE);
    let target_db = new_dir.join(DATABASE_FILE);
    if target_db.exists() || !legacy_db.is_file() {
        return Ok(());
    }

    create_private_dir(new_dir)?;
    let _lock = acquire_migration_lock(new_dir)?;

    if target_db.exists() || !legacy_db.is_file() {
        return Ok(());
    }

    let staging = new_dir.join(MIGRATION_STAGING_DIR);
    remove_any_if_exists(&staging)?;
    fs::create_dir_all(&staging).map_err(|error| {
        SkeinError::internal(format!(
            "cannot create legacy migration staging directory {}: {error}",
            staging.display()
        ))
    })?;

    let result = (|| -> SkeinResult<()> {
        stage_legacy_database(legacy_dir, &staging)?;
        let legacy_vault = legacy_dir.join(VAULT_DIR);
        if legacy_vault.is_dir() {
            copy_tree(&legacy_vault, &staging.join(VAULT_DIR))?;
        }
        copy_if_exists(
            &legacy_dir.join(WINDOW_STATE_FILE),
            &staging.join(WINDOW_STATE_FILE),
            "GUI window state",
        )?;
        install_staged_migration(&staging, new_dir)
    })();
    let _ = remove_any_if_exists(&staging);
    result
}

fn migrate_legacy_database_in_place(data_dir: &Path) -> SkeinResult<()> {
    let legacy_db = data_dir.join(LEGACY_DATABASE_FILE);
    let target_db = data_dir.join(DATABASE_FILE);
    if target_db.exists() || !legacy_db.is_file() {
        return Ok(());
    }

    let _lock = acquire_migration_lock(data_dir)?;
    if target_db.exists() || !legacy_db.is_file() {
        return Ok(());
    }

    let staging = data_dir.join(MIGRATION_STAGING_DIR);
    remove_any_if_exists(&staging)?;
    fs::create_dir_all(&staging).map_err(|error| {
        SkeinError::internal(format!(
            "cannot create legacy migration staging directory {}: {error}",
            staging.display()
        ))
    })?;

    let result = (|| -> SkeinResult<()> {
        stage_legacy_database(data_dir, &staging)?;
        install_staged_database(&staging, data_dir)
    })();
    let _ = remove_any_if_exists(&staging);
    result
}

fn copy_if_exists(source: &Path, destination: &Path, label: &str) -> SkeinResult<()> {
    if !source.is_file() {
        return Ok(());
    }
    fs::copy(source, destination).map_err(|error| {
        SkeinError::internal(format!(
            "cannot copy legacy {label} {}: {error}",
            source.display()
        ))
    })?;
    Ok(())
}

fn copy_tree(source: &Path, destination: &Path) -> SkeinResult<()> {
    fs::create_dir_all(destination).map_err(|error| {
        SkeinError::internal(format!(
            "cannot create migrated directory {}: {error}",
            destination.display()
        ))
    })?;
    let entries = fs::read_dir(source).map_err(|error| {
        SkeinError::internal(format!(
            "cannot read legacy directory {}: {error}",
            source.display()
        ))
    })?;
    for entry in entries {
        let entry = entry.map_err(|error| {
            SkeinError::internal(format!(
                "cannot read legacy directory entry in {}: {error}",
                source.display()
            ))
        })?;
        let file_type = entry.file_type().map_err(|error| {
            SkeinError::internal(format!(
                "cannot inspect legacy directory entry {}: {error}",
                entry.path().display()
            ))
        })?;
        let target = destination.join(entry.file_name());
        if file_type.is_dir() {
            copy_tree(&entry.path(), &target)?;
        } else if file_type.is_file() {
            fs::copy(entry.path(), &target).map_err(|error| {
                SkeinError::internal(format!(
                    "cannot copy legacy file {}: {error}",
                    entry.path().display()
                ))
            })?;
        }
    }
    Ok(())
}

fn install_staged_migration(staging: &Path, new_dir: &Path) -> SkeinResult<()> {
    let staged_vault = staging.join(VAULT_DIR);
    if staged_vault.is_dir() {
        let target_vault = new_dir.join(VAULT_DIR);
        remove_any_if_exists(&target_vault)?;
        fs::rename(&staged_vault, &target_vault).map_err(|error| {
            SkeinError::internal(format!(
                "cannot install migrated vault {}: {error}",
                target_vault.display()
            ))
        })?;
    }

    let staged_state = staging.join(WINDOW_STATE_FILE);
    if staged_state.is_file() {
        let target_state = new_dir.join(WINDOW_STATE_FILE);
        remove_any_if_exists(&target_state)?;
        fs::rename(&staged_state, &target_state).map_err(|error| {
            SkeinError::internal(format!(
                "cannot install migrated window state {}: {error}",
                target_state.display()
            ))
        })?;
    }

    install_staged_database(staging, new_dir)
}

fn install_staged_database(staging: &Path, target_dir: &Path) -> SkeinResult<()> {
    for name in [DATABASE_WAL_FILE, DATABASE_SHM_FILE] {
        let staged = staging.join(name);
        if staged.is_file() {
            let target = target_dir.join(name);
            remove_any_if_exists(&target)?;
            fs::rename(&staged, &target).map_err(|error| {
                SkeinError::internal(format!(
                    "cannot install migrated database sidecar {}: {error}",
                    target.display()
                ))
            })?;
        }
    }

    let staged_db = staging.join(DATABASE_FILE);
    let target_db = target_dir.join(DATABASE_FILE);
    if target_db.exists() {
        return Ok(());
    }
    fs::rename(&staged_db, &target_db).map_err(|error| {
        SkeinError::internal(format!(
            "cannot install migrated database {}: {error}",
            target_db.display()
        ))
    })?;
    Ok(())
}

fn remove_any_if_exists(path: &Path) -> SkeinResult<()> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => {
            let result = if metadata.is_dir() {
                fs::remove_dir_all(path)
            } else {
                fs::remove_file(path)
            };
            result.map_err(|error| {
                SkeinError::internal(format!("cannot remove {}: {error}", path.display()))
            })
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(SkeinError::internal(format!(
            "cannot inspect {}: {error}",
            path.display()
        ))),
    }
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
    use skein_core::{HealthRepository, MutationMeta};
    use skein_store::{CURRENT_SCHEMA_VERSION, SqliteStore};
    use skein_types::{RequestId, SettingsSetParams};
    use std::collections::HashMap;
    use std::ffi::OsString;
    use std::sync::{Arc, Barrier, Mutex};
    use tempfile::tempdir;

    static ENV_DATA_DIR_LOCK: Mutex<()> = Mutex::new(());

    struct EnvDataDirRestore {
        skein: Option<OsString>,
        vela: Option<OsString>,
    }

    impl EnvDataDirRestore {
        fn capture() -> Self {
            Self {
                skein: std::env::var_os("SKEIN_DATA_DIR"),
                vela: std::env::var_os("VELA_DATA_DIR"),
            }
        }
    }

    impl Drop for EnvDataDirRestore {
        fn drop(&mut self) {
            // SAFETY: only tests in this module mutate these variables, serialized by ENV_DATA_DIR_LOCK.
            unsafe {
                match self.skein.take() {
                    Some(value) => std::env::set_var("SKEIN_DATA_DIR", value),
                    None => std::env::remove_var("SKEIN_DATA_DIR"),
                }
                match self.vela.take() {
                    Some(value) => std::env::set_var("VELA_DATA_DIR", value),
                    None => std::env::remove_var("VELA_DATA_DIR"),
                }
            }
        }
    }

    fn test_endpoint() -> &'static str {
        if cfg!(windows) {
            r"\\.\pipe\skein-migration-test"
        } else {
            "/tmp/skein-migration-test.sock"
        }
    }

    fn write_real_database(path: &Path, retention_rows: u64) {
        let store = SqliteStore::open(path).unwrap();
        assert_eq!(store.schema_version().unwrap(), CURRENT_SCHEMA_VERSION);
        let meta = MutationMeta {
            method: "settings.set".to_owned(),
            request_id: RequestId::new(),
            actor: "migration-test".to_owned(),
            idempotency_key: None,
            request_hash: "migration-test-hash".to_owned(),
            at: chrono::Utc::now(),
        };
        store
            .set_setting(
                "settings.set",
                &SettingsSetParams {
                    key: "events.retention_max_rows".to_owned(),
                    value: serde_json::json!(retention_rows),
                },
                &meta,
            )
            .unwrap();
    }

    fn assert_real_database(path: &Path, expected_retention_rows: u64) {
        let store = SqliteStore::open(path).unwrap();
        assert_eq!(store.schema_version().unwrap(), CURRENT_SCHEMA_VERSION);
        assert_eq!(
            store.read_setting("events.retention_max_rows").unwrap(),
            Some(serde_json::json!(expected_retention_rows))
        );
    }

    fn seed_legacy_runtime_data(root: &Path) {
        fs::create_dir_all(root.join("vault")).unwrap();
        fs::create_dir_all(root.join("run")).unwrap();
        fs::write(root.join("vault").join("credentials.json"), b"legacy-vault").unwrap();
        fs::write(root.join("vault").join("master.key"), b"legacy-master-key").unwrap();
        fs::write(root.join("gui-window-state.json"), b"{\"width\":1180}").unwrap();
        fs::write(root.join("daemon.lock"), b"1234").unwrap();
        fs::write(root.join("run").join("ipc.token"), b"legacy-token").unwrap();
    }

    fn seed_fake_legacy_database_files(root: &Path) {
        fs::create_dir_all(root.join("run")).unwrap();
        fs::write(root.join("vela.db"), b"legacy-db").unwrap();
        fs::write(root.join("vela.db-wal"), b"legacy-wal").unwrap();
        fs::write(root.join("vela.db-shm"), b"legacy-shm").unwrap();
        fs::write(root.join("daemon.lock"), b"1234").unwrap();
        fs::write(root.join("run").join("ipc.token"), b"legacy-token").unwrap();
    }

    #[test]
    fn env_lookup_prefers_skein_and_falls_back_to_legacy() {
        let values = |name: &str| match name {
            "SKEIN_DATA_DIR" => Some(OsString::from("new-path")),
            "VELA_DATA_DIR" => Some(OsString::from("old-path")),
            _ => None,
        };
        assert_eq!(
            env_os_with_legacy("SKEIN_DATA_DIR", "VELA_DATA_DIR", values),
            Some(OsString::from("new-path"))
        );

        let legacy_only = |name: &str| match name {
            "VELA_DATA_DIR" => Some(OsString::from("old-path")),
            _ => None,
        };
        assert_eq!(
            env_os_with_legacy("SKEIN_DATA_DIR", "VELA_DATA_DIR", legacy_only),
            Some(OsString::from("old-path"))
        );

        let values: HashMap<&str, OsString> = HashMap::from([("SKEIN_DATA_DIR", OsString::new())]);
        let lookup = |name: &str| values.get(name).cloned();
        assert_eq!(
            env_os_with_legacy("SKEIN_DATA_DIR", "VELA_DATA_DIR", lookup),
            None
        );
    }

    #[test]
    fn explicit_data_dir_does_not_copy_legacy_default_data() {
        let dir = tempdir().unwrap();
        let legacy = dir.path().join("legacy");
        let default = dir.path().join("default");
        let explicit = dir.path().join("explicit");
        fs::create_dir_all(&explicit).unwrap();
        write_real_database(&legacy.join("vela.db"), 987);
        seed_legacy_runtime_data(&legacy);

        let resolved = resolve_data_dir(Some(&explicit), &default, Some(&legacy)).unwrap();
        assert_eq!(resolved, explicit);
        assert!(!default.exists());
        assert!(!default.join("skein.db").exists());
        assert!(!explicit.join("skein.db").exists());
    }

    #[test]
    fn migrates_real_legacy_database_and_runtime_data() {
        let dir = tempdir().unwrap();
        let legacy = dir.path().join("legacy");
        let new = dir.path().join("new");
        write_real_database(&legacy.join("vela.db"), 321);
        seed_legacy_runtime_data(&legacy);

        migrate_legacy_data_if_needed(&legacy, &new).unwrap();

        assert_real_database(&new.join("skein.db"), 321);
        assert_eq!(
            fs::read(new.join("vault").join("credentials.json")).unwrap(),
            b"legacy-vault"
        );
        assert_eq!(
            fs::read(new.join("vault").join("master.key")).unwrap(),
            b"legacy-master-key"
        );
        assert_eq!(
            fs::read(new.join("gui-window-state.json")).unwrap(),
            b"{\"width\":1180}"
        );
        assert!(!new.join("daemon.lock").exists());
        assert!(!new.join("gui.lock").exists());
        assert!(!new.join("run").join("ipc.token").exists());
        assert!(!new.join("run").exists());
        assert!(!new.join(MIGRATION_STAGING_DIR).exists());

        assert!(legacy.join("vela.db").is_file());
        assert_real_database(&legacy.join("vela.db"), 321);
        assert!(legacy.join("run").join("ipc.token").is_file());
        assert!(legacy.join("daemon.lock").is_file());
    }

    #[test]
    fn migration_is_idempotent_and_does_not_overwrite_new_database() {
        let dir = tempdir().unwrap();
        let legacy = dir.path().join("legacy");
        let new = dir.path().join("new");
        write_real_database(&legacy.join("vela.db"), 321);
        seed_legacy_runtime_data(&legacy);

        migrate_legacy_data_if_needed(&legacy, &new).unwrap();
        write_real_database(&legacy.join("vela.db"), 999);
        fs::write(
            legacy.join("vault").join("credentials.json"),
            b"changed-vault",
        )
        .unwrap();
        migrate_legacy_data_if_needed(&legacy, &new).unwrap();

        assert_real_database(&new.join("skein.db"), 321);
        assert_eq!(
            fs::read(new.join("vault").join("credentials.json")).unwrap(),
            b"legacy-vault"
        );

        let another = dir.path().join("another");
        write_real_database(&another.join("skein.db"), 111);
        migrate_legacy_data_if_needed(&legacy, &another).unwrap();
        assert_real_database(&another.join("skein.db"), 111);
        assert!(!another.join("vault").exists());
    }

    #[test]
    fn copies_legacy_database_sidecars_in_both_modes() {
        let dir = tempdir().unwrap();
        let legacy = dir.path().join("legacy");
        let new = dir.path().join("new");
        seed_fake_legacy_database_files(&legacy);

        migrate_legacy_data_if_needed(&legacy, &new).unwrap();
        assert_eq!(fs::read(new.join("skein.db")).unwrap(), b"legacy-db");
        assert_eq!(fs::read(new.join("skein.db-wal")).unwrap(), b"legacy-wal");
        assert_eq!(fs::read(new.join("skein.db-shm")).unwrap(), b"legacy-shm");
        assert!(!new.join("daemon.lock").exists());
        assert!(!new.join("run").exists());

        let in_place = dir.path().join("in-place");
        seed_fake_legacy_database_files(&in_place);
        migrate_legacy_database_in_place(&in_place).unwrap();
        assert_eq!(fs::read(in_place.join("skein.db")).unwrap(), b"legacy-db");
        assert_eq!(
            fs::read(in_place.join("skein.db-wal")).unwrap(),
            b"legacy-wal"
        );
        assert_eq!(
            fs::read(in_place.join("skein.db-shm")).unwrap(),
            b"legacy-shm"
        );
        assert!(in_place.join("vela.db").is_file());
        assert!(in_place.join("vela.db-wal").is_file());
        assert!(in_place.join("vela.db-shm").is_file());
        assert!(in_place.join("run").join("ipc.token").is_file());
        assert!(!in_place.join(MIGRATION_STAGING_DIR).exists());
    }

    #[test]
    fn explicit_data_dir_migrates_legacy_database_in_place() {
        let dir = tempdir().unwrap();
        let data_dir = dir.path().join("explicit");
        write_real_database(&data_dir.join("vela.db"), 321);
        seed_legacy_runtime_data(&data_dir);

        let paths = AppPaths::resolve(Some(&data_dir), Some(test_endpoint())).unwrap();
        assert_eq!(paths.data_dir, data_dir);
        assert_eq!(paths.database_path, data_dir.join("skein.db"));
        assert!(data_dir.join("vela.db").is_file());
        assert!(data_dir.join("vault").join("credentials.json").is_file());
        assert!(data_dir.join("daemon.lock").is_file());
        assert!(data_dir.join("run").join("ipc.token").is_file());
        assert_real_database(&paths.database_path, 321);

        write_real_database(&data_dir.join("vela.db"), 999);
        let again = AppPaths::resolve(Some(&data_dir), Some(test_endpoint())).unwrap();
        assert_eq!(again.database_path, data_dir.join("skein.db"));
        assert_real_database(&again.database_path, 321);

        let empty = dir.path().join("empty");
        fs::create_dir_all(&empty).unwrap();
        let empty_paths = AppPaths::resolve(Some(&empty), Some(test_endpoint())).unwrap();
        assert_eq!(empty_paths.database_path, empty.join("skein.db"));
        assert!(!empty_paths.database_path.exists());
        assert!(!empty.join(MIGRATION_LOCK_FILE).exists());

        let existing = dir.path().join("existing");
        write_real_database(&existing.join("skein.db"), 111);
        write_real_database(&existing.join("vela.db"), 321);
        let existing_paths = AppPaths::resolve(Some(&existing), Some(test_endpoint())).unwrap();
        assert_real_database(&existing_paths.database_path, 111);
    }

    #[test]
    fn env_data_dir_sources_migrate_in_place() {
        let _lock = ENV_DATA_DIR_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let _restore = EnvDataDirRestore::capture();

        let dir_skein = tempdir().unwrap();
        write_real_database(&dir_skein.path().join("vela.db"), 321);
        // SAFETY: env mutation is serialized by ENV_DATA_DIR_LOCK above.
        unsafe {
            std::env::remove_var("VELA_DATA_DIR");
            std::env::set_var("SKEIN_DATA_DIR", dir_skein.path());
        }
        let paths = AppPaths::resolve(None, Some(test_endpoint())).unwrap();
        assert_eq!(paths.database_path, dir_skein.path().join("skein.db"));
        assert_real_database(&paths.database_path, 321);
        assert!(dir_skein.path().join("vela.db").is_file());

        let dir_vela = tempdir().unwrap();
        write_real_database(&dir_vela.path().join("vela.db"), 654);
        // SAFETY: env mutation is serialized by ENV_DATA_DIR_LOCK above.
        unsafe {
            std::env::remove_var("SKEIN_DATA_DIR");
            std::env::set_var("VELA_DATA_DIR", dir_vela.path());
        }
        let paths = AppPaths::resolve(None, Some(test_endpoint())).unwrap();
        assert_eq!(paths.database_path, dir_vela.path().join("skein.db"));
        assert_real_database(&paths.database_path, 654);
        assert!(dir_vela.path().join("vela.db").is_file());
    }

    #[test]
    fn concurrent_migration_is_safe() {
        let dir = tempdir().unwrap();
        let legacy = dir.path().join("legacy");
        let new = dir.path().join("new");
        write_real_database(&legacy.join("vela.db"), 321);
        seed_legacy_runtime_data(&legacy);

        let barrier = Arc::new(Barrier::new(4));
        let mut workers = Vec::new();
        for _ in 0..4 {
            let legacy = legacy.clone();
            let new = new.clone();
            let barrier = barrier.clone();
            workers.push(std::thread::spawn(move || {
                barrier.wait();
                migrate_legacy_data_if_needed(&legacy, &new)
            }));
        }
        for worker in workers {
            worker.join().unwrap().unwrap();
        }

        assert_real_database(&new.join("skein.db"), 321);
        assert_eq!(
            fs::read(new.join("vault").join("master.key")).unwrap(),
            b"legacy-master-key"
        );
        assert!(!new.join(MIGRATION_STAGING_DIR).exists());
    }

    #[test]
    fn concurrent_in_place_migration_is_safe() {
        let dir = tempdir().unwrap();
        let data_dir = dir.path().join("in-place-concurrent");
        write_real_database(&data_dir.join("vela.db"), 654);

        let barrier = Arc::new(Barrier::new(4));
        let mut workers = Vec::new();
        for _ in 0..4 {
            let data_dir = data_dir.clone();
            let barrier = barrier.clone();
            workers.push(std::thread::spawn(move || {
                barrier.wait();
                AppPaths::resolve(Some(&data_dir), Some(test_endpoint()))
            }));
        }
        for worker in workers {
            let paths = worker.join().unwrap().unwrap();
            assert_eq!(paths.database_path, data_dir.join("skein.db"));
        }

        assert_real_database(&data_dir.join("skein.db"), 654);
        assert!(data_dir.join("vela.db").is_file());
        assert!(!data_dir.join(MIGRATION_STAGING_DIR).exists());
    }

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
    fn parses_only_loopback_tcp_endpoints() {
        assert_eq!(
            Endpoint::parse("tcp://127.0.0.1:43127").unwrap(),
            Endpoint::Tcp(SocketAddr::from(([127, 0, 0, 1], 43127)))
        );
        for invalid in [
            "tcp://0.0.0.0:43127",
            "tcp://192.168.1.10:43127",
            "tcp://127.0.0.1:0",
            "tcp://localhost:43127",
        ] {
            let error = Endpoint::parse(invalid).unwrap_err();
            assert_eq!(error.code, ErrorCode::ValidationFailed);
        }
        assert_eq!(
            Endpoint::Tcp(SocketAddr::from(([127, 0, 0, 1], 43127))).display(),
            "tcp://127.0.0.1:43127"
        );
    }

    #[test]
    fn discovers_published_runtime_endpoint_and_falls_back_when_missing() {
        let dir = tempdir().unwrap();
        let tcp = Endpoint::Tcp(SocketAddr::from(([127, 0, 0, 1], 43127)));

        assert_eq!(
            Endpoint::discover_for_data_dir(dir.path()),
            Endpoint::for_data_dir(dir.path())
        );

        write_runtime_endpoint(dir.path(), &tcp).unwrap();
        let endpoint_path = runtime_endpoint_path(dir.path());
        assert_eq!(
            fs::read_to_string(&endpoint_path).unwrap().trim(),
            "tcp://127.0.0.1:43127"
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&endpoint_path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }
        assert_eq!(Endpoint::discover_for_data_dir(dir.path()), tcp);

        remove_runtime_endpoint(dir.path()).unwrap();
        assert!(!endpoint_path.exists());
        assert_eq!(
            Endpoint::discover_for_data_dir(dir.path()),
            Endpoint::for_data_dir(dir.path())
        );
        remove_runtime_endpoint(dir.path()).unwrap();
    }

    #[test]
    fn ignores_invalid_runtime_endpoint_records() {
        let dir = tempdir().unwrap();
        fs::create_dir_all(dir.path().join("run")).unwrap();
        fs::write(runtime_endpoint_path(dir.path()), b"tcp://0.0.0.0:43127\n").unwrap();
        assert_eq!(
            Endpoint::discover_for_data_dir(dir.path()),
            Endpoint::for_data_dir(dir.path())
        );
        fs::write(runtime_endpoint_path(dir.path()), b"\n  \n").unwrap();
        assert_eq!(
            Endpoint::discover_for_data_dir(dir.path()),
            Endpoint::for_data_dir(dir.path())
        );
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
