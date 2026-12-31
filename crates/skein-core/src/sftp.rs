//! Streaming SFTP upload/download with resumable prefix validation,
//! cancellation, bandwidth throttling, and end-to-end integrity checks.

use std::future::Future;
use std::io::SeekFrom;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use russh::Channel;
use russh::client::Msg;
use russh_sftp::client::SftpSession;
use russh_sftp::client::error::Error as SftpClientError;
use russh_sftp::protocol::FileAttributes;
use russh_sftp::protocol::{OpenFlags, StatusCode};
use sha2::{Digest, Sha256};
use skein_types::{
    ErrorCode, SftpEntry, SftpEntryType, SftpListResult, SkeinError, SkeinResult,
    TransferDirection, TransferVerifyMode,
    version::{
        MAX_SFTP_LIST_LIMIT, MAX_TRANSFER_CHUNK_BYTES, MAX_TRANSFER_MAX_BYTES,
        MAX_TRANSFER_RATE_LIMIT_BPS, MIN_TRANSFER_CHUNK_BYTES, MIN_TRANSFER_RATE_LIMIT_BPS,
    },
};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncSeekExt, AsyncWrite, AsyncWriteExt};
use tokio::sync::oneshot;

const PREFIX_READ_CHUNK: usize = 64 * 1024;
const VERIFY_CHUNK_MIN: usize = 64 * 1024;
const VERIFY_CHUNK_MAX: usize = 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SftpSessionConfig {
    pub max_packet_len: u32,
    pub max_concurrent_reads: usize,
    pub max_concurrent_writes: usize,
    pub max_write_packet_len: u32,
    pub request_timeout_secs: u64,
}

impl Default for SftpSessionConfig {
    fn default() -> Self {
        let config = russh_sftp::client::Config::default();
        Self {
            max_packet_len: config.max_packet_len,
            max_concurrent_reads: config.max_concurrent_reads,
            max_concurrent_writes: config.max_concurrent_writes,
            max_write_packet_len: config.max_write_packet_len,
            request_timeout_secs: config.request_timeout_secs,
        }
    }
}

impl From<SftpSessionConfig> for russh_sftp::client::Config {
    fn from(config: SftpSessionConfig) -> Self {
        Self {
            max_packet_len: config.max_packet_len,
            max_concurrent_reads: config.max_concurrent_reads,
            max_concurrent_writes: config.max_concurrent_writes,
            max_write_packet_len: config.max_write_packet_len,
            request_timeout_secs: config.request_timeout_secs,
        }
    }
}

#[derive(Debug, Clone)]
pub struct SftpTransferOptions {
    pub chunk_size_bytes: u32,
    pub max_bytes: u64,
    pub verify: TransferVerifyMode,
    pub resume: bool,
    pub overwrite: bool,
    pub rate_limit_bps: Option<u64>,
}

impl SftpTransferOptions {
    pub fn validate(&self) -> SkeinResult<()> {
        if !(MIN_TRANSFER_CHUNK_BYTES..=MAX_TRANSFER_CHUNK_BYTES).contains(&self.chunk_size_bytes) {
            return Err(SkeinError::validation(format!(
                "chunk_size_bytes must be between {MIN_TRANSFER_CHUNK_BYTES} and {MAX_TRANSFER_CHUNK_BYTES}"
            )));
        }
        if self.max_bytes == 0 || self.max_bytes > MAX_TRANSFER_MAX_BYTES {
            return Err(SkeinError::validation(format!(
                "max_bytes must be between 1 and {MAX_TRANSFER_MAX_BYTES}"
            )));
        }
        if let Some(rate) = self.rate_limit_bps
            && !(MIN_TRANSFER_RATE_LIMIT_BPS..=MAX_TRANSFER_RATE_LIMIT_BPS).contains(&rate)
        {
            return Err(SkeinError::validation(format!(
                "rate_limit_bps must be between {MIN_TRANSFER_RATE_LIMIT_BPS} and {MAX_TRANSFER_RATE_LIMIT_BPS}"
            )));
        }
        Ok(())
    }
}

#[derive(Debug, Clone)]
pub struct SftpTransferOutcome {
    pub direction: TransferDirection,
    pub local_path: String,
    pub remote_path: String,
    pub file_bytes: u64,
    pub resumed_bytes: u64,
    pub transferred_bytes: u64,
    pub sha256: String,
    pub verified_by: TransferVerifyMode,
    pub chunk_size_bytes: u32,
    pub duration_ms: u64,
}

pub async fn sftp_list(
    channel: Channel<Msg>,
    path: &str,
    max_entries: u32,
) -> SkeinResult<SftpListResult> {
    if !(1..=MAX_SFTP_LIST_LIMIT).contains(&max_entries) {
        return Err(SkeinError::validation(format!(
            "max_entries must be between 1 and {MAX_SFTP_LIST_LIMIT}"
        )));
    }
    validate_remote_path(path)?;
    let sftp = open_session(channel).await?;
    let canonical = sftp
        .canonicalize(path)
        .await
        .map_err(|error| map_sftp_error(error, "resolve remote directory path"))?;
    let canonical_path = canonical;
    let metadata = sftp
        .metadata(&canonical_path)
        .await
        .map_err(|error| map_sftp_error(error, "stat remote directory"))?;
    if !metadata.file_type().is_dir() {
        let _ = sftp.close().await;
        return Err(SkeinError::validation(format!(
            "remote path {canonical_path} is not a directory"
        ))
        .with_details(serde_json::json!({
            "reason": "remote_path_not_directory",
            "path": canonical_path,
        })));
    }
    let directory = sftp
        .read_dir(&canonical_path)
        .await
        .map_err(|error| map_sftp_error(error, "read remote directory"))?;
    let entries: Vec<SftpEntry> = directory
        .filter_map(|entry| {
            let name = entry.file_name();
            if name.is_empty()
                || name == "."
                || name == ".."
                || name.contains('/')
                || name.contains('\0')
            {
                return None;
            }
            Some(build_sftp_entry(&canonical_path, name, &entry.metadata()))
        })
        .collect();
    let _ = sftp.close().await;
    let total_entries = entries.len() as u64;
    let (entries, truncated) = sort_and_limit_entries(entries, max_entries);
    let returned_entries = entries.len() as u32;
    Ok(SftpListResult {
        host_id: None,
        session_id: None,
        path: canonical_path,
        entries,
        total_entries,
        returned_entries,
        max_entries,
        truncated,
    })
}

pub async fn sftp_mkdir(channel: Channel<Msg>, path: &str) -> SkeinResult<String> {
    validate_remote_path(path)?;
    let sftp = open_session(channel).await?;
    let result = async {
        ensure_remote_dir(&sftp, path).await?;
        sftp.canonicalize(path)
            .await
            .map_err(|error| map_sftp_error(error, "resolve remote directory path"))
    }
    .await;
    let _ = sftp.close().await;
    result
}

