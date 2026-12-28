//! Crash-safe HTTP transport for a single resource.

use std::sync::Mutex;
use std::{
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use futures_util::StreamExt;
use reqwest::{header, StatusCode, Url};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt};
use tokio_util::sync::CancellationToken;

use crate::{
    api::ResolvedLocator,
    domain::{CoreError, ErrorCode, ResourceCheckpoint, Result, RetryPolicy},
};

mod parallel;

/// Borrowed cancellation and rate controls for a single resource transfer.
pub(crate) struct TransferOptions<'a> {
    pub cancel: &'a CancellationToken,
    pub rate_limit: Option<u64>,
    pub budget: Option<&'a RateBudget>,
}

/// Per-resource range parallelism within the service's shared connection limit.
#[derive(Clone, Copy)]
pub(crate) struct TransferConcurrency<'a> {
    pub connections: &'a tokio::sync::Semaphore,
    pub threads: u16,
}

/// Shared across all current and resumed jobs bearing one immutable batch ID.
pub(crate) struct RateBudget {
    rate: u64,
    next: Mutex<tokio::time::Instant>,
}
impl RateBudget {
    pub(crate) fn new(rate: u64) -> Self {
        Self {
            rate: rate.max(1),
            next: Mutex::new(tokio::time::Instant::now()),
        }
    }
    async fn ready(&self, cancel: &CancellationToken) -> Result<()> {
        loop {
            let target = *self.next.lock().unwrap();
            if target <= tokio::time::Instant::now() {
                return Ok(());
            }
            tokio::select! {
                _ = cancel.cancelled() => return Err(cancelled()),
                _ = tokio::time::sleep_until(target) => {}
            }
            // Other in-flight resources can extend the batch debt while waiting.
        }
    }
    fn charge(&self, bytes: u64) -> tokio::time::Instant {
        // These bytes have already arrived. Charge them even when cancellation
        // was requested by the progress callback, and retain the debt on pause.
        let mut next = self.next.lock().unwrap();
        let duration = Duration::from_secs(bytes / self.rate).saturating_add(Duration::from_nanos(
            (u128::from(bytes % self.rate) * 1_000_000_000 / u128::from(self.rate)) as u64,
        ));
        let target = (*next).max(tokio::time::Instant::now()) + duration;
        *next = target;
        target
    }

    async fn wait(&self, bytes: u64, cancel: &CancellationToken) -> Result<()> {
        let target = self.charge(bytes);
        tokio::select! {
            _=cancel.cancelled()=>Err(cancelled()),
            _=tokio::time::sleep_until(target)=>Ok(())
        }
    }
}

const CHECKPOINT_BYTES: u64 = 8 * 1024 * 1024;
const CHECKPOINT_INTERVAL: Duration = Duration::from_secs(2);
const PROGRESS_INTERVAL: Duration = Duration::from_millis(200);
const MAX_REDIRECTS: usize = 5;
const BUFFER_SIZE: usize = 128 * 1024;

/// A resource whose retained bytes have been reconciled with its owned file.
/// Holding the checkpoint borrow prevents it being changed before transfer.
pub(crate) struct PreparedResource<'a> {
    path: &'a Path,
    sidecar: PathBuf,
    checkpoint: &'a mut ResourceCheckpoint,
}

/// Validate all retained resources before a worker projects aggregate progress.
/// The adjacent sidecar remains the only durable byte-offset authority.
pub(crate) async fn prepare_resource<'a>(
    locator: &ResolvedLocator,
    path: &'a Path,
    checkpoint: &'a mut ResourceCheckpoint,
    cancel: &CancellationToken,
) -> Result<PreparedResource<'a>> {
    if cancel.is_cancelled() {
        return Err(cancelled());
    }
    if !allowed_redirect(locator, &locator.url) {
        return Err(CoreError::new(
            ErrorCode::Transport,
            "resource URL origin rejected",
        ));
    }
    let parent = path
        .parent()
        .ok_or_else(|| CoreError::new(ErrorCode::InvalidInput, "resource path has no parent"))?;
    tokio::fs::create_dir_all(parent)
        .await
        .map_err(CoreError::io)?;
    crate::state::reject_symlink(path)?;
    let sidecar = checkpoint_path(path);
    crate::state::reject_symlink(&sidecar)?;

    reconcile(path, &sidecar, checkpoint, cancel).await?;
    if !checkpoint.complete
        && checkpoint.durable_bytes > 0
        && !checkpoint
            .strong_etag
            .as_deref()
            .is_some_and(is_strong_etag)
    {
        reset_resource(path, checkpoint).await?;
        persist(&sidecar, checkpoint).await?;
    }
    Ok(PreparedResource {
        path,
        sidecar,
        checkpoint,
    })
}

