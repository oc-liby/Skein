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
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt};
use tokio::sync::oneshot;

const PREFIX_READ_CHUNK: usize = 64 * 1024;
const VERIFY_CHUNK_MIN: usize = 64 * 1024;
const VERIFY_CHUNK_MAX: usize = 1024 * 1024;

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

pub async fn sftp_put(
    channel: Channel<Msg>,
    local_path: &str,
    remote_path: &str,
    options: SftpTransferOptions,
    mut cancel: Option<&mut oneshot::Receiver<()>>,
    on_progress: &mut (dyn FnMut(u64, u64) + Send),
) -> SkeinResult<SftpTransferOutcome> {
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

    let sftp = open_session(channel).await?;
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
    SftpSession::new(channel.into_stream())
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