async fn ensure_remote_dir(sftp: &SftpSession, path: &str) -> SkeinResult<()> {
    for prefix in remote_path_prefixes(path) {
        match sftp.metadata(&prefix).await {
            Ok(metadata) if metadata.file_type().is_dir() => continue,
            Ok(_) => {
                return Err(SkeinError::conflict(format!(
                    "remote path {prefix} already exists and is not a directory"
                )));
            }
            Err(SftpClientError::Status(status))
                if status.status_code == StatusCode::NoSuchFile =>
            {
                sftp.create_dir(&prefix)
                    .await
                    .map_err(|error| map_sftp_error(error, "create remote directory"))?;
            }
            Err(error) => return Err(map_sftp_error(error, "stat remote directory")),
        }
    }
    Ok(())
}

fn remote_path_prefixes(path: &str) -> Vec<String> {
    let trimmed = path.trim_end_matches('/');
    if trimmed.is_empty() {
        return vec!["/".to_owned()];
    }
    if trimmed == "." {
        return Vec::new();
    }
    let absolute = trimmed.starts_with('/');
    let mut prefixes = Vec::new();
    let mut current = String::new();
    for component in trimmed.split('/').filter(|component| !component.is_empty()) {
        if (absolute && current.is_empty()) || (!current.is_empty() && !current.ends_with('/')) {
            current.push('/');
        }
        current.push_str(component);
        prefixes.push(current.clone());
    }
    prefixes
}

pub async fn sftp_put(
    channel: Channel<Msg>,
    local_path: &str,
    remote_path: &str,
    options: SftpTransferOptions,
    cancel: Option<&mut oneshot::Receiver<()>>,
    on_progress: &mut (dyn FnMut(u64, u64) + Send),
) -> SkeinResult<SftpTransferOutcome> {
    sftp_put_with_session_config(
        channel,
        local_path,
        remote_path,
        options,
        SftpSessionConfig::default(),
        cancel,
        on_progress,
    )
    .await
}

pub async fn sftp_put_with_session_config(
    channel: Channel<Msg>,
    local_path: &str,
    remote_path: &str,
    options: SftpTransferOptions,
    session_config: SftpSessionConfig,
    cancel: Option<&mut oneshot::Receiver<()>>,
    on_progress: &mut (dyn FnMut(u64, u64) + Send),
) -> SkeinResult<SftpTransferOutcome> {
    sftp_put_on_stream(
        channel.into_stream(),
        local_path,
        remote_path,
        options,
        session_config,
        cancel,
        on_progress,
    )
    .await
}

async fn sftp_put_on_stream<S>(
    stream: S,
    local_path: &str,
    remote_path: &str,
    options: SftpTransferOptions,
    session_config: SftpSessionConfig,
    mut cancel: Option<&mut oneshot::Receiver<()>>,
    on_progress: &mut (dyn FnMut(u64, u64) + Send),
) -> SkeinResult<SftpTransferOutcome>
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    options.validate()?;
    validate_transfer_paths(local_path, remote_path)?;
    let started = Instant::now();
    let local_metadata = tokio::fs::metadata(local_path).await.map_err(|error| {
        SkeinError::validation(format!("cannot read local source {local_path}: {error}"))
    })?;
    if !local_metadata.is_file() {
        return Err(SkeinError::validation(format!(
            "local source {local_path} is not a regular file"
        )));
    }
    let total_bytes = local_metadata.len();
    if total_bytes > options.max_bytes {
        return Err(size_limit_error(total_bytes, options.max_bytes));
    }

    let sftp = open_session_with_config(stream, session_config).await?;
    let destination_exists = remote_exists(&sftp, remote_path).await?;
    if destination_exists && !options.overwrite {
        return Err(SkeinError::conflict(format!(
            "remote destination {remote_path} already exists and overwrite is disabled"
        )));
    }

    let final_path = remote_path;
    let staging_path = if options.resume {
        format!("{remote_path}.skein-part")
    } else {
        format!(
            "{remote_path}.skein-tmp-{}-{}",
            std::process::id(),
            started.elapsed().as_nanos()
        )
    };
    let staging_exists = remote_exists(&sftp, &staging_path).await?;
    let resume_bytes = if options.resume && staging_exists {
        let staging_size = remote_file_size(&sftp, &staging_path)
            .await?
            .ok_or_else(|| {
                SkeinError::new(
                    ErrorCode::Unavailable,
                    "SFTP server did not report resume file size",
                )
            })?;
        validate_resume_prefix_upload(
            &sftp,
            &staging_path,
            local_path,
            staging_size,
            total_bytes,
            &mut cancel,
        )
        .await?;
        staging_size
    } else {
        0
    };

    let mut source = tokio::fs::File::open(local_path)
        .await
        .map_err(|error| SkeinError::validation(format!("cannot open {local_path}: {error}")))?;
    let mut hasher = Sha256::new();
    if resume_bytes > 0 {
        source
            .seek(SeekFrom::Start(0))
            .await
            .map_err(local_io_error)?;
        hash_local_prefix(&mut source, resume_bytes, &mut hasher, &mut cancel).await?;
        source
            .seek(SeekFrom::Start(resume_bytes))
            .await
            .map_err(local_io_error)?;
    }

    let flags = if resume_bytes > 0 {
        OpenFlags::WRITE | OpenFlags::CREATE
    } else {
        OpenFlags::WRITE | OpenFlags::CREATE | OpenFlags::TRUNCATE
    };
    let mut target = sftp
        .open_with_flags(&staging_path, flags)
        .await
        .map_err(|error| map_sftp_error(error, "open remote staging file for upload"))?;
    if resume_bytes > 0 {
        target
            .seek(SeekFrom::Start(resume_bytes))
            .await
            .map_err(sftp_io_error)?;
    }

    let mut transferred = 0_u64;
    let mut current = resume_bytes;
    on_progress(current, total_bytes);
    let mut throttle = Throttle::new(options.rate_limit_bps, Instant::now());
    let chunk_size = options.chunk_size_bytes as usize;
    let mut buffer = vec![0_u8; chunk_size];
    let transfer_result: SkeinResult<()> = async {
        while current < total_bytes {
            let remaining = usize::try_from((total_bytes - current).min(chunk_size as u64))
                .unwrap_or(chunk_size);
            let read = cancellable(source.read(&mut buffer[..remaining]), &mut cancel).await?;
            let read = read.map_err(local_io_error)?;
            if read == 0 {
                return Err(SkeinError::new(
                    ErrorCode::IntegrityMismatch,
                    format!(
                        "local source {local_path} ended early at {current} of {total_bytes} bytes"
                    ),
                ));
            }
            hasher.update(&buffer[..read]);
            cancellable(target.write_all(&buffer[..read]), &mut cancel)
                .await?
                .map_err(sftp_io_error)?;
            current += read as u64;
            transferred += read as u64;
            on_progress(current, total_bytes);
            throttle.wait(current, &mut cancel).await?;
        }
        cancellable(target.shutdown(), &mut cancel)
            .await?
            .map_err(sftp_io_error)?;
        Ok(())
    }
    .await;
    drop(target);

    if let Err(error) = transfer_result {
        if !options.resume {
            let _ = sftp.remove_file(&staging_path).await;
        }
        let _ = sftp.close().await;
        return Err(error);
    }

    let digest = hex::encode(hasher.finalize());
    let verify_result = verify_remote_file(
        &sftp,
        &staging_path,
        total_bytes,
        &digest,
        options.verify,
        &mut cancel,
    )
    .await;
    if let Err(error) = verify_result {
        if !options.resume {
            let _ = sftp.remove_file(&staging_path).await;
        }
        let _ = sftp.close().await;
        return Err(error);
    }

    if let Err(error) =
        install_remote_file(&sftp, &staging_path, final_path, options.overwrite).await
    {
        let _ = sftp.remove_file(&staging_path).await;
        let _ = sftp.close().await;
        return Err(error);
    }
    let _ = sftp.close().await;
    on_progress(total_bytes, total_bytes);
    Ok(SftpTransferOutcome {
        direction: TransferDirection::Put,
        local_path: local_path.to_owned(),
        remote_path: remote_path.to_owned(),
        file_bytes: total_bytes,
        resumed_bytes: resume_bytes,
        transferred_bytes: transferred,
        sha256: digest,
        verified_by: options.verify,
        chunk_size_bytes: options.chunk_size_bytes,
        duration_ms: started.elapsed().as_millis().min(u128::from(u64::MAX)) as u64,
    })
}