impl PreparedResource<'_> {
    pub(crate) fn retained_progress(&self, locator: &ResolvedLocator) -> (u64, Option<u64>) {
        let bytes = self.checkpoint.durable_bytes;
        let total = self.checkpoint.expected_total.or(locator.expected_size);
        (bytes, total.filter(|total| *total >= bytes))
    }

    pub(crate) async fn transfer(
        &mut self,
        client: &reqwest::Client,
        locator: &ResolvedLocator,
        options: TransferOptions<'_>,
        policy: &RetryPolicy,
        concurrency: Option<TransferConcurrency<'_>>,
        progress: impl Fn((u64, Option<u64>)) + Send + Sync,
    ) -> Result<()> {
        let cancel = options.cancel;
        if cancel.is_cancelled() {
            return Err(cancelled());
        }
        if !allowed_redirect(locator, &locator.url) {
            return Err(CoreError::new(
                ErrorCode::Transport,
                "resource URL origin rejected",
            ));
        }
        if self.checkpoint.complete {
            return Ok(());
        }
        let attempts = policy.attempts.max(1);
        let connections = concurrency.map(|limit| limit.connections);
        let mut parallel = concurrency
            .filter(|limit| limit.threads > 1)
            .map(|limit| parallel::Transfer::new(client, locator, &options, limit));
        for attempt in 0..attempts {
            if cancel.is_cancelled() {
                checkpoint_resource(self.path, &self.sidecar, self.checkpoint).await?;
                return Err(cancelled());
            }
            let result = async {
                let mut initial = None;
                if let Some(candidate) = &mut parallel {
                    match candidate.probe(self.checkpoint).await? {
                        parallel::Probe::Ready => {
                            return candidate
                                .stream(self.path, &self.sidecar, self.checkpoint, &progress)
                                .await;
                        }
                        parallel::Probe::Serial(response) => initial = response,
                    }
                    parallel = None;
                }
                stream_once(
                    client,
                    locator,
                    self,
                    &options,
                    connections,
                    initial,
                    &progress,
                )
                .await
            }
            .await;
            match result {
                Ok(()) => return Ok(()),
                Err(failure) if failure.retryable && attempt + 1 < attempts => {
                    checkpoint_resource(self.path, &self.sidecar, self.checkpoint).await?;
                    let delay = retry_delay(policy, attempt, failure.retry_after);
                    tokio::select! {
                        _ = cancel.cancelled() => return Err(cancelled()),
                        _ = tokio::time::sleep(delay) => {}
                    }
                }
                Err(failure) => {
                    checkpoint_resource(self.path, &self.sidecar, self.checkpoint).await?;
                    if failure.retryable {
                        return Err(CoreError::new(
                            ErrorCode::RetryExhausted,
                            "resource transfer retries exhausted",
                        ));
                    }
                    return Err(failure.error);
                }
            }
        }
        Err(CoreError::new(
            ErrorCode::RetryExhausted,
            "resource transfer retries exhausted",
        ))
    }
}

// Presentation only; a HEAD response never establishes resume proof.
pub(crate) async fn probe_resource_size(
    client: &reqwest::Client,
    locator: &ResolvedLocator,
) -> Option<u64> {
    if !allowed_redirect(locator, &locator.url) {
        return None;
    }
    let response = media_request(client.head(locator.url.clone()), locator)
        .send()
        .await
        .ok()?;
    if response.status() != StatusCode::OK
        || response.url().origin() != locator.url.origin()
        || !identity_encoded(&response)
    {
        return None;
    }
    response
        .headers()
        .get(header::CONTENT_LENGTH)?
        .to_str()
        .ok()?
        .parse()
        .ok()
}

#[cfg(test)]
async fn transfer(
    client: &reqwest::Client,
    locator: &ResolvedLocator,
    path: &Path,
    checkpoint: &mut ResourceCheckpoint,
    options: TransferOptions<'_>,
    policy: &RetryPolicy,
    progress: impl Fn((u64, Option<u64>)) + Send + Sync,
) -> Result<()> {
    prepare_resource(locator, path, checkpoint, options.cancel)
        .await?
        .transfer(client, locator, options, policy, None, progress)
        .await
}

/// Load the bounded resource sidecar. `prepare_resource` reconciles it with the
/// owned file before trusting any byte offset.
pub(crate) fn load_checkpoint(path: &Path) -> Result<ResourceCheckpoint> {
    let sidecar = checkpoint_path(path);
    match std::fs::symlink_metadata(&sidecar) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            Ok(ResourceCheckpoint::default())
        }
        Err(error) => Err(CoreError::io(error)),
        Ok(metadata) if metadata.file_type().is_symlink() || !metadata.is_file() => {
            Err(CoreError::new(
                ErrorCode::Conflict,
                "checkpoint sidecar is not a regular file",
            ))
        }
        Ok(metadata) if metadata.len() > 16 * 1024 => Err(CoreError::new(
            ErrorCode::Corruption,
            "checkpoint sidecar too large",
        )),
        Ok(_) => serde_json::from_slice(&std::fs::read(sidecar).map_err(CoreError::io)?)
            .map_err(|_| CoreError::new(ErrorCode::Corruption, "checkpoint sidecar is invalid")),
    }
}

