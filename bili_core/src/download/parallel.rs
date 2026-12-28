//! Bounded range requests; only the ordered writer can publish a durable prefix.

use super::*;
use futures_util::stream;

const IN_FLIGHT_BYTES: u64 = 32 * 1024 * 1024;
const MAX_RANGE_BYTES: u64 = 1024 * 1024;

type Attempt<T> = std::result::Result<T, TransferFailure>;

pub(super) enum Probe<'a> {
    Ready,
    Serial(Option<OpenResponse<'a>>),
}

struct Representation {
    url: Url,
    etag: String,
    total: u64,
}

pub(super) struct Transfer<'a> {
    client: &'a reqwest::Client,
    locator: &'a ResolvedLocator,
    options: &'a TransferOptions<'a>,
    limit: TransferConcurrency<'a>,
    rate: Option<RateBudget>,
    representation: Option<Representation>,
}

impl<'a> Transfer<'a> {
    pub(super) fn new(
        client: &'a reqwest::Client,
        locator: &'a ResolvedLocator,
        options: &'a TransferOptions<'a>,
        limit: TransferConcurrency<'a>,
    ) -> Self {
        Self {
            client,
            locator,
            options,
            limit,
            rate: options
                .rate_limit
                .filter(|rate| *rate > 0)
                .map(RateBudget::new),
            representation: None,
        }
    }