pub async fn sftp_get(
    channel: Channel<Msg>,
    remote_path: &str,
    local_path: &str,
    options: SftpTransferOptions,
    mut cancel: Option<&mut oneshot::Receiver<()>>,
    on_progress: &mut (dyn FnMut(u64, u64) + Send),
) -> SkeinResult<SftpTransferOutcome> {
    options.validate()?;
    validate_transfer_paths(local_path, remote_path)?;
    let started = Instant::now();
    let local_path_ref = Path::new(local_path);
    let local_parent = local_path_ref.parent().unwrap_or_else(|| Path::new("."));
    if !local_parent.is_dir() {
        return Err(SkeinError::validation(format!(
            "local destination directory {} does not exist",
            local_parent.display()
        )));
    }
    if local_path_ref.exists() && !options.overwrite {
        return Err(SkeinError::conflict(format!(
            "local destination {local_path} already exists and overwrite is disabled"
        )));
    }

    let sftp = open_session(channel).await?;
    let remote_meta = sftp
        .metadata(remote_path)
        .await
        .map_err(|error| map_sftp_error(error, "stat remote source for download"))?;
    if remote_meta.file_type().is_dir() {
        return Err(SkeinError::validation(format!(
            "remote source {remote_path} is a directory"
        )));
    }
    let total_bytes = remote_meta.size.unwrap_or(0);
    if remote_meta.size.is_none() {
        return Err(SkeinError::new(
            ErrorCode::Unavailable,
            "SFTP server did not report remote file size",
        ));
    }
    if total_bytes > options.max_bytes {
        return Err(size_limit_error(total_bytes, options.max_bytes));
    }

    let staging_path = if options.resume {
        PathBuf::from(format!("{local_path}.skein-part"))
    } else {
        PathBuf::from(format!(
            "{local_path}.skein-tmp-{}-{}",
            std::process::id(),
            started.elapsed().as_nanos()
        ))
    };
    let resume_bytes = if options.resume && staging_path.exists() {
        let staging_size = std::fs::metadata(&staging_path)
            .map_err(|error| SkeinError::validation(format!("cannot stat resume file: {error}")))?
            .len();
        validate_resume_prefix_download(
            &sftp,
            remote_path,
            &staging_path,
            staging_size,
            total_bytes,
            &mut cancel,
        )
        .await?;
        staging_size
    } else {
        0
    };

    let mut source = sftp
        .open(remote_path)
        .await
        .map_err(|error| map_sftp_error(error, "open remote source for download"))?;
    if resume_bytes > 0 {
        source
            .seek(SeekFrom::Start(resume_bytes))
            .await
            .map_err(sftp_io_error)?;
    }
    let mut destination = tokio::fs::OpenOptions::new()
        .create(true)
        .write(true)
        .read(resume_bytes > 0)
        .truncate(resume_bytes == 0)
        .open(&staging_path)
        .await
        .map_err(|error| {
            SkeinError::validation(format!(
                "cannot open local staging file {}: {error}",
                staging_path.display()
            ))
        })?;

    let mut hasher = Sha256::new();
    if resume_bytes > 0 {
        destination
            .seek(SeekFrom::Start(0))
            .await
            .map_err(local_io_error)?;
        hash_local_prefix(&mut destination, resume_bytes, &mut hasher, &mut cancel).await?;
        destination
            .seek(SeekFrom::Start(resume_bytes))
            .await
            .map_err(local_io_error)?;
    }

    let mut transferred = 0_u64;
    let mut current = resume_bytes;
    on_progress(current, total_bytes);
    let mut throttle = Throttle::new(options.rate_limit_bps, Instant::now());
    let chunk_size = options.chunk_size_bytes as usize;
    let mut buffer = vec![0_u8; chunk_size];
    let transfer_result: SkeinResult<()> = async {
        loop {
            let read = cancellable(source.read(&mut buffer), &mut cancel)
                .await?
                .map_err(sftp_io_error)?;
            if read == 0 {
                break;
            }
            if current + read as u64 > options.max_bytes {
                return Err(size_limit_error(current + read as u64, options.max_bytes));
            }
            hasher.update(&buffer[..read]);
            cancellable(destination.write_all(&buffer[..read]), &mut cancel)
                .await?
                .map_err(local_io_error)?;
            current += read as u64;
            transferred += read as u64;
            on_progress(current, total_bytes.max(current));
            throttle.wait(current, &mut cancel).await?;
        }
        cancellable(destination.flush(), &mut cancel)
            .await?
            .map_err(local_io_error)?;
        Ok(())
    }
    .await;
    drop(source);
    drop(destination);

    if let Err(error) = transfer_result {
        if !options.resume {
            let _ = tokio::fs::remove_file(&staging_path).await;
        }
        let _ = sftp.close().await;
        return Err(error);
    }
    if current != total_bytes {
        if !options.resume {
            let _ = tokio::fs::remove_file(&staging_path).await;
        }
        let _ = sftp.close().await;
        return Err(SkeinError::new(
            ErrorCode::IntegrityMismatch,
            format!(
                "download size mismatch: expected {total_bytes} bytes, received {current} bytes"
            ),
        )
        .with_details(serde_json::json!({
            "expected_bytes": total_bytes,
            "received_bytes": current,
        })));
    }

    let digest = hex::encode(hasher.finalize());
    let verify_result = verify_local_file(
        &staging_path,
        total_bytes,
        &digest,
        options.verify,
        &mut cancel,
    )
    .await;
    let _ = sftp.close().await;
    if let Err(error) = verify_result {
        if !options.resume {
            let _ = tokio::fs::remove_file(&staging_path).await;
        }
        return Err(error);
    }
    install_local_file(&staging_path, local_path_ref, options.overwrite).await?;
    on_progress(total_bytes, total_bytes);
    Ok(SftpTransferOutcome {
        direction: TransferDirection::Get,
        local_path: local_path.to_owned(),
        remote_path: remote_path.to_owned(),
        file_bytes: total_bytes,
        resumed_bytes: resume_bytes,
        transferred_bytes: transferred,
        sha256: digest,
        verified_by: options.verify,
        chunk_size_bytes: options.chunk_size_bytes,
        duration_ms: started.elapsed().as_millis().min(u128::from(u64::MAX)) as u64,
    })
}