/// Reuse only complete, digest-proven inputs without reacquiring a remote URL.
/// This read-only check never repairs or truncates retained recovery data.
pub(crate) async fn completed_resource(
    path: &Path,
    cancel: &CancellationToken,
) -> Result<Option<u64>> {
    let checkpoint = load_checkpoint(path)?;
    if !checkpoint.complete {
        return Ok(None);
    }
    crate::state::reject_symlink(path)?;
    let (size, digest) = digest_file(path, cancel).await?;
    if size == 0
        || size != checkpoint.durable_bytes
        || checkpoint.expected_total != Some(size)
        || checkpoint.sha256.as_deref() != Some(digest.as_str())
    {
        return Err(CoreError::new(
            ErrorCode::Corruption,
            "completed resource verification failed",
        ));
    }
    Ok(Some(size))
}

async fn reconcile(
    path: &Path,
    sidecar: &Path,
    checkpoint: &mut ResourceCheckpoint,
    cancel: &CancellationToken,
) -> Result<()> {
    let metadata = match tokio::fs::symlink_metadata(path).await {
        Ok(metadata) if metadata.file_type().is_symlink() || !metadata.is_file() => {
            return Err(CoreError::new(
                ErrorCode::Conflict,
                "resource path is not a regular file",
            ));
        }
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            if checkpoint.durable_bytes != 0 || checkpoint.complete {
                *checkpoint = ResourceCheckpoint::default();
                persist(sidecar, checkpoint).await?;
            }
            return Ok(());
        }
        Err(error) => return Err(CoreError::io(error)),
    };
    if metadata.len() < checkpoint.durable_bytes {
        *checkpoint = ResourceCheckpoint::default();
        let file = tokio::fs::OpenOptions::new()
            .write(true)
            .open(path)
            .await
            .map_err(CoreError::io)?;
        file.set_len(0).await.map_err(CoreError::io)?;
        file.sync_all().await.map_err(CoreError::io)?;
        persist(sidecar, checkpoint).await?;
        return Ok(());
    }
    if metadata.len() > checkpoint.durable_bytes {
        let file = tokio::fs::OpenOptions::new()
            .write(true)
            .open(path)
            .await
            .map_err(CoreError::io)?;
        file.set_len(checkpoint.durable_bytes)
            .await
            .map_err(CoreError::io)?;
        file.sync_all().await.map_err(CoreError::io)?;
    }
    if checkpoint.durable_bytes == 0 {
        if checkpoint.complete || checkpoint.sha256.is_some() {
            *checkpoint = ResourceCheckpoint::default();
            persist(sidecar, checkpoint).await?;
        }
        return Ok(());
    }
    if checkpoint.sha256.is_none() {
        reset_resource(path, checkpoint).await?;
        persist(sidecar, checkpoint).await?;
        return Ok(());
    }
    let (_, digest) = digest_file(path, cancel).await?;
    if checkpoint.sha256.as_deref() != Some(digest.as_str())
        || checkpoint.complete && checkpoint.expected_total != Some(checkpoint.durable_bytes)
        || checkpoint
            .expected_total
            .is_some_and(|total| checkpoint.durable_bytes > total)
    {
        reset_resource(path, checkpoint).await?;
        persist(sidecar, checkpoint).await?;
    }
    Ok(())
}