    pub(super) async fn probe(&mut self, checkpoint: &ResourceCheckpoint) -> Attempt<Probe<'a>> {
        if self.representation.is_some() {
            // A retry must still use the exact representation already accepted.
            return Ok(Probe::Ready);
        }
        let start = checkpoint.durable_bytes;
        if start > 0 && checkpoint.expected_total.is_none_or(|total| start >= total) {
            // Let the serial path infer an unknown retained length or prove a complete prefix.
            return Ok(Probe::Serial(None));
        }
        let saved_tag = checkpoint.strong_etag.as_deref().filter(|_| start > 0);
        let (response, permit) = resource_response(
            self.client,
            self.locator,
            Some(&format!("bytes={start}-{start}")),
            saved_tag,
            Some(self.limit.connections),
            self.options.cancel,
        )
        .await?;
        match checked_response(&response)? {
            StatusCode::OK => return Ok(Probe::Serial(Some((response, permit)))),
            StatusCode::PARTIAL_CONTENT => {}
            StatusCode::RANGE_NOT_SATISFIABLE => {
                return Err(changed("resource range cannot be validated"));
            }
            _ => return Err(protocol("resource request was rejected")),
        }
        let total = exact_range(&response, start, start)?;
        let tag = strong_etag(response.headers());
        if let Some(total) = total {
            if checkpoint
                .expected_total
                .is_some_and(|expected| expected != total)
                || self
                    .locator
                    .expected_size
                    .is_some_and(|expected| expected != total)
            {
                return Err(changed("resource length changed"));
            }
        }
        if let (Some(saved), Some(tag)) = (saved_tag, tag) {
            if saved != tag {
                return Err(changed("resource validator changed"));
            }
        }
        let representation = total.zip(tag).map(|(total, etag)| Representation {
            url: response.url().clone(),
            etag: etag.to_owned(),
            total,
        });
        self.read_range(response, 1, self.options.cancel, |_| {})
            .await?;
        drop(permit);
        self.representation = representation;
        Ok(if self.representation.is_some() {
            Probe::Ready
        } else {
            Probe::Serial(None)
        })
    }

    pub(super) async fn stream(
        &self,
        path: &Path,
        sidecar: &Path,
        checkpoint: &mut ResourceCheckpoint,
        progress: &(impl Fn((u64, Option<u64>)) + Send + Sync),
    ) -> Attempt<()> {
        let representation = self.representation.as_ref().unwrap();
        let total = representation.total;
        let start = checkpoint.durable_bytes;
        let cancel = self.options.cancel;
        let mut hasher = if start > 0 {
            hash_prefix(path, cancel)
                .await
                .map_err(TransferFailure::fatal)?
        } else {
            Sha256::new()
        };
        let mut file = tokio::fs::OpenOptions::new()
            .create(true)
            .truncate(start == 0)
            .write(true)
            .open(path)
            .await
            .map_err(file_error)?;
        if start > 0 {
            file.seek(std::io::SeekFrom::Start(start))
                .await
                .map_err(file_error)?;
        }
        checkpoint.expected_total = Some(total);
        if checkpoint.strong_etag.as_deref() != Some(representation.etag.as_str()) {
            checkpoint.strong_etag = Some(representation.etag.clone());
        }
        progress((start, Some(total)));
        let threads = u64::from(self.limit.threads);
        let range_bytes = (total - start)
            .div_ceil(threads)
            .clamp(1, MAX_RANGE_BYTES.min(IN_FLIGHT_BYTES / threads));
        let mut current = start;
        let mut last_reported = start;
        let mut last_progress_at: Option<Instant> = None;
        let mut last_checkpoint = Instant::now();
        let outcome = {
            let stop = cancel.child_token();
            let failure = Mutex::new(None);
            let ordered = stream::iter((start..total).step_by(range_bytes as usize))
                .map(|first| {
                    let stop = &stop;
                    let failure = &failure;
                    async move {
                        let last = first.saturating_add(range_bytes - 1).min(total - 1);
                        match self.fetch(representation, first, last, stop).await {
                            Ok(bytes) => Some(bytes),
                            Err(error) => {
                                // A later range can fail before its turn in the ordered buffer.
                                failure.lock().unwrap().get_or_insert(error);
                                stop.cancel();
                                None
                            }
                        }
                    }
                })
                .buffered(threads as usize);
            futures_util::pin_mut!(ordered);
            loop {
                let next = tokio::select! {
                    biased;
                    _ = stop.cancelled() => None,
                    bytes = ordered.next() => bytes.flatten(),
                };
                if let Some(error) = failure.lock().unwrap().take() {
                    break Err(error);
                }
                if stop.is_cancelled() {
                    break Err(TransferFailure::fatal(cancelled()));
                }
                let Some(bytes) = next else {
                    break Ok(());
                };
                if let Err(error) = file.write_all(&bytes).await {
                    break Err(file_error(error));
                }
                hasher.update(&bytes);
                current += bytes.len() as u64;
                if last_progress_at.is_none_or(|last| last.elapsed() >= PROGRESS_INTERVAL) {
                    progress((current, Some(total)));
                    last_reported = current;
                    last_progress_at = Some(Instant::now());
                }
                if current < total
                    && (current - checkpoint.durable_bytes >= CHECKPOINT_BYTES
                        || last_checkpoint.elapsed() >= CHECKPOINT_INTERVAL)
                {
                    flush_stream_progress(&file, sidecar, checkpoint, current, &hasher)
                        .await
                        .map_err(TransferFailure::fatal)?;
                    last_checkpoint = Instant::now();
                }
            }
        }; // Drop pending network reads before draining and syncing the local writer.
        if let Err(error) = outcome {
            if current > checkpoint.durable_bytes {
                flush_stream_progress(&file, sidecar, checkpoint, current, &hasher)
                    .await
                    .map_err(TransferFailure::fatal)?;
            } else {
                file.flush().await.map_err(file_error)?;
            }
            if last_reported != current {
                progress((current, Some(total)));
            }
            return Err(error);
        }
        if last_reported != current {
            progress((current, Some(total)));
        }
        finish_stream(&file, path, sidecar, checkpoint, current, &hasher, cancel).await
    }

    async fn fetch(
        &self,
        representation: &Representation,
        start: u64,
        end: u64,
        cancel: &CancellationToken,
    ) -> Attempt<Vec<u8>> {
        let (response, _permit) = send_resource(
            self.client,
            self.locator,
            &representation.url,
            Some(&format!("bytes={start}-{end}")),
            Some(&representation.etag),
            Some(self.limit.connections),
            cancel,
        )
        .await?;
        let status = checked_response(&response)?;
        if response.url() != &representation.url
            || status.is_redirection()
            || matches!(status, StatusCode::OK | StatusCode::RANGE_NOT_SATISFIABLE)
        {
            // Validators are not comparable across resource URLs.
            return Err(changed("resource no longer serves the validated range"));
        }
        if status != StatusCode::PARTIAL_CONTENT {
            return Err(protocol("resource range request was rejected"));
        }
        if exact_range(&response, start, end)? != Some(representation.total) {
            return Err(changed("resource length changed"));
        }
        if strong_etag(response.headers()) != Some(representation.etag.as_str()) {
            return Err(changed("resource validator changed"));
        }
        let mut bytes = Vec::with_capacity((end - start + 1) as usize);
        self.read_range(response, end - start + 1, cancel, |chunk| {
            bytes.extend_from_slice(chunk)
        })
        .await?;
        Ok(bytes)
    }

    async fn read_range(
        &self,
        response: reqwest::Response,
        length: u64,
        cancel: &CancellationToken,
        mut consume: impl FnMut(&[u8]),
    ) -> Attempt<()> {
        let mut received = 0;
        let mut body = response.bytes_stream();
        loop {
            if received < length {
                for budget in [self.rate.as_ref(), self.options.budget]
                    .into_iter()
                    .flatten()
                {
                    budget.ready(cancel).await.map_err(TransferFailure::fatal)?;
                }
            }
            let next = tokio::select! {
                biased;
                _ = cancel.cancelled() => return Err(TransferFailure::fatal(cancelled())),
                chunk = body.next() => chunk,
            };
            let bytes = match next {
                Some(Ok(bytes)) => bytes,
                Some(Err(_)) => return Err(interrupted("resource range stream interrupted")),
                None if received != length => {
                    return Err(interrupted("resource range ended before expected length"))
                }
                None => return Ok(()),
            };
            let size = bytes.len() as u64;
            let deadline = [self.rate.as_ref(), self.options.budget]
                .into_iter()
                .flatten()
                .map(|budget| budget.charge(size))
                .max();
            if size > length - received {
                return Err(protocol("resource range exceeded expected length"));
            }
            received += size;
            consume(&bytes);
            drop(bytes);
            if let Some(deadline) = deadline {
                tokio::select! {
                    biased;
                    _ = cancel.cancelled() => return Err(TransferFailure::fatal(cancelled())),
                    _ = tokio::time::sleep_until(deadline) => {}
                }
            }
        }
    }
}

fn exact_range(response: &reqwest::Response, start: u64, end: u64) -> Attempt<Option<u64>> {
    let (first, last, total) = content_range(response.headers())
        .ok_or_else(|| protocol("resource range response is malformed"))?;
    if first != start || last != end || total.is_some_and(|total| end >= total) {
        return Err(protocol("resource range response does not match request"));
    }
    if response
        .content_length()
        .is_some_and(|size| size != end - start + 1)
    {
        return Err(protocol("resource range length is inconsistent"));
    }
    Ok(total)
}

fn protocol(message: &'static str) -> TransferFailure {
    TransferFailure::fatal(CoreError::new(ErrorCode::Transport, message))
}

fn changed(message: &'static str) -> TransferFailure {
    TransferFailure::fatal(CoreError::new(ErrorCode::RepresentationChanged, message))
}

fn interrupted(message: &'static str) -> TransferFailure {
    TransferFailure::retryable(CoreError::new(ErrorCode::Transport, message), None)
}

fn file_error(error: std::io::Error) -> TransferFailure {
    TransferFailure::fatal(CoreError::io(error))
}

#[cfg(test)]
mod tests;