async fn open_session(channel: Channel<Msg>) -> SkeinResult<SftpSession> {
    open_session_with_config(channel.into_stream(), SftpSessionConfig::default()).await
}

async fn open_session_with_config<S>(
    stream: S,
    config: SftpSessionConfig,
) -> SkeinResult<SftpSession>
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    SftpSession::new_with_config(stream, config.into())
        .await
        .map_err(|error| map_sftp_error(error, "initialize SFTP subsystem"))
}

async fn remote_exists(sftp: &SftpSession, path: &str) -> SkeinResult<bool> {
    match sftp.metadata(path).await {
        Ok(_) => Ok(true),
        Err(SftpClientError::Status(status)) if status.status_code == StatusCode::NoSuchFile => {
            Ok(false)
        }
        Err(error) => Err(map_sftp_error(error, "stat remote path")),
    }
}

async fn remote_file_size(sftp: &SftpSession, path: &str) -> SkeinResult<Option<u64>> {
    let metadata = sftp
        .metadata(path)
        .await
        .map_err(|error| map_sftp_error(error, "stat remote file"))?;
    Ok(metadata.size)
}

async fn validate_resume_prefix_upload(
    sftp: &SftpSession,
    staging_path: &str,
    local_path: &str,
    resume_bytes: u64,
    total_bytes: u64,
    cancel: &mut Option<&mut oneshot::Receiver<()>>,
) -> SkeinResult<()> {
    if resume_bytes > total_bytes {
        return Err(SkeinError::conflict(format!(
            "remote resume file is larger ({resume_bytes} bytes) than local source ({total_bytes} bytes)"
        )));
    }
    if resume_bytes == 0 {
        return Ok(());
    }
    let mut local = tokio::fs::File::open(local_path)
        .await
        .map_err(|error| SkeinError::validation(format!("cannot open {local_path}: {error}")))?;
    let mut remote = sftp
        .open(staging_path)
        .await
        .map_err(|error| map_sftp_error(error, "open remote resume file"))?;
    let local_hash =
        hash_local_prefix(&mut local, resume_bytes, &mut Sha256::new(), cancel).await?;
    let remote_hash = hash_remote_prefix(&mut remote, resume_bytes, cancel).await?;
    if local_hash != remote_hash {
        return Err(SkeinError::conflict(
            "remote resume file prefix does not match local source; restart without resume",
        ));
    }
    Ok(())
}

async fn validate_resume_prefix_download(
    sftp: &SftpSession,
    remote_path: &str,
    staging_path: &Path,
    resume_bytes: u64,
    total_bytes: u64,
    cancel: &mut Option<&mut oneshot::Receiver<()>>,
) -> SkeinResult<()> {
    if resume_bytes > total_bytes {
        return Err(SkeinError::conflict(format!(
            "local resume file is larger ({resume_bytes} bytes) than remote source ({total_bytes} bytes)"
        )));
    }
    if resume_bytes == 0 {
        return Ok(());
    }
    let mut local = tokio::fs::File::open(staging_path)
        .await
        .map_err(|error| SkeinError::validation(format!("cannot open resume file: {error}")))?;
    let mut remote = sftp
        .open(remote_path)
        .await
        .map_err(|error| map_sftp_error(error, "open remote source for resume validation"))?;
    let local_hash =
        hash_local_prefix(&mut local, resume_bytes, &mut Sha256::new(), cancel).await?;
    let remote_hash = hash_remote_prefix(&mut remote, resume_bytes, cancel).await?;
    if local_hash != remote_hash {
        return Err(SkeinError::conflict(
            "local resume file prefix does not match remote source; restart without resume",
        ));
    }
    Ok(())
}

async fn hash_local_prefix(
    file: &mut tokio::fs::File,
    bytes: u64,
    hasher: &mut Sha256,
    cancel: &mut Option<&mut oneshot::Receiver<()>>,
) -> SkeinResult<String> {
    let mut remaining = bytes;
    let mut buffer = vec![0_u8; PREFIX_READ_CHUNK];
    while remaining > 0 {
        let want =
            usize::try_from(remaining.min(PREFIX_READ_CHUNK as u64)).unwrap_or(PREFIX_READ_CHUNK);
        let read = cancellable(file.read(&mut buffer[..want]), cancel)
            .await?
            .map_err(local_io_error)?;
        if read == 0 {
            return Err(SkeinError::conflict(
                "resume file ended before the recorded resume offset",
            ));
        }
        hasher.update(&buffer[..read]);
        remaining -= read as u64;
    }
    Ok(hex::encode(hasher.clone().finalize()))
}

async fn hash_remote_prefix(
    file: &mut russh_sftp::client::fs::File,
    bytes: u64,
    cancel: &mut Option<&mut oneshot::Receiver<()>>,
) -> SkeinResult<String> {
    let mut remaining = bytes;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0_u8; PREFIX_READ_CHUNK];
    while remaining > 0 {
        let want =
            usize::try_from(remaining.min(PREFIX_READ_CHUNK as u64)).unwrap_or(PREFIX_READ_CHUNK);
        let read = cancellable(file.read(&mut buffer[..want]), cancel)
            .await?
            .map_err(sftp_io_error)?;
        if read == 0 {
            return Err(SkeinError::conflict(
                "remote resume file ended before the recorded resume offset",
            ));
        }
        hasher.update(&buffer[..read]);
        remaining -= read as u64;
    }
    Ok(hex::encode(hasher.finalize()))
}