async fn stream_once(
    client: &reqwest::Client,
    locator: &ResolvedLocator,
    resource: &mut PreparedResource<'_>,
    options: &TransferOptions<'_>,
    connections: Option<&tokio::sync::Semaphore>,
    mut initial: Option<OpenResponse<'_>>,
    progress: &(impl Fn((u64, Option<u64>)) + Send + Sync),
) -> std::result::Result<(), TransferFailure> {
    let path = resource.path;
    let sidecar = resource.sidecar.as_path();
    let checkpoint = &mut *resource.checkpoint;
    let cancel = options.cancel;
    let rate_limit = options.rate_limit;
    let mut restarted = false;
    loop {
        if cancel.is_cancelled() {
            return Err(TransferFailure::fatal(cancelled()));
        }
        let offset = checkpoint.durable_bytes;
        let (range, if_range) = if offset > 0 {
            let Some(etag) = checkpoint.strong_etag.as_deref() else {
                reset_resource(path, checkpoint)
                    .await
                    .map_err(TransferFailure::fatal)?;
                persist(sidecar, checkpoint)
                    .await
                    .map_err(TransferFailure::fatal)?;
                progress((0, locator.expected_size));
                continue;
            };
            (Some(format!("bytes={offset}-")), Some(etag))
        } else {
            (None, None)
        };
        let (response, permit) = match initial.take() {
            Some(response) => response,
            None => {
                resource_response(
                    client,
                    locator,
                    range.as_deref(),
                    if_range,
                    connections,
                    cancel,
                )
                .await?
            }
        };
        let status = checked_response(&response)?;
        let etag = strong_etag(response.headers());
        if status == StatusCode::RANGE_NOT_SATISFIABLE {
            let total = unsatisfied_total(response.headers());
            let (length, digest) = digest_file(path, cancel)
                .await
                .map_err(TransferFailure::fatal)?;
            if offset > 0
                && length == offset
                && total == Some(offset)
                && checkpoint.expected_total.is_none_or(|n| n == offset)
                && checkpoint
                    .strong_etag
                    .as_deref()
                    .is_some_and(is_strong_etag)
                && etag == checkpoint.strong_etag.as_deref()
                && checkpoint.sha256.as_deref() == Some(digest.as_str())
            {
                checkpoint.expected_total = Some(offset);
                checkpoint.sha256 = Some(digest);
                checkpoint.complete = true;
                persist(sidecar, checkpoint)
                    .await
                    .map_err(TransferFailure::fatal)?;
                progress((offset, Some(offset)));
                return Ok(());
            }
            return Err(TransferFailure::fatal(CoreError::new(
                ErrorCode::RepresentationChanged,
                "resource range cannot be validated",
            )));
        }
        if status != StatusCode::OK && status != StatusCode::PARTIAL_CONTENT {
            return Err(TransferFailure::fatal(CoreError::new(
                ErrorCode::Transport,
                "resource request was rejected",
            )));
        }

        let resumed = offset > 0 && status == StatusCode::PARTIAL_CONTENT;
        let mut start_at = offset;
        if status == StatusCode::PARTIAL_CONTENT {
            let range = content_range(response.headers()).ok_or_else(|| {
                TransferFailure::fatal(CoreError::new(
                    ErrorCode::Transport,
                    "resource range response is malformed",
                ))
            })?;
            let Some(total) = range.2 else {
                return Err(TransferFailure::fatal(CoreError::new(
                    ErrorCode::Transport,
                    "resource range total is missing",
                )));
            };
            if range.0 != offset || range.1 < range.0 || range.1.checked_add(1) != Some(total) {
                return Err(TransferFailure::fatal(CoreError::new(
                    ErrorCode::Transport,
                    "resource range response does not match request",
                )));
            }
            let expected_range_length = range.1 - range.0 + 1;
            if response
                .content_length()
                .is_some_and(|length| length != expected_range_length)
            {
                return Err(TransferFailure::fatal(CoreError::new(
                    ErrorCode::Transport,
                    "resource range length is inconsistent",
                )));
            }
            if offset > 0
                && (checkpoint.strong_etag.is_none() || etag != checkpoint.strong_etag.as_deref())
            {
                if restarted {
                    return Err(TransferFailure::fatal(CoreError::new(
                        ErrorCode::RepresentationChanged,
                        "resource validator changed",
                    )));
                }
                reset_resource(path, checkpoint)
                    .await
                    .map_err(TransferFailure::fatal)?;
                persist(sidecar, checkpoint)
                    .await
                    .map_err(TransferFailure::fatal)?;
                progress((0, locator.expected_size));
                restarted = true;
                continue;
            }
            if checkpoint
                .expected_total
                .is_some_and(|saved| saved != total)
                || locator
                    .expected_size
                    .is_some_and(|expected| expected != total)
            {
                if offset == 0 || restarted {
                    return Err(TransferFailure::fatal(CoreError::new(
                        ErrorCode::RepresentationChanged,
                        "resource length changed",
                    )));
                }
                reset_resource(path, checkpoint)
                    .await
                    .map_err(TransferFailure::fatal)?;
                persist(sidecar, checkpoint)
                    .await
                    .map_err(TransferFailure::fatal)?;
                progress((0, locator.expected_size));
                restarted = true;
                continue;
            }
            checkpoint.expected_total = Some(total);
        } else if offset > 0 {
            // A server ignored Range or If-Range: this body is a full replacement.
            start_at = 0;
            reset_resource(path, checkpoint)
                .await
                .map_err(TransferFailure::fatal)?;
            checkpoint.expected_total = response.content_length().or(locator.expected_size);
            checkpoint.strong_etag = etag.map(str::to_owned);
            persist(sidecar, checkpoint)
                .await
                .map_err(TransferFailure::fatal)?;
        } else {
            checkpoint.expected_total = response.content_length().or(locator.expected_size);
        }
        if let Some(remote_etag) = etag {
            checkpoint.strong_etag = Some(remote_etag.to_owned());
        } else if !resumed {
            checkpoint.strong_etag = None;
        }
        if let Some(expected) = locator.expected_size {
            if checkpoint
                .expected_total
                .is_some_and(|total| total != expected)
            {
                return Err(TransferFailure::fatal(CoreError::new(
                    ErrorCode::RepresentationChanged,
                    "resource length changed",
                )));
            }
            checkpoint.expected_total = Some(expected);
        }
        let mut hasher = if resumed {
            hash_prefix(path, cancel)
                .await
                .map_err(TransferFailure::fatal)?
        } else {
            Sha256::new()
        };
        let mut file = tokio::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(path)
            .await
            .map_err(|error| TransferFailure::fatal(CoreError::io(error)))?;
        if !resumed {
            file.set_len(0)
                .await
                .map_err(|error| TransferFailure::fatal(CoreError::io(error)))?;
            checkpoint.durable_bytes = 0;
            checkpoint.sha256 = Some(format!("{:x}", Sha256::new().finalize()));
            checkpoint.complete = false;
            file.sync_all()
                .await
                .map_err(|error| TransferFailure::fatal(CoreError::io(error)))?;
            persist(sidecar, checkpoint)
                .await
                .map_err(TransferFailure::fatal)?;
        } else {
            file.seek(std::io::SeekFrom::Start(start_at))
                .await
                .map_err(|error| TransferFailure::fatal(CoreError::io(error)))?;
        }
        // Accepted headers can reveal a total or invalidate retained bytes.
        let total = checkpoint.expected_total;
        progress((start_at, total));
        let mut current = start_at;
        let mut last_reported = start_at;
        let mut last_progress_at: Option<Instant> = None;
        let mut last_checkpoint = Instant::now();
        let download_started = Instant::now();
        let mut stream = response.bytes_stream();
        let failure = loop {
            if let Some(budget) = options.budget {
                if let Err(error) = budget.ready(cancel).await {
                    drop(stream);
                    drop(permit);
                    flush_stream_progress(&file, sidecar, checkpoint, current, &hasher)
                        .await
                        .map_err(TransferFailure::fatal)?;
                    if last_reported != current {
                        progress((current, total));
                    }
                    return Err(TransferFailure::fatal(error));
                }
            }
            let next = tokio::select! {
                _ = cancel.cancelled() => {
                    drop(stream);
                    drop(permit);
                    flush_stream_progress(&file, sidecar, checkpoint, current, &hasher).await.map_err(TransferFailure::fatal)?;
                    if last_reported != current {
                        progress((current, total));
                    }
                    return Err(TransferFailure::fatal(cancelled()));
                }
                chunk = stream.next() => chunk,
            };
            let bytes = match next {
                Some(Ok(bytes)) => bytes,
                Some(Err(_)) => break Some(("resource stream interrupted", true)),
                None if total.is_some_and(|total| current < total) => {
                    break Some(("resource ended before expected length", true));
                }
                None => break None,
            };
            let Some(end) = current
                .checked_add(bytes.len() as u64)
                .filter(|end| total.is_none_or(|total| *end <= total))
            else {
                break Some(("resource exceeded expected length", false));
            };
            file.write_all(&bytes)
                .await
                .map_err(|error| TransferFailure::fatal(CoreError::io(error)))?;
            hasher.update(&bytes);
            current = end;
            if last_reported != current
                && last_progress_at.is_none_or(|last| last.elapsed() >= PROGRESS_INTERVAL)
            {
                progress((current, total));
                last_reported = current;
                last_progress_at = Some(Instant::now());
            }
            if let Some(budget) = options.budget {
                if let Err(error) = budget.wait(bytes.len() as u64, cancel).await {
                    drop(stream);
                    drop(permit);
                    flush_stream_progress(&file, sidecar, checkpoint, current, &hasher)
                        .await
                        .map_err(TransferFailure::fatal)?;
                    if last_reported != current {
                        progress((current, total));
                    }
                    return Err(TransferFailure::fatal(error));
                }
            }
            if let Some(limit) = rate_limit.filter(|limit| *limit > 0) {
                let received = current - start_at;
                let fractional_nanos =
                    ((u128::from(received % limit) * 1_000_000_000) / u128::from(limit)) as u64;
                let target = Duration::from_secs(received / limit)
                    .saturating_add(Duration::from_nanos(fractional_nanos));
                let wait = target.saturating_sub(download_started.elapsed());
                if !wait.is_zero() {
                    tokio::select! {
                        _ = cancel.cancelled() => {
                            drop(stream);
                            drop(permit);
                            flush_stream_progress(&file, sidecar, checkpoint, current, &hasher).await.map_err(TransferFailure::fatal)?;
                            if last_reported != current {
                                progress((current, total));
                            }
                            return Err(TransferFailure::fatal(cancelled()));
                        }
                        _ = tokio::time::sleep(wait) => {}
                    }
                }
            }
            if checkpoint.strong_etag.is_some()
                && total != Some(current)
                && (current - checkpoint.durable_bytes >= CHECKPOINT_BYTES
                    || last_checkpoint.elapsed() >= CHECKPOINT_INTERVAL)
            {
                flush_stream_progress(&file, sidecar, checkpoint, current, &hasher)
                    .await
                    .map_err(TransferFailure::fatal)?;
                last_checkpoint = Instant::now();
            }
        };
        drop(stream);
        drop(permit);
        if let Some((operation, interrupted)) = failure {
            // Drain the original Tokio file before checkpointing or rolling back
            // from a separate handle. Only a proven incomplete prefix can advance.
            file.flush()
                .await
                .map_err(|error| TransferFailure::fatal(CoreError::io(error)))?;
            if interrupted
                && current > checkpoint.durable_bytes
                && total.is_none_or(|total| current < total)
                && checkpoint.strong_etag.is_some()
            {
                flush_stream_progress(&file, sidecar, checkpoint, current, &hasher)
                    .await
                    .map_err(TransferFailure::fatal)?;
            }
            if last_reported != checkpoint.durable_bytes {
                progress((checkpoint.durable_bytes, total));
            }
            return Err(TransferFailure::retryable(
                CoreError::new(ErrorCode::Transport, operation),
                None,
            ));
        }
        if last_reported != current {
            progress((current, total));
        }
        finish_stream(&file, path, sidecar, checkpoint, current, &hasher, cancel).await?;
        if total.is_none() {
            progress((current, checkpoint.expected_total));
        }
        return Ok(());
    }
}