async fn verify_remote_file(
    sftp: &SftpSession,
    path: &str,
    expected_bytes: u64,
    expected_sha256: &str,
    mode: TransferVerifyMode,
    cancel: &mut Option<&mut oneshot::Receiver<()>>,
) -> SkeinResult<()> {
    let metadata = sftp
        .metadata(path)
        .await
        .map_err(|error| map_sftp_error(error, "verify remote file size"))?;
    let actual_size = metadata.size.unwrap_or(0);
    if actual_size != expected_bytes {
        return Err(integrity_error(format!(
            "remote file size mismatch: expected {expected_bytes} bytes, found {actual_size} bytes"
        )));
    }
    if mode == TransferVerifyMode::Size {
        return Ok(());
    }
    let mut file = sftp
        .open(path)
        .await
        .map_err(|error| map_sftp_error(error, "open remote file for checksum verification"))?;
    let actual_hash = hash_remote_file(&mut file, expected_bytes, cancel).await?;
    if actual_hash != expected_sha256 {
        return Err(integrity_error(format!(
            "remote file SHA-256 mismatch: expected {expected_sha256}, found {actual_hash}"
        ))
        .with_details(serde_json::json!({
            "expected_sha256": expected_sha256,
            "actual_sha256": actual_hash,
        })));
    }
    Ok(())
}

async fn hash_remote_file(
    file: &mut russh_sftp::client::fs::File,
    expected_bytes: u64,
    cancel: &mut Option<&mut oneshot::Receiver<()>>,
) -> SkeinResult<String> {
    let mut hasher = Sha256::new();
    let mut read_total = 0_u64;
    let mut buffer = vec![0_u8; VERIFY_CHUNK_MIN];
    loop {
        let read = cancellable(file.read(&mut buffer), cancel)
            .await?
            .map_err(sftp_io_error)?;
        if read == 0 {
            break;
        }
        read_total += read as u64;
        if read_total > expected_bytes {
            return Err(integrity_error(
                "remote file grew during checksum verification",
            ));
        }
        hasher.update(&buffer[..read]);
    }
    if read_total != expected_bytes {
        return Err(integrity_error(format!(
            "remote file size changed during verification: expected {expected_bytes}, found {read_total}"
        )));
    }
    Ok(hex::encode(hasher.finalize()))
}

async fn verify_local_file(
    path: &Path,
    expected_bytes: u64,
    expected_sha256: &str,
    mode: TransferVerifyMode,
    cancel: &mut Option<&mut oneshot::Receiver<()>>,
) -> SkeinResult<()> {
    let metadata = tokio::fs::metadata(path).await.map_err(local_io_error)?;
    if metadata.len() != expected_bytes {
        return Err(integrity_error(format!(
            "local file size mismatch: expected {expected_bytes} bytes, found {} bytes",
            metadata.len()
        )));
    }
    if mode == TransferVerifyMode::Size {
        return Ok(());
    }
    let mut file = tokio::fs::File::open(path).await.map_err(local_io_error)?;
    let mut hasher = Sha256::new();
    let mut read_total = 0_u64;
    let chunk_size = VERIFY_CHUNK_MIN.min(VERIFY_CHUNK_MAX);
    let mut buffer = vec![0_u8; chunk_size];
    loop {
        let read = cancellable(file.read(&mut buffer), cancel)
            .await?
            .map_err(local_io_error)?;
        if read == 0 {
            break;
        }
        read_total += read as u64;
        hasher.update(&buffer[..read]);
    }
    let actual_hash = hex::encode(hasher.finalize());
    if read_total != expected_bytes || actual_hash != expected_sha256 {
        return Err(integrity_error(format!(
            "local file SHA-256 mismatch: expected {expected_sha256}, found {actual_hash}"
        ))
        .with_details(serde_json::json!({
            "expected_sha256": expected_sha256,
            "actual_sha256": actual_hash,
            "expected_bytes": expected_bytes,
            "actual_bytes": read_total,
        })));
    }
    Ok(())
}

async fn install_remote_file(
    sftp: &SftpSession,
    staging_path: &str,
    final_path: &str,
    overwrite: bool,
) -> SkeinResult<()> {
    match sftp.posix_rename(staging_path, final_path).await {
        Ok(true) => Ok(()),
        Ok(false) => {
            if remote_exists(sftp, final_path).await? {
                if !overwrite {
                    return Err(SkeinError::conflict(format!(
                        "remote destination {final_path} already exists and overwrite is disabled"
                    )));
                }
                sftp.remove_file(final_path)
                    .await
                    .map_err(|error| map_sftp_error(error, "remove existing remote file"))?;
            }
            sftp.rename(staging_path, final_path)
                .await
                .map_err(|error| map_sftp_error(error, "rename remote staging file"))?;
            Ok(())
        }
        Err(error) => Err(map_sftp_error(error, "rename remote staging file")),
    }
}

async fn install_local_file(
    staging_path: &Path,
    final_path: &Path,
    overwrite: bool,
) -> SkeinResult<()> {
    if final_path.exists() {
        if !overwrite {
            return Err(SkeinError::conflict(format!(
                "local destination {} already exists and overwrite is disabled",
                final_path.display()
            )));
        }
        #[cfg(windows)]
        tokio::fs::remove_file(final_path)
            .await
            .map_err(local_io_error)?;
    }
    tokio::fs::rename(staging_path, final_path)
        .await
        .map_err(local_io_error)
}

pub fn validate_transfer_paths(local_path: &str, remote_path: &str) -> SkeinResult<()> {
    if local_path.trim().is_empty() {
        return Err(SkeinError::validation("local path must not be empty"));
    }
    if local_path.contains('\0') {
        return Err(SkeinError::validation(
            "local path must not contain NUL bytes",
        ));
    }
    validate_remote_path(remote_path)
}

pub fn validate_remote_path(remote_path: &str) -> SkeinResult<()> {
    if remote_path.trim().is_empty() {
        return Err(SkeinError::validation("remote path must not be empty"));
    }
    if remote_path.chars().count() > 4096
        || remote_path
            .chars()
            .any(|ch| ch == '\0' || (ch.is_control() && ch != '\t'))
    {
        return Err(SkeinError::validation(
            "remote path must be at most 4096 characters without control characters",
        ));
    }
    Ok(())
}

fn build_sftp_entry(directory: &str, name: String, metadata: &FileAttributes) -> SftpEntry {
    let kind = if metadata.file_type().is_dir() {
        SftpEntryType::Directory
    } else if metadata.file_type().is_file() {
        SftpEntryType::File
    } else if metadata.file_type().is_symlink() {
        SftpEntryType::Symlink
    } else {
        SftpEntryType::Other
    };
    let path = join_remote_path(directory, &name);
    let permissions = metadata.permissions;
    SftpEntry {
        name,
        kind,
        path,
        size: metadata.size,
        permissions,
        permissions_text: permissions.map(format_sftp_permissions),
        mtime: metadata
            .mtime
            .and_then(|seconds| chrono::DateTime::from_timestamp(i64::from(seconds), 0)),
        uid: metadata.uid,
        gid: metadata.gid,
    }
}

fn join_remote_path(directory: &str, name: &str) -> String {
    if directory.is_empty() || directory == "." {
        return name.to_owned();
    }
    if directory == "/" {
        return format!("/{name}");
    }
    if directory.ends_with('/') {
        format!("{directory}{name}")
    } else {
        format!("{directory}/{name}")
    }
}

fn format_sftp_permissions(mode: u32) -> String {
    let file_type = match mode & 0o170000 {
        0o040000 => 'd',
        0o060000 => 'b',
        0o020000 => 'c',
        0o010000 => 'p',
        0o120000 => 'l',
        0o140000 => 's',
        _ => '-',
    };
    let mut text = String::with_capacity(10);
    text.push(file_type);
    for shift in [6, 3, 0] {
        let bits = (mode >> shift) & 0o7;
        text.push(if bits & 0o4 != 0 { 'r' } else { '-' });
        text.push(if bits & 0o2 != 0 { 'w' } else { '-' });
        text.push(if bits & 0o1 != 0 { 'x' } else { '-' });
    }
    let mut chars: Vec<char> = text.chars().collect();
    if mode & 0o4000 != 0 {
        chars[3] = if mode & 0o100 != 0 { 's' } else { 'S' };
    }
    if mode & 0o2000 != 0 {
        chars[6] = if mode & 0o010 != 0 { 's' } else { 'S' };
    }
    if mode & 0o1000 != 0 {
        chars[9] = if mode & 0o001 != 0 { 't' } else { 'T' };
    }
    chars.into_iter().collect()
}

pub fn sort_and_limit_entries(
    mut entries: Vec<SftpEntry>,
    max_entries: u32,
) -> (Vec<SftpEntry>, bool) {
    entries.sort_by(|left, right| {
        let left_rank = u8::from(left.kind != SftpEntryType::Directory);
        let right_rank = u8::from(right.kind != SftpEntryType::Directory);
        left_rank
            .cmp(&right_rank)
            .then_with(|| left.name.to_lowercase().cmp(&right.name.to_lowercase()))
            .then_with(|| left.name.cmp(&right.name))
    });
    let limit = max_entries as usize;
    let truncated = entries.len() > limit;
    entries.truncate(limit);
    (entries, truncated)
}

async fn cancellable<F, T>(
    future: F,
    cancel: &mut Option<&mut oneshot::Receiver<()>>,
) -> SkeinResult<T>
where
    F: Future<Output = T>,
{
    match cancel {
        Some(receiver) => tokio::select! {
            biased;
            _ = &mut **receiver => Err(SkeinError::new(ErrorCode::Cancelled, "SFTP transfer cancelled")),
            result = future => Ok(result),
        },
        None => Ok(future.await),
    }
}

struct Throttle {
    rate_limit_bps: Option<u64>,
    started: Instant,
}

impl Throttle {
    fn new(rate_limit_bps: Option<u64>, started: Instant) -> Self {
        Self {
            rate_limit_bps,
            started,
        }
    }

    async fn wait(
        &mut self,
        bytes_sent: u64,
        cancel: &mut Option<&mut oneshot::Receiver<()>>,
    ) -> SkeinResult<()> {
        let Some(rate) = self.rate_limit_bps else {
            return Ok(());
        };
        if rate == 0 {
            return Ok(());
        }
        let target = Duration::from_secs_f64(bytes_sent as f64 / rate as f64);
        let elapsed = self.started.elapsed();
        if target > elapsed {
            cancellable(tokio::time::sleep(target - elapsed), cancel).await?;
        }
        Ok(())
    }
}

fn size_limit_error(actual: u64, max: u64) -> SkeinError {
    SkeinError::validation(format!(
        "transfer size {actual} bytes exceeds max_bytes limit {max}"
    ))
    .with_details(serde_json::json!({
        "actual_bytes": actual,
        "max_bytes": max,
    }))
}

fn integrity_error(message: impl Into<String>) -> SkeinError {
    SkeinError::new(ErrorCode::IntegrityMismatch, message)
}

fn local_io_error(error: std::io::Error) -> SkeinError {
    SkeinError::new(
        ErrorCode::Unavailable,
        format!("local file I/O error: {error}"),
    )
    .with_retryable(true)
}

fn sftp_io_error(error: std::io::Error) -> SkeinError {
    if error.kind() == std::io::ErrorKind::TimedOut {
        return SkeinError::new(ErrorCode::Timeout, "SFTP operation timed out")
            .with_retryable(true);
    }
    SkeinError::new(ErrorCode::Unavailable, format!("SFTP I/O error: {error}")).with_retryable(true)
}

pub fn map_sftp_error(error: SftpClientError, context: &str) -> SkeinError {
    match error {
        SftpClientError::Status(status) => {
            let code = match status.status_code {
                StatusCode::NoSuchFile => ErrorCode::NotFound,
                StatusCode::PermissionDenied => ErrorCode::PermissionDenied,
                StatusCode::OpUnsupported => ErrorCode::ProtocolUnsupported,
                StatusCode::NoConnection
                | StatusCode::ConnectionLost
                | StatusCode::Failure
                | StatusCode::BadMessage => ErrorCode::Unavailable,
                _ => ErrorCode::Unavailable,
            };
            SkeinError::new(code, format!("{context}: {}", status.error_message))
                .with_retryable(matches!(code, ErrorCode::Unavailable | ErrorCode::Timeout))
                .with_details(serde_json::json!({
                    "sftp_status_code": status.status_code as u8,
                }))
        }
        SftpClientError::Timeout => {
            SkeinError::new(ErrorCode::Timeout, format!("{context}: SFTP timeout"))
                .with_retryable(true)
        }
        SftpClientError::IO(message) => {
            SkeinError::new(ErrorCode::Unavailable, format!("{context}: {message}"))
                .with_retryable(true)
        }
        SftpClientError::Limited(message) => {
            SkeinError::new(ErrorCode::Unavailable, format!("{context}: {message}"))
                .with_retryable(false)
        }
        SftpClientError::UnexpectedPacket | SftpClientError::UnexpectedBehavior(_) => {
            SkeinError::new(
                ErrorCode::ProtocolUnsupported,
                format!("{context}: {error}"),
            )
        }
    }
}

#[cfg(test)]
mod list_tests {
    use super::*;