type OpenResponse<'a> = (reqwest::Response, Option<tokio::sync::SemaphorePermit<'a>>);

async fn send_resource<'a>(
    client: &reqwest::Client,
    locator: &ResolvedLocator,
    url: &Url,
    range: Option<&str>,
    if_range: Option<&str>,
    connections: Option<&'a tokio::sync::Semaphore>,
    cancel: &CancellationToken,
) -> std::result::Result<OpenResponse<'a>, TransferFailure> {
    let permit = if let Some(connections) = connections {
        Some(tokio::select! {
            biased;
            _ = cancel.cancelled() => return Err(TransferFailure::fatal(cancelled())),
            permit = connections.acquire() => permit.map_err(|_| {
                TransferFailure::fatal(CoreError::new(ErrorCode::Transport, "resource connection budget closed"))
            })?,
        })
    } else {
        None
    };
    let mut request = media_request(client.get(url.clone()), locator);
    if let Some(range) = range {
        request = request.header(header::RANGE, range);
    }
    if let Some(etag) = if_range {
        request = request.header(header::IF_RANGE, etag);
    }
    let response = tokio::select! {
        biased;
        _ = cancel.cancelled() => return Err(TransferFailure::fatal(cancelled())),
        response = request.send() => response.map_err(|_| {
            TransferFailure::retryable(CoreError::new(ErrorCode::Transport, "resource request failed"), None)
        })?,
    };
    if response.url().origin() != url.origin() {
        return Err(TransferFailure::fatal(CoreError::new(
            ErrorCode::Transport,
            "resource redirect origin rejected",
        )));
    }
    Ok((response, permit))
}

async fn resource_response<'a>(
    client: &reqwest::Client,
    locator: &ResolvedLocator,
    range: Option<&str>,
    if_range: Option<&str>,
    connections: Option<&'a tokio::sync::Semaphore>,
    cancel: &CancellationToken,
) -> std::result::Result<OpenResponse<'a>, TransferFailure> {
    let mut url = locator.url.clone();
    for redirects in 0..=MAX_REDIRECTS {
        let open =
            send_resource(client, locator, &url, range, if_range, connections, cancel).await?;
        if !open.0.status().is_redirection() {
            return Ok(open);
        }
        if redirects == MAX_REDIRECTS {
            break;
        }
        let target = open
            .0
            .headers()
            .get(header::LOCATION)
            .and_then(|value| value.to_str().ok())
            .and_then(|location| url.join(location).ok())
            .ok_or_else(|| {
                TransferFailure::fatal(CoreError::new(
                    ErrorCode::Transport,
                    "resource redirect is invalid",
                ))
            })?;
        if !allowed_redirect(locator, &target) {
            return Err(TransferFailure::fatal(CoreError::new(
                ErrorCode::Transport,
                "resource redirect origin rejected",
            )));
        }
        url = target;
    }
    Err(TransferFailure::fatal(CoreError::new(
        ErrorCode::Transport,
        "resource redirect limit exceeded",
    )))
}

fn checked_response(
    response: &reqwest::Response,
) -> std::result::Result<StatusCode, TransferFailure> {
    let status = response.status();
    if status == StatusCode::FORBIDDEN || status == StatusCode::GONE {
        let mut error = CoreError::new(ErrorCode::Transport, "resource locator may have expired");
        error.retryable = true;
        return Err(TransferFailure::fatal(error));
    }
    if status == StatusCode::TOO_MANY_REQUESTS || status.is_server_error() {
        return Err(TransferFailure::retryable(
            CoreError::new(ErrorCode::Transport, "transient resource response"),
            parse_retry_after(response.headers()),
        ));
    }
    if !identity_encoded(response) {
        return Err(TransferFailure::fatal(CoreError::new(
            ErrorCode::Transport,
            "encoded resource response rejected",
        )));
    }
    Ok(status)
}