    fn entry(name: &str, kind: SftpEntryType) -> SftpEntry {
        SftpEntry {
            name: name.to_owned(),
            kind,
            path: join_remote_path("/home/user", name),
            size: Some(1),
            permissions: None,
            permissions_text: None,
            mtime: None,
            uid: None,
            gid: None,
        }
    }

    #[test]
    fn formats_permissions_and_joins_remote_paths() {
        assert_eq!(format_sftp_permissions(0o040755), "drwxr-xr-x");
        assert_eq!(format_sftp_permissions(0o100640), "-rw-r-----");
        assert_eq!(format_sftp_permissions(0o104755), "-rwsr-xr-x");
        assert_eq!(format_sftp_permissions(0o41777), "drwxrwxrwt");
        assert_eq!(join_remote_path("/", "etc"), "/etc");
        assert_eq!(
            join_remote_path("/home/user", "notes.txt"),
            "/home/user/notes.txt"
        );
        assert_eq!(
            join_remote_path("/home/user/", "notes.txt"),
            "/home/user/notes.txt"
        );
    }

    #[test]
    fn sorts_directories_first_and_truncates_deterministically() {
        let entries = vec![
            entry("zeta.txt", SftpEntryType::File),
            entry("Beta", SftpEntryType::Directory),
            entry("alpha.txt", SftpEntryType::File),
            entry("alpha", SftpEntryType::Directory),
        ];
        let (sorted, truncated) = sort_and_limit_entries(entries.clone(), 3);
        assert!(truncated);
        let names: Vec<&str> = sorted.iter().map(|item| item.name.as_str()).collect();
        assert_eq!(names, vec!["alpha", "Beta", "alpha.txt"]);

        let (all, truncated) = sort_and_limit_entries(entries, 10);
        assert!(!truncated);
        assert_eq!(all.len(), 4);
        assert_eq!(all[3].name, "zeta.txt");
    }
}

#[cfg(test)]
mod transfer_tests {
    use std::collections::HashMap;
    use std::future::Future;
    use std::sync::{Arc, Mutex};

    use russh_sftp::protocol::{
        Attrs, Data, FileAttributes, Handle, OpenFlags, SftpHandle, SftpString, Status, StatusCode,
    };
    use russh_sftp::server::{Handler, StatusReply};
    use tokio::io::duplex;

    use super::*;

    #[derive(Default)]
    struct MemorySftpState {
        files: HashMap<String, Vec<u8>>,
        read_requests: usize,
        read_opens: usize,
        write_request_sizes: Vec<usize>,
    }

    struct MemorySftp {
        state: Arc<Mutex<MemorySftpState>>,
    }

    impl MemorySftp {
        fn new(state: Arc<Mutex<MemorySftpState>>) -> Self {
            Self { state }
        }

        fn ok(id: u32) -> Result<Status, StatusReply> {
            Ok(Status {
                id,
                status_code: StatusCode::Ok,
                error_message: String::new(),
                language_tag: "en-US".to_owned(),
            })
        }

        fn attrs(id: u32, state: &MemorySftpState, path: &str) -> Result<Attrs, StatusReply> {
            let Some(data) = state.files.get(path) else {
                return Err(StatusReply::new(StatusCode::NoSuchFile));
            };
            let attrs = FileAttributes {
                size: Some(data.len() as u64),
                permissions: Some(0o100644),
                ..FileAttributes::default()
            };
            Ok(Attrs { id, attrs })
        }
    }

    fn path_string(path: SftpString) -> Result<String, StatusReply> {
        String::from_utf8(path.into_bytes()).map_err(|_| StatusReply::new(StatusCode::NoSuchFile))
    }

    impl Handler for MemorySftp {
        type Error = StatusReply;

        fn unimplemented(&self) -> Self::Error {
            StatusReply::new(StatusCode::OpUnsupported)
        }

        fn open(
            &mut self,
            id: u32,
            filename: SftpString,
            pflags: OpenFlags,
            _attrs: FileAttributes,
        ) -> impl Future<Output = Result<Handle, StatusReply>> + Send {
            let state = Arc::clone(&self.state);
            async move {
                let path = path_string(filename)?;
                let mut guard = state
                    .lock()
                    .map_err(|_| StatusReply::new(StatusCode::Failure))?;
                if pflags.contains(OpenFlags::READ) {
                    guard.read_opens += 1;
                }
                if pflags.contains(OpenFlags::CREATE) {
                    let file = guard.files.entry(path.clone()).or_default();
                    if pflags.contains(OpenFlags::TRUNCATE) {
                        file.clear();
                    }
                } else if !guard.files.contains_key(&path) {
                    return Err(StatusReply::new(StatusCode::NoSuchFile));
                }
                Ok(Handle {
                    id,
                    handle: SftpHandle::from(path.as_bytes()),
                })
            }
        }

        async fn close(&mut self, id: u32, _handle: SftpHandle) -> Result<Status, StatusReply> {
            Self::ok(id)
        }

        fn read(
            &mut self,
            id: u32,
            handle: SftpHandle,
            offset: u64,
            len: u32,
        ) -> impl Future<Output = Result<Data, StatusReply>> + Send {
            let state = Arc::clone(&self.state);
            async move {
                let path = String::from_utf8(handle.as_bytes().to_vec())
                    .map_err(|_| StatusReply::new(StatusCode::Failure))?;
                let mut guard = state
                    .lock()
                    .map_err(|_| StatusReply::new(StatusCode::Failure))?;
                guard.read_requests += 1;
                let file = guard
                    .files
                    .get(&path)
                    .ok_or_else(|| StatusReply::new(StatusCode::NoSuchFile))?;
                let start = usize::try_from(offset).unwrap_or(usize::MAX);
                if start >= file.len() {
                    return Err(StatusReply::new(StatusCode::Eof));
                }
                let end = start.saturating_add(len as usize).min(file.len());
                Ok(Data {
                    id,
                    data: file[start..end].to_vec(),
                })
            }
        }

        fn write(
            &mut self,
            id: u32,
            handle: SftpHandle,
            offset: u64,
            data: Vec<u8>,
        ) -> impl Future<Output = Result<Status, StatusReply>> + Send {
            let state = Arc::clone(&self.state);
            async move {
                let path = String::from_utf8(handle.as_bytes().to_vec())
                    .map_err(|_| StatusReply::new(StatusCode::Failure))?;
                let mut guard = state
                    .lock()
                    .map_err(|_| StatusReply::new(StatusCode::Failure))?;
                guard.write_request_sizes.push(data.len());
                let file = guard.files.entry(path).or_default();
                let start = usize::try_from(offset).unwrap_or(usize::MAX);
                if start == usize::MAX {
                    return Err(StatusReply::new(StatusCode::Failure));
                }
                let end = start
                    .checked_add(data.len())
                    .ok_or_else(|| StatusReply::new(StatusCode::Failure))?;
                if file.len() < end {
                    file.resize(end, 0);
                }
                file[start..end].copy_from_slice(&data);
                drop(guard);
                Self::ok(id)
            }
        }