async fn finish_stream(
    file: &tokio::fs::File,
    path: &Path,
    sidecar: &Path,
    checkpoint: &mut ResourceCheckpoint,
    current: u64,
    hasher: &Sha256,
    cancel: &CancellationToken,
) -> std::result::Result<(), TransferFailure> {
    checkpoint.complete = false;
    if checkpoint.expected_total.is_none() {
        checkpoint.expected_total = Some(current);
    }
    flush_stream_progress(file, sidecar, checkpoint, current, hasher)
        .await
        .map_err(TransferFailure::fatal)?;
    let (length, verified) = digest_file(path, cancel)
        .await
        .map_err(TransferFailure::fatal)?;
    if length != checkpoint.durable_bytes || checkpoint.sha256.as_deref() != Some(verified.as_str())
    {
        return Err(TransferFailure::fatal(CoreError::new(
            ErrorCode::Corruption,
            "resource digest verification failed",
        )));
    }
    checkpoint.complete = true;
    persist(sidecar, checkpoint)
        .await
        .map_err(TransferFailure::fatal)
}

fn checkpoint_path(path: &Path) -> PathBuf {
    let mut name = path.as_os_str().to_os_string();
    name.push(".checkpoint.json");
    PathBuf::from(name)
}

async fn flush_stream_progress(
    file: &tokio::fs::File,
    sidecar: &Path,
    checkpoint: &mut ResourceCheckpoint,
    durable_bytes: u64,
    hasher: &Sha256,
) -> Result<()> {
    file.sync_all().await.map_err(CoreError::io)?;
    if file.metadata().await.map_err(CoreError::io)?.len() < durable_bytes {
        return Err(CoreError::new(
            ErrorCode::Filesystem,
            "resource flush was incomplete",
        ));
    }
    checkpoint.durable_bytes = durable_bytes;
    checkpoint.sha256 = Some(format!("{:x}", hasher.clone().finalize()));
    persist(sidecar, checkpoint).await
}
async fn reset_resource(path: &Path, checkpoint: &mut ResourceCheckpoint) -> Result<()> {
    match tokio::fs::OpenOptions::new().write(true).open(path).await {
        Ok(file) => {
            file.set_len(0).await.map_err(CoreError::io)?;
            file.sync_all().await.map_err(CoreError::io)?;
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(CoreError::io(error)),
    }
    *checkpoint = ResourceCheckpoint::default();
    Ok(())
}
async fn checkpoint_resource(
    path: &Path,
    sidecar: &Path,
    checkpoint: &mut ResourceCheckpoint,
) -> Result<()> {
    match tokio::fs::OpenOptions::new().write(true).open(path).await {
        Ok(file) => {
            file.sync_all().await.map_err(CoreError::io)?;
            let length = file.metadata().await.map_err(CoreError::io)?.len();
            if length < checkpoint.durable_bytes {
                file.set_len(0).await.map_err(CoreError::io)?;
                file.sync_all().await.map_err(CoreError::io)?;
                *checkpoint = ResourceCheckpoint::default();
            } else if length > checkpoint.durable_bytes {
                file.set_len(checkpoint.durable_bytes)
                    .await
                    .map_err(CoreError::io)?;
                file.sync_all().await.map_err(CoreError::io)?;
            }
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            *checkpoint = ResourceCheckpoint::default();
        }
        Err(error) => return Err(CoreError::io(error)),
    }
    persist(sidecar, checkpoint).await
}
async fn persist(path: &Path, checkpoint: &ResourceCheckpoint) -> Result<()> {
    let path = path.to_owned();
    let checkpoint = checkpoint.clone();
    tokio::task::spawn_blocking(move || crate::state::atomic_json(&path, &checkpoint))
        .await
        .map_err(|_| CoreError::new(ErrorCode::Filesystem, "checkpoint writer failed"))?
}
async fn digest_file(path: &Path, cancel: &CancellationToken) -> Result<(u64, String)> {
    let mut file = tokio::fs::File::open(path).await.map_err(CoreError::io)?;
    let length = file.metadata().await.map_err(CoreError::io)?.len();
    let mut hasher = Sha256::new();
    let mut buffer = vec![0u8; BUFFER_SIZE];
    loop {
        let read = tokio::select! {
            _ = cancel.cancelled() => return Err(cancelled()),
            read = file.read(&mut buffer) => read.map_err(CoreError::io)?,
        };
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    Ok((length, format!("{:x}", hasher.finalize())))
}
async fn hash_prefix(path: &Path, cancel: &CancellationToken) -> Result<Sha256> {
    let mut file = tokio::fs::File::open(path).await.map_err(CoreError::io)?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0u8; BUFFER_SIZE];
    loop {
        let read = tokio::select! {
            _ = cancel.cancelled() => return Err(cancelled()),
            read = file.read(&mut buffer) => read.map_err(CoreError::io)?,
        };
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    Ok(hasher)
}

fn media_request(
    request: reqwest::RequestBuilder,
    locator: &ResolvedLocator,
) -> reqwest::RequestBuilder {
    request
        .header(header::ACCEPT_ENCODING, "identity")
        .header(header::REFERER, locator.referer.as_str())
}

fn identity_encoded(response: &reqwest::Response) -> bool {
    response
        .headers()
        .get_all(header::CONTENT_ENCODING)
        .iter()
        .all(|encoding| encoding.as_bytes().eq_ignore_ascii_case(b"identity"))
}

fn allowed_redirect(locator: &ResolvedLocator, url: &Url) -> bool {
    if locator.allows(url)
        && url.username().is_empty()
        && url.password().is_none()
        && url.port_or_known_default() == Some(443)
    {
        return true;
    }
    #[cfg(test)]
    {
        url.scheme() == "http"
            && url.username().is_empty()
            && url.password().is_none()
            && matches!(url.host_str(), Some("127.0.0.1" | "::1"))
            && locator.url.host_str() == url.host_str()
    }
    #[cfg(not(test))]
    {
        false
    }
}
fn strong_etag(headers: &header::HeaderMap) -> Option<&str> {
    let values = headers.get_all(header::ETAG);
    let mut values = values.iter();
    let value = values.next()?.to_str().ok()?.trim();
    (values.next().is_none() && is_strong_etag(value)).then_some(value)
}
fn is_strong_etag(value: &str) -> bool {
    let bytes = value.as_bytes();
    bytes.len() >= 2
        && bytes[0] == b'"'
        && bytes[bytes.len() - 1] == b'"'
        && bytes[1..bytes.len() - 1]
            .iter()
            .all(|b| *b == 0x21 || (0x23..=0x7e).contains(b) || *b >= 0x80)
}
fn content_range(headers: &header::HeaderMap) -> Option<(u64, u64, Option<u64>)> {
    let values = headers.get_all(header::CONTENT_RANGE);
    let mut values = values.iter();
    let value = values.next()?.to_str().ok()?.strip_prefix("bytes ")?;
    if values.next().is_some() {
        return None;
    }
    let (range, total) = value.split_once('/')?;
    let (start, end) = range.split_once('-')?;
    let decimal = |value: &str| {
        value
            .bytes()
            .all(|byte| byte.is_ascii_digit())
            .then(|| value.parse::<u64>().ok())
            .flatten()
    };
    let total = if total == "*" {
        None
    } else {
        Some(decimal(total)?)
    };
    Some((decimal(start)?, decimal(end)?, total))
}

fn unsatisfied_total(headers: &header::HeaderMap) -> Option<u64> {
    headers
        .get(header::CONTENT_RANGE)?
        .to_str()
        .ok()?
        .strip_prefix("bytes */")?
        .parse()
        .ok()
}
pub(crate) fn parse_retry_after(headers: &header::HeaderMap) -> Option<Duration> {
    let value = headers.get(header::RETRY_AFTER)?.to_str().ok()?;
    if let Ok(seconds) = value.parse::<u64>() {
        return Some(Duration::from_secs(seconds.min(60)));
    }
    let retry_at = httpdate::parse_http_date(value).ok()?;
    Some(
        retry_at
            .duration_since(std::time::SystemTime::now())
            .unwrap_or_default()
            .min(Duration::from_secs(60)),
    )
}
fn retry_delay(policy: &RetryPolicy, attempt: u32, retry_after: Option<Duration>) -> Duration {
    let factor = 1u32.checked_shl(attempt.min(16)).unwrap_or(u32::MAX);
    let base = retry_after.unwrap_or_else(|| policy.base_delay.saturating_mul(factor));
    let jitter = rand::random::<u16>() as u64 % 251;
    (base + Duration::from_millis(jitter)).min(Duration::from_secs(60))
}
fn cancelled() -> CoreError {
    CoreError::new(ErrorCode::Cancelled, "resource transfer cancelled")
}
struct TransferFailure {
    error: CoreError,
    retryable: bool,
    retry_after: Option<Duration>,
}
impl TransferFailure {
    fn fatal(error: CoreError) -> Self {
        Self {
            error,
            retryable: false,
            retry_after: None,
        }
    }
    fn retryable(mut error: CoreError, retry_after: Option<Duration>) -> Self {
        error.retryable = true;
        Self {
            error,
            retryable: true,
            retry_after,
        }
    }
}

#[cfg(test)]
#[path = "download/process_recovery.rs"]
mod process_recovery;
#[cfg(test)]
mod transfer_recovery;