        fn stat(
            &mut self,
            id: u32,
            path: SftpString,
        ) -> impl Future<Output = Result<Attrs, StatusReply>> + Send {
            let state = Arc::clone(&self.state);
            async move {
                let path = path_string(path)?;
                let guard = state
                    .lock()
                    .map_err(|_| StatusReply::new(StatusCode::Failure))?;
                Self::attrs(id, &guard, &path)
            }
        }

        fn rename(
            &mut self,
            id: u32,
            oldpath: SftpString,
            newpath: SftpString,
        ) -> impl Future<Output = Result<Status, StatusReply>> + Send {
            let state = Arc::clone(&self.state);
            async move {
                let oldpath = path_string(oldpath)?;
                let newpath = path_string(newpath)?;
                let mut guard = state
                    .lock()
                    .map_err(|_| StatusReply::new(StatusCode::Failure))?;
                let Some(data) = guard.files.remove(&oldpath) else {
                    return Err(StatusReply::new(StatusCode::NoSuchFile));
                };
                guard.files.insert(newpath, data);
                drop(guard);
                Self::ok(id)
            }
        }

        fn remove(
            &mut self,
            id: u32,
            filename: SftpString,
        ) -> impl Future<Output = Result<Status, StatusReply>> + Send {
            let state = Arc::clone(&self.state);
            async move {
                let path = path_string(filename)?;
                let mut guard = state
                    .lock()
                    .map_err(|_| StatusReply::new(StatusCode::Failure))?;
                guard.files.remove(&path);
                drop(guard);
                Self::ok(id)
            }
        }
    }

    fn test_payload(bytes: usize) -> Vec<u8> {
        (0..bytes).map(|index| (index % 251) as u8).collect()
    }

    fn tuned_session_config() -> SftpSessionConfig {
        SftpSessionConfig {
            max_write_packet_len: 128 * 1024,
            max_concurrent_writes: 32,
            request_timeout_secs: 45,
            ..SftpSessionConfig::default()
        }
    }

    #[test]
    fn default_session_config_matches_russh_sftp_defaults() {
        let config = SftpSessionConfig::default();
        assert_eq!(config.max_packet_len, 256 * 1024);
        assert_eq!(config.max_concurrent_reads, 16);
        assert_eq!(config.max_concurrent_writes, 16);
        assert_eq!(config.max_write_packet_len, 32 * 1024);
        assert_eq!(config.request_timeout_secs, 10);

        let mapped: russh_sftp::client::Config = tuned_session_config().into();
        assert_eq!(mapped.max_write_packet_len, 128 * 1024);
        assert_eq!(mapped.max_concurrent_writes, 32);
        assert_eq!(mapped.request_timeout_secs, 45);
    }

    #[tokio::test]
    async fn size_verified_upload_uses_large_write_packets_without_readback() {
        let directory = tempfile::tempdir().unwrap();
        let source = directory.path().join("skein-server");
        let payload = test_payload(768 * 1024);
        std::fs::write(&source, &payload).unwrap();

        let state = Arc::new(Mutex::new(MemorySftpState::default()));
        let (client, server) = duplex(512 * 1024);
        russh_sftp::server::run(server, MemorySftp::new(Arc::clone(&state))).await;

        let options = SftpTransferOptions {
            chunk_size_bytes: 256 * 1024,
            max_bytes: 4 * 1024 * 1024,
            verify: TransferVerifyMode::Size,
            resume: false,
            overwrite: true,
            rate_limit_bps: None,
        };
        let mut progress = |_transferred: u64, _total: u64| {};
        let outcome = sftp_put_on_stream(
            client,
            source.to_str().unwrap(),
            "/home/deploy/.local/bin/skein-server",
            options,
            tuned_session_config(),
            None,
            &mut progress,
        )
        .await
        .unwrap();

        let guard = state.lock().unwrap();
        assert_eq!(outcome.verified_by, TransferVerifyMode::Size);
        assert_eq!(outcome.sha256.len(), 64);
        assert_eq!(
            guard.files.get("/home/deploy/.local/bin/skein-server"),
            Some(&payload)
        );
        assert_eq!(
            guard.read_requests, 0,
            "size verification must not read the remote file back"
        );
        assert_eq!(
            guard.read_opens, 0,
            "size verification must not open a remote read handle"
        );
        assert!(
            guard
                .write_request_sizes
                .iter()
                .all(|size| *size <= 128 * 1024)
        );
        assert!(
            guard
                .write_request_sizes
                .iter()
                .any(|size| *size > 32 * 1024),
            "tuned session should use write packets larger than the 32 KiB default: {:?}",
            guard.write_request_sizes
        );
    }

    #[tokio::test]
    async fn sha256_verified_upload_still_reads_back_for_compatibility() {
        let directory = tempfile::tempdir().unwrap();
        let source = directory.path().join("artifact.bin");
        let payload = test_payload(192 * 1024);
        std::fs::write(&source, &payload).unwrap();

        let state = Arc::new(Mutex::new(MemorySftpState::default()));
        let (client, server) = duplex(512 * 1024);
        russh_sftp::server::run(server, MemorySftp::new(Arc::clone(&state))).await;

        let options = SftpTransferOptions {
            chunk_size_bytes: 64 * 1024,
            max_bytes: 4 * 1024 * 1024,
            verify: TransferVerifyMode::Sha256,
            resume: false,
            overwrite: true,
            rate_limit_bps: None,
        };
        let mut progress = |_transferred: u64, _total: u64| {};
        let outcome = sftp_put_on_stream(
            client,
            source.to_str().unwrap(),
            "/tmp/artifact.bin",
            options,
            SftpSessionConfig::default(),
            None,
            &mut progress,
        )
        .await
        .unwrap();

        let guard = state.lock().unwrap();
        assert_eq!(outcome.verified_by, TransferVerifyMode::Sha256);
        assert_eq!(guard.files.get("/tmp/artifact.bin"), Some(&payload));
        assert!(
            guard.read_requests > 0,
            "sha256 verification keeps reading back the remote file"
        );
    }

    #[test]
    fn remote_path_prefixes_cover_absolute_and_relative_trees() {
        assert_eq!(
            remote_path_prefixes("/home/deploy/releases/app"),
            vec![
                "/home",
                "/home/deploy",
                "/home/deploy/releases",
                "/home/deploy/releases/app"
            ]
        );
        assert_eq!(
            remote_path_prefixes("uploads/2026/a"),
            vec!["uploads", "uploads/2026", "uploads/2026/a"]
        );
        assert!(remote_path_prefixes(".").is_empty());
        assert_eq!(remote_path_prefixes("/"), vec!["/"]);
    }
}
