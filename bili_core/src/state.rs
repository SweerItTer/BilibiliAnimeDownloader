//! Private, atomic, credential-free state and artifact ownership.
use crate::domain::*;
use fs2::FileExt;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    path::{Path, PathBuf},
};

pub(crate) const SCHEMA: u32 = 1;
pub(crate) fn admission_time() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
        .min(u128::from(u64::MAX)) as u64
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct ResourceRecord {
    pub name: String,
    pub identity: String,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct Completion {
    pub sha256: String,
    pub size: u64,
    pub fingerprint: String,
    pub promoted: bool,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct LocalMerge {
    pub video: PathBuf,
    pub audio: Option<PathBuf>,
    pub output: PathBuf,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct JobRecord {
    pub schema_version: u32,
    pub checkpoint_revision: u64,
    pub components_pending: bool,
    pub snapshot: JobSnapshot,
    pub resources: Vec<ResourceRecord>,
    pub completion: Option<Completion>,
    pub local: Option<LocalMerge>,
}
impl JobRecord {
    pub fn planned(id: JobId, plan: StreamPlan) -> Self {
        Self {
            schema_version: SCHEMA,
            checkpoint_revision: 0,
            components_pending: true,
            snapshot: JobSnapshot {
                id,
                revision: 0,
                plan: Some(std::sync::Arc::new(plan)),
                phase: JobPhase::Queued,
                downloaded: 0,
                total: None,
                output: None,
                skipped: false,
                error: None,
                components: Vec::new(),
                created_at: Some(admission_time()),
            },
            resources: Vec::new(),
            completion: None,
            local: None,
        }
    }
}
#[derive(Serialize, Deserialize)]
struct IndexedJob {
    id: JobId,
    revision: u64,
}
#[derive(Serialize, Deserialize)]
struct Index {
    schema_version: u32,
    revision: u64,
    jobs: Vec<IndexedJob>,
}

/// Lifetime of this object is lifetime of the OS lock, not a PID marker.
pub(crate) struct Journal {
    root: PathBuf,
    lock: Option<File>,
    readonly: bool,
}
impl Journal {
    pub fn open(root: &Path, mode: StateMode) -> Result<Self> {
        if !root.is_absolute() {
            return Err(CoreError::new(
                ErrorCode::InvalidInput,
                "state directory must be absolute",
            ));
        }
        let readonly = mode == StateMode::ReadOnly;
        if !readonly {
            private_dir(root)?;
        }
        if root.try_exists().map_err(CoreError::io)? {
            ensure_real_dir(root)?;
        }
        let lock = if readonly {
            None
        } else {
            let path = root.join("writer.lock");
            reject_symlink(&path)?;
            let file = private_options()
                .read(true)
                .write(true)
                .create(true)
                .truncate(false)
                .open(path)
                .map_err(CoreError::io)?;
            lock_writer(&file)?;
            Some(file)
        };
        let journal = Self {
            root: root.to_owned(),
            lock,
            readonly,
        };
        if !readonly {
            private_dir(&journal.root.join("jobs"))?;
        }
        Ok(journal)
    }
    pub fn job_dir(&self, id: JobId) -> Result<PathBuf> {
        let path = self.root.join("jobs").join(id.to_string());
        if !self.readonly {
            private_dir(&path)?;
        } else {
            ensure_real_dir(&path)?;
        }
        Ok(path)
    }
    pub fn load(&self) -> Result<(u64, Vec<JobRecord>)> {
        let index_path = self.root.join("queue.json");
        if !index_path.try_exists().map_err(CoreError::io)? {
            return Ok((0, Vec::new()));
        }
        // Atomic index swaps are safe for readers; retry a concurrent transition.
        'capture: for _ in 0..4 {
            let index: Index = read_json(&index_path)?;
            if index.schema_version != SCHEMA {
                return Err(CoreError::new(
                    ErrorCode::Corruption,
                    "unsupported queue schema",
                ));
            }
            if index.jobs.len() > 1024
                || index
                    .jobs
                    .iter()
                    .map(|j| j.id)
                    .collect::<std::collections::HashSet<_>>()
                    .len()
                    != index.jobs.len()
            {
                return Err(CoreError::new(
                    ErrorCode::Corruption,
                    "invalid queue history size or duplicate job",
                ));
            }
            let mut jobs = Vec::with_capacity(index.jobs.len());
            for entry in &index.jobs {
                let directory = self.root.join("jobs").join(entry.id.to_string());
                reject_symlink(&self.root.join("jobs"))?;
                reject_symlink(&directory)?;
                let path = directory.join(format!("job-{}.json", entry.revision));
                let record: JobRecord = match read_json(&path) {
                    Ok(value) => value,
                    Err(error) => {
                        if !path.try_exists().map_err(CoreError::io)? {
                            continue 'capture;
                        }
                        return Err(error);
                    }
                };
                if record.schema_version != SCHEMA
                    || record.snapshot.id != entry.id
                    || record.checkpoint_revision != entry.revision
                {
                    return Err(CoreError::new(
                        ErrorCode::Corruption,
                        "invalid job checkpoint identity",
                    ));
                }
                jobs.push(record);
            }
            if jobs.iter().all(|j| j.snapshot.revision <= index.revision)
                && (self.lock.is_some()
                    || read_json::<Index>(&index_path)?.revision == index.revision)
            {
                return Ok((index.revision, jobs));
            }
        }
        Err(CoreError::new(
            ErrorCode::Busy,
            "queue changed during inspection",
        ))
    }
    pub fn save(
        &self,
        revision: u64,
        jobs: &mut [JobRecord],
        dirty: Option<&std::collections::HashSet<JobId>>,
    ) -> Result<()> {
        if self.readonly {
            return Err(CoreError::new(
                ErrorCode::ReadOnly,
                "read-only state inspection",
            ));
        }
        let mut obsolete = Vec::new();
        for record in jobs.iter_mut() {
            if dirty.is_some_and(|ids| !ids.contains(&record.snapshot.id)) {
                continue;
            }
            if record.checkpoint_revision >= revision {
                return Err(CoreError::new(
                    ErrorCode::Corruption,
                    "non-monotonic job checkpoint revision",
                ));
            }
            let directory = self.job_dir(record.snapshot.id)?;
            if record.checkpoint_revision != 0 {
                obsolete.push(directory.join(format!("job-{}.json", record.checkpoint_revision)));
            }
            record.checkpoint_revision = revision;
            atomic_json(&directory.join(format!("job-{revision}.json")), record)?;
        }
        // Index references immutable per-job revisions. A failed index replace
        // leaves every previously acknowledged checkpoint intact and readable.
        atomic_json(
            &self.root.join("queue.json"),
            &Index {
                schema_version: SCHEMA,
                revision,
                jobs: jobs
                    .iter()
                    .map(|j| IndexedJob {
                        id: j.snapshot.id,
                        revision: j.checkpoint_revision,
                    })
                    .collect(),
            },
        )?;
        for path in obsolete {
            let _ = fs::remove_file(path);
        }
        Ok(())
    }
    pub fn owned_file(&self, id: JobId, name: &str) -> Result<PathBuf> {
        if name.is_empty() || name.contains(['/', '\\']) || name == "." || name == ".." {
            return Err(CoreError::new(
                ErrorCode::Corruption,
                "invalid managed artifact name",
            ));
        }
        let path = self.job_dir(id)?.join(name);
        reject_symlink(&path)?;
        Ok(path)
    }
    pub fn clean(&self, record: &JobRecord, request: &CleanupRequest) -> CleanupReport {
        let mut report = CleanupReport::default();
        let phase = record.snapshot.phase;
        if phase.is_active() || (!request.include_resumable && phase != JobPhase::Completed) {
            return report;
        }
        let dir = match self.job_dir(record.snapshot.id) {
            Ok(d) => d,
            Err(e) => {
                report.errors.push(e);
                return report;
            }
        };
        // Only exact artifacts generated by this job; never recurse or touch outputs.
        let mut names: Vec<String> = record
            .resources
            .iter()
            .flat_map(|r| [r.name.clone(), format!("{}.checkpoint.json", r.name)])
            .collect();
        names.extend(["remux.partial.mp4".into(), "concat.ffconcat".into()]);
        for name in names {
            let path = match self.owned_file(record.snapshot.id, &name) {
                Ok(p) => p,
                Err(e) => {
                    report.errors.push(e);
                    continue;
                }
            };
            match fs::symlink_metadata(&path) {
                Ok(meta)
                    if meta.is_file()
                        && !meta.file_type().is_symlink()
                        && path.parent() == Some(dir.as_path()) =>
                {
                    report.bytes += meta.len();
                    report.paths.push(path.clone());
                    if !request.dry_run {
                        if let Err(e) = fs::remove_file(path) {
                            report.errors.push(CoreError::io(e));
                        }
                    }
                }
                Ok(_) => report.errors.push(CoreError::new(
                    ErrorCode::Conflict,
                    "refusing non-file managed artifact",
                )),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => report.errors.push(CoreError::io(e)),
            }
        }
        match clean_staging(record, request.dry_run) {
            Ok((paths, bytes)) => {
                report.paths.extend(paths);
                report.bytes += bytes;
            }
            Err(error) => report.errors.push(error),
        }
        report
    }
}

fn lock_writer(file: &File) -> Result<()> {
    FileExt::try_lock_exclusive(file).map_err(|error| {
        if error.raw_os_error() == fs2::lock_contended_error().raw_os_error() {
            CoreError::new(ErrorCode::Busy, "state directory already has a writer")
        } else {
            CoreError::io(error)
        }
    })
}

/// Cold-copy the committed queue and its recovery artifacts to a missing state
/// directory. The legacy writer lock must already exist; this never creates
/// anything in the legacy directory or rewrites recorded output paths.
pub fn import_legacy_state(source: &Path, target: &Path) -> Result<()> {
    if !source.is_absolute() || !target.is_absolute() {
        return Err(CoreError::new(
            ErrorCode::InvalidInput,
            "state directories must be absolute",
        ));
    }
    reject_symlink(target)?;
    if target.try_exists().map_err(CoreError::io)? {
        return Ok(());
    }
    reject_symlink(source)?;
    if !source.try_exists().map_err(CoreError::io)? {
        return Ok(());
    }
    ensure_real_dir(source)?;
    let index = source.join("queue.json");
    if !migration_file_exists(&index)? {
        return Ok(());
    }
    let lock_path = source.join("writer.lock");
    if !migration_file_exists(&lock_path)? {
        return Err(CoreError::new(
            ErrorCode::Busy,
            "cannot safely import a committed queue without its writer lock",
        ));
    }
    let lock = private_options()
        .read(true)
        .write(true)
        .open(lock_path)
        .map_err(CoreError::io)?;
    lock_writer(&lock)?;
    let journal = Journal {
        root: source.to_owned(),
        lock: Some(lock),
        readonly: true,
    };
    let (_, records) = journal.load()?;

    let parent = target
        .parent()
        .ok_or_else(|| CoreError::new(ErrorCode::InvalidInput, "state directory needs a parent"))?;
    ensure_real_dir(parent)?;
    if fs::canonicalize(parent)
        .map_err(CoreError::io)?
        .starts_with(fs::canonicalize(source).map_err(CoreError::io)?)
    {
        return Err(CoreError::new(
            ErrorCode::InvalidInput,
            "target must be outside the legacy state directory",
        ));
    }
    let mut builder = tempfile::Builder::new();
    builder.prefix(".state-import-");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        builder.permissions(fs::Permissions::from_mode(0o700));
    }
    let staging = builder.tempdir_in(parent).map_err(CoreError::io)?;
    crate::cookie::restrict_private(staging.path(), true)?;
    let staged_jobs = staging.path().join("jobs");
    private_dir(&staged_jobs)?;
    for record in records {
        let original = journal.job_dir(record.snapshot.id)?;
        let staged = staged_jobs.join(record.snapshot.id.to_string());
        private_dir(&staged)?;
        let checkpoint = format!("job-{}.json", record.checkpoint_revision);
        copy_migration_file(&original.join(&checkpoint), &staged.join(&checkpoint))?;
        for resource in record.resources {
            let valid_name = resource
                .name
                .strip_prefix("resource-")
                .and_then(|name| name.strip_suffix(".media"))
                .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()));
            if !valid_name {
                return Err(CoreError::new(
                    ErrorCode::Corruption,
                    "invalid managed resource name",
                ));
            }
            for name in [format!("{}.checkpoint.json", resource.name), resource.name] {
                let path = original.join(&name);
                if migration_file_exists(&path)? {
                    copy_migration_file(&path, &staged.join(name))?;
                }
            }
        }
        sync_directory(&staged)?;
    }
    sync_directory(&staged_jobs)?;

    // A component can be durably promoted before its result reaches queue.json.
    // Preserve these private proofs, not lock files or output-side staging.
    let components = source.join("components");
    reject_symlink(&components)?;
    if components.try_exists().map_err(CoreError::io)? {
        ensure_real_dir(&components)?;
        let staged = staging.path().join("components");
        private_dir(&staged)?;
        for entry in fs::read_dir(components).map_err(CoreError::io)? {
            let entry = entry.map_err(CoreError::io)?;
            let name = entry.file_name();
            if name
                .to_str()
                .and_then(|name| name.strip_suffix(".json"))
                .is_some_and(|digest| {
                    digest.len() == 64
                        && digest
                            .bytes()
                            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
                })
            {
                copy_migration_file(&entry.path(), &staged.join(name))?;
            }
        }
        sync_directory(&staged)?;
    }
    copy_migration_file(&index, &staging.path().join("queue.json"))?;
    // A migrated state can itself be a future legacy source, even before Core opens it.
    create_migration_file(&staging.path().join("writer.lock"))?
        .sync_all()
        .map_err(CoreError::io)?;
    sync_directory(staging.path())?;
    match publish_migrated_state(staging.path(), target) {
        Ok(()) => {
            let _ = staging.keep();
            sync_directory(parent)
        }
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => reject_symlink(target),
        Err(error) => Err(CoreError::io(error)),
    }
}

fn migration_file_exists(path: &Path) -> Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_file() && !is_link(&meta) => Ok(true),
        Ok(_) => Err(CoreError::new(
            ErrorCode::Conflict,
            "non-file state artifact rejected",
        )),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(CoreError::io(error)),
    }
}

fn create_migration_file(path: &Path) -> Result<File> {
    let file = private_options()
        .write(true)
        .create_new(true)
        .open(path)
        .map_err(CoreError::io)?;
    crate::cookie::restrict_private(path, false)?;
    Ok(file)
}

fn copy_migration_file(source: &Path, target: &Path) -> Result<()> {
    if !migration_file_exists(source)? {
        return Err(CoreError::new(
            ErrorCode::Corruption,
            "state artifact disappeared",
        ));
    }
    let mut input = private_options()
        .read(true)
        .open(source)
        .map_err(CoreError::io)?;
    let mut output = create_migration_file(target)?;
    std::io::copy(&mut input, &mut output).map_err(CoreError::io)?;
    output.sync_all().map_err(CoreError::io)
}

// Plain rename may replace an empty directory on Unix. Publish without clobbering
// even when the new application creates its own state during the copy.
#[cfg(target_os = "linux")]
fn publish_migrated_state(source: &Path, target: &Path) -> std::io::Result<()> {
    use std::{ffi::CString, os::unix::ffi::OsStrExt};
    let source = CString::new(source.as_os_str().as_bytes())?;
    let target = CString::new(target.as_os_str().as_bytes())?;
    // SAFETY: the paths are live NUL-terminated C strings for the duration of the call.
    let status = unsafe {
        libc::syscall(
            libc::SYS_renameat2,
            libc::AT_FDCWD,
            source.as_ptr(),
            libc::AT_FDCWD,
            target.as_ptr(),
            libc::RENAME_NOREPLACE,
        )
    };
    if status == 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}

#[cfg(windows)]
fn publish_migrated_state(source: &Path, target: &Path) -> std::io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::{MoveFileExW, MOVEFILE_WRITE_THROUGH};
    let wide = |path: &Path| {
        path.as_os_str()
            .encode_wide()
            .chain(Some(0))
            .collect::<Vec<_>>()
    };
    // Use extended-length paths even when the launcher was invoked with ordinary paths.
    let parent = fs::canonicalize(target.parent().ok_or(std::io::ErrorKind::InvalidInput)?)?;
    let target = wide(&parent.join(target.file_name().ok_or(std::io::ErrorKind::InvalidInput)?));
    let source = wide(&fs::canonicalize(source)?);
    // SAFETY: the paths are live NUL-terminated UTF-16 strings; replacement is not enabled.
    if unsafe { MoveFileExW(source.as_ptr(), target.as_ptr(), MOVEFILE_WRITE_THROUGH) } != 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}

#[cfg(not(any(target_os = "linux", windows)))]
fn publish_migrated_state(_: &Path, _: &Path) -> std::io::Result<()> {
    Err(std::io::Error::from(std::io::ErrorKind::Unsupported))
}
impl Drop for Journal {
    fn drop(&mut self) {
        if let Some(lock) = &self.lock {
            let _ = FileExt::unlock(lock);
        }
    }
}

/// Inspect only an owned, verified completed output on a tracked blocking worker.
pub(crate) fn output_info(record: &JobRecord) -> Result<OutputInfo> {
    let output = record.snapshot.output.clone();
    let media = if let Some(path) = output.as_ref() {
        if !path.try_exists().map_err(CoreError::io)? {
            return Ok(OutputInfo {
                job: record.snapshot.id,
                output,
                media: None,
                components: record.snapshot.components.clone(),
            });
        }
        ensure_real_dir(
            path.parent()
                .ok_or_else(|| CoreError::new(ErrorCode::InvalidInput, "output parent missing"))?,
        )?;
        if !verify_completion_cancel(record, &tokio_util::sync::CancellationToken::new())? {
            return Err(CoreError::new(
                ErrorCode::Conflict,
                "completed output ownership or content changed",
            ));
        }
        Some(crate::remux::probe(path)?)
    } else {
        None
    };
    Ok(OutputInfo {
        job: record.snapshot.id,
        output,
        media,
        components: record.snapshot.components.clone(),
    })
}

fn removal_files(record: &JobRecord, state_dir: &Path) -> Result<Vec<PathBuf>> {
    let cancel = tokio_util::sync::CancellationToken::new();
    let mut paths = Vec::new();
    let output = record
        .snapshot
        .plan
        .as_ref()
        .map(|plan| &plan.destination)
        .or_else(|| record.local.as_ref().map(|local| &local.output));
    if let Some(path) = output {
        reject_symlink(path)?;
        if path.try_exists().map_err(CoreError::io)? {
            ensure_real_dir(path.parent().ok_or_else(|| {
                CoreError::new(ErrorCode::InvalidInput, "output parent missing")
            })?)?;
            if !verify_completion_cancel(record, &cancel)? {
                return Err(CoreError::new(
                    ErrorCode::Conflict,
                    "refusing unowned or modified output removal",
                ));
            }
            paths.push(path.clone());
        }
    }
    for component in &record.snapshot.components {
        if let Some(path) = &component.path {
            reject_symlink(path)?;
            let verified = verify_component(path, &cancel, state_dir)?;
            if !path.try_exists().map_err(CoreError::io)? {
                continue;
            }
            ensure_real_dir(path.parent().ok_or_else(|| {
                CoreError::new(ErrorCode::InvalidInput, "component parent missing")
            })?)?;
            if !verified {
                return Err(CoreError::new(
                    ErrorCode::Conflict,
                    "refusing unowned component removal",
                ));
            }
            if !paths.contains(path) {
                paths.push(path.clone());
            }
        }
    }
    Ok(paths)
}

pub(crate) fn recycle_outputs(
    records: &[JobRecord],
    recycle: RecycleBin,
    state_dir: &Path,
) -> Result<RemovalReport> {
    recycle_outputs_with(records, recycle.move_files, state_dir)
}
fn recycle_outputs_with(
    records: &[JobRecord],
    recycle: impl FnMut(&[PathBuf]) -> Result<()>,
    state_dir: &Path,
) -> Result<RemovalReport> {
    recycle_outputs_checked(records, recycle, |path| path.try_exists(), state_dir)
}
fn recycle_outputs_checked(
    records: &[JobRecord],
    mut recycle: impl FnMut(&[PathBuf]) -> Result<()>,
    mut exists: impl FnMut(&Path) -> std::io::Result<bool>,
    state_dir: &Path,
) -> Result<RemovalReport> {
    let mut report = RemovalReport::default();
    for record in records {
        if record.snapshot.phase.is_active() {
            return Err(CoreError::new(
                ErrorCode::Busy,
                "stop job before file removal",
            ));
        }
    }
    for record in records {
        let paths = match removal_files(record, state_dir) {
            Ok(paths) => paths,
            Err(error) => {
                report.errors.push(error);
                continue;
            }
        };
        let result = if paths.is_empty() {
            Ok(())
        } else {
            recycle(&paths)
        };
        let succeeded = match result {
            Ok(()) => true,
            Err(error) => {
                report.errors.push(error);
                false
            }
        };
        let mut all_missing = true;
        let mut present = false;
        for path in paths {
            match exists(&path) {
                Ok(false) => report.recycled.push(path),
                Ok(true) => {
                    all_missing = false;
                    present = true;
                }
                Err(error) => {
                    all_missing = false;
                    report.errors.push(CoreError::io(error));
                }
            }
        }
        if succeeded && all_missing {
            if let Err(error) = remove_empty_project_directory(record) {
                report.errors.push(error);
                continue;
            }
            report.removed.push(record.snapshot.id);
        } else if succeeded && present {
            report.errors.push(CoreError::new(
                ErrorCode::Filesystem,
                "recycle operation left requested outputs",
            ));
        }
    }
    Ok(report)
}

fn remove_empty_project_directory(record: &JobRecord) -> Result<()> {
    let Some(plan) = &record.snapshot.plan else {
        return Ok(());
    };
    let Some(project) = plan
        .context
        .as_ref()
        .and_then(|context| context.project.as_ref())
    else {
        return Ok(());
    };
    let suffix = match project.reference {
        ContentRef::Video(id) => format!("_av{}", id.get()),
        ContentRef::Bangumi(id) => format!("_ss{}", id.get()),
        ContentRef::Episode(id) => format!("_ep{}", id.get()),
    };
    let Some(directory) = plan.destination.parent() else {
        return Ok(());
    };
    if directory.file_name()
        != Some(std::ffi::OsStr::new(&crate::api::safe_filename(
            &project.title,
            &suffix,
        )))
    {
        return Ok(());
    }
    reject_symlink(directory)?;
    match fs::remove_dir(directory) {
        Ok(()) => Ok(()),
        Err(error)
            if matches!(
                error.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::DirectoryNotEmpty
            ) =>
        {
            Ok(())
        }
        Err(error) => Err(CoreError::io(error)),
    }
}

pub(crate) fn private_options() -> OpenOptions {
    let options = OpenOptions::new();
    #[cfg(unix)]
    let options = {
        use std::os::unix::fs::OpenOptionsExt;
        let mut options = options;
        options.mode(0o600).custom_flags(libc::O_NOFOLLOW);
        options
    };
    options
}
pub(crate) fn private_dir(path: &Path) -> Result<()> {
    output_dir(path)?;
    crate::cookie::restrict_private(path, true)
}
/// Create output directories without changing permissions of user-owned parents.
pub(crate) fn output_dir(path: &Path) -> Result<()> {
    let mut existing = path;
    while !existing.try_exists().map_err(CoreError::io)? {
        existing = existing
            .parent()
            .ok_or_else(|| CoreError::new(ErrorCode::InvalidInput, "directory ancestor missing"))?;
    }
    ensure_real_dir(existing)?;
    fs::create_dir_all(path).map_err(CoreError::io)?;
    ensure_real_dir(path)
}
pub(crate) fn reject_symlink(path: &Path) -> Result<()> {
    match fs::symlink_metadata(path) {
        Ok(m) if is_link(&m) => Err(CoreError::new(
            ErrorCode::Conflict,
            "symlink artifact rejected",
        )),
        Ok(_) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(CoreError::io(e)),
    }
}
fn is_link(metadata: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if metadata.file_attributes() & 0x400 != 0 {
            return true;
        }
    }
    metadata.file_type().is_symlink()
}
fn ensure_real_dir(path: &Path) -> Result<()> {
    let mut current = PathBuf::new();
    for component in path.components() {
        current.push(component.as_os_str());
        let m = fs::symlink_metadata(&current).map_err(CoreError::io)?;
        if !m.is_dir() || is_link(&m) {
            return Err(CoreError::new(
                ErrorCode::Conflict,
                "directory symlink or non-directory rejected",
            ));
        }
    }
    Ok(())
}
pub(crate) fn atomic_json(path: &Path, value: &impl Serialize) -> Result<()> {
    reject_symlink(path)?;
    let parent = path
        .parent()
        .ok_or_else(|| CoreError::new(ErrorCode::InvalidInput, "checkpoint parent missing"))?;
    let mut tmp = tempfile::NamedTempFile::new_in(parent).map_err(CoreError::io)?;
    crate::cookie::restrict_private(tmp.path(), false)?;
    serde_json::to_writer(&mut tmp, value)
        .map_err(|_| CoreError::new(ErrorCode::Corruption, "checkpoint encoding"))?;
    tmp.flush().map_err(CoreError::io)?;
    tmp.as_file().sync_all().map_err(CoreError::io)?;
    tmp.persist(path).map_err(|e| CoreError::io(e.error))?;
    sync_directory(parent)
}
fn read_json<T: serde::de::DeserializeOwned>(path: &Path) -> Result<T> {
    if !migration_file_exists(path)? {
        return Err(CoreError::io(std::io::ErrorKind::NotFound.into()));
    }
    let file = private_options()
        .read(true)
        .open(path)
        .map_err(CoreError::io)?;
    if file.metadata().map_err(CoreError::io)?.len() > 16 * 1024 * 1024 {
        return Err(CoreError::new(
            ErrorCode::Corruption,
            "checkpoint too large",
        ));
    }
    serde_json::from_reader(file)
        .map_err(|_| CoreError::new(ErrorCode::Corruption, "checkpoint decoding"))
}
pub(crate) fn sync_directory(path: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        File::open(path)
            .and_then(|f| f.sync_all())
            .map_err(CoreError::io)?;
    }
    #[cfg(not(unix))]
    {
        let _ = path;
    }
    Ok(())
}
pub(crate) fn file_digest_cancel(
    path: &Path,
    cancel: &tokio_util::sync::CancellationToken,
) -> Result<(u64, String)> {
    let metadata = fs::symlink_metadata(path).map_err(CoreError::io)?;
    if !metadata.is_file() || is_link(&metadata) {
        return Err(CoreError::new(
            ErrorCode::Conflict,
            "non-file verification artifact rejected",
        ));
    }
    let mut file = private_options()
        .read(true)
        .open(path)
        .map_err(CoreError::io)?;
    let mut hasher = Sha256::new();
    let mut bytes = 0;
    let mut buffer = [0u8; 128 * 1024];
    loop {
        if cancel.is_cancelled() {
            return Err(CoreError::new(
                ErrorCode::Cancelled,
                "file verification cancelled",
            ));
        }
        let count = file.read(&mut buffer).map_err(CoreError::io)?;
        if count == 0 {
            break;
        }
        hasher.update(&buffer[..count]);
        bytes += count as u64;
    }
    Ok((bytes, format!("{:x}", hasher.finalize())))
}
pub(crate) fn verify_completion_cancel(
    record: &JobRecord,
    cancel: &tokio_util::sync::CancellationToken,
) -> Result<bool> {
    let Some(completion) = &record.completion else {
        return Ok(false);
    };
    let output = record
        .snapshot
        .plan
        .as_ref()
        .map(|p| &p.destination)
        .or_else(|| record.local.as_ref().map(|l| &l.output));
    let Some(output) = output else {
        return Ok(false);
    };
    if !output.try_exists().map_err(CoreError::io)? {
        return Ok(false);
    }
    if let Some(plan) = &record.snapshot.plan {
        let identity = crate::api::plan_fingerprint(plan)?;
        if identity != plan.fingerprint {
            return Err(CoreError::new(
                ErrorCode::Corruption,
                "stored media plan identity mismatch",
            ));
        }
        if completion.fingerprint != identity {
            return Ok(false);
        }
    }
    if !completion.promoted {
        let staging = staging_path(record)?;
        if !staging.try_exists().map_err(CoreError::io)?
            || !same_file::is_same_file(&staging, output).map_err(CoreError::io)?
        {
            return Ok(false);
        }
    }
    let (size, digest) = file_digest_cancel(output, cancel)?;
    Ok(size == completion.size && digest == completion.sha256)
}
/// Hard-link promotion is atomic and fails if the destination already exists.
/// Source and destination are required to share a filesystem.
pub(crate) fn promote(source: &Path, destination: &Path) -> Result<()> {
    reject_symlink(source)?;
    reject_symlink(destination)?;
    OpenOptions::new()
        .read(true)
        .write(cfg!(windows))
        .open(source)
        .and_then(|f| f.sync_all())
        .map_err(CoreError::io)?;
    fs::hard_link(source, destination).map_err(|e| {
        if e.kind() == std::io::ErrorKind::AlreadyExists {
            CoreError::new(ErrorCode::Conflict, "output already exists")
        } else {
            CoreError::io(e)
        }
    })?;
    sync_directory(
        destination
            .parent()
            .ok_or_else(|| CoreError::new(ErrorCode::InvalidInput, "output parent missing"))?,
    )?;
    // Keep the hard-link ownership proof until the promoted manifest is durable.
    Ok(())
}

pub(crate) fn staging_path(record: &JobRecord) -> Result<PathBuf> {
    let destination = record
        .snapshot
        .plan
        .as_ref()
        .map(|p| &p.destination)
        .or_else(|| record.local.as_ref().map(|l| &l.output))
        .ok_or_else(|| CoreError::new(ErrorCode::Corruption, "job has no output path"))?;
    let parent = destination
        .parent()
        .ok_or_else(|| CoreError::new(ErrorCode::InvalidInput, "output parent missing"))?;
    Ok(parent
        .join(format!(".bili-{}", record.snapshot.id))
        .join("remux.partial.mp4"))
}
pub(crate) fn prepare_staging(record: &JobRecord) -> Result<PathBuf> {
    let staging = staging_path(record)?;
    let directory = staging
        .parent()
        .ok_or_else(|| CoreError::new(ErrorCode::Corruption, "staging parent missing"))?;
    output_dir(
        directory
            .parent()
            .ok_or_else(|| CoreError::new(ErrorCode::InvalidInput, "output parent missing"))?,
    )?;
    if directory.try_exists().map_err(CoreError::io)? {
        ensure_real_dir(directory)?;
        let owner: JobId = read_json(&directory.join("owner.json"))?;
        if owner != record.snapshot.id {
            return Err(CoreError::new(
                ErrorCode::Conflict,
                "staging directory ownership mismatch",
            ));
        }
    } else {
        fs::create_dir(directory).map_err(CoreError::io)?;
        private_dir(directory)?;
        atomic_json(&directory.join("owner.json"), &record.snapshot.id)?;
    }
    reject_symlink(&staging)?;
    Ok(staging)
}
pub(crate) fn clean_staging(record: &JobRecord, dry_run: bool) -> Result<(Vec<PathBuf>, u64)> {
    let staging = staging_path(record)?;
    let directory = staging
        .parent()
        .ok_or_else(|| CoreError::new(ErrorCode::Corruption, "staging parent missing"))?
        .to_owned();
    if !directory.try_exists().map_err(CoreError::io)? {
        return Ok((Vec::new(), 0));
    }
    ensure_real_dir(&directory)?;
    let marker = directory.join("owner.json");
    let owner: JobId = read_json(&marker)?;
    if owner != record.snapshot.id {
        return Err(CoreError::new(
            ErrorCode::Conflict,
            "staging directory ownership mismatch",
        ));
    }
    let mut paths = Vec::new();
    let mut bytes = 0;
    for path in [staging, marker] {
        reject_symlink(&path)?;
        if let Ok(metadata) = fs::metadata(&path) {
            if !metadata.is_file() {
                return Err(CoreError::new(
                    ErrorCode::Conflict,
                    "non-file staging artifact",
                ));
            }
            bytes += metadata.len();
            paths.push(path.clone());
            if !dry_run {
                fs::remove_file(path).map_err(CoreError::io)?;
            }
        }
    }
    if !dry_run {
        fs::remove_dir(directory).map_err(CoreError::io)?;
    }
    Ok((paths, bytes))
}

#[derive(PartialEq, Eq, Serialize, Deserialize)]
struct ComponentArtifact {
    schema_version: u32,
    destination: PathBuf,
    identity: String,
    size: u64,
    sha256: String,
    staging: String,
    promoted: bool,
}

fn legacy_component_manifest(path: &Path) -> Result<PathBuf> {
    let name = path
        .file_name()
        .ok_or_else(|| CoreError::new(ErrorCode::InvalidInput, "component filename missing"))?;
    let parent = path
        .parent()
        .ok_or_else(|| CoreError::new(ErrorCode::InvalidInput, "component parent missing"))?;
    Ok(parent.join(format!(
        ".bili-sidecar-{:x}.json",
        Sha256::digest(name.as_encoded_bytes())
    )))
}
fn component_manifest(path: &Path, state_dir: &Path) -> Result<PathBuf> {
    if !path.is_absolute() || !state_dir.is_absolute() {
        return Err(CoreError::new(
            ErrorCode::InvalidInput,
            "component paths must be absolute",
        ));
    }
    Ok(state_dir.join("components").join(format!(
        "{:x}.json",
        Sha256::digest(path.as_os_str().as_encoded_bytes())
    )))
}
fn component_guard(path: &Path, state_dir: &Path) -> Result<(PathBuf, File)> {
    if !path.is_absolute() {
        return Err(CoreError::new(
            ErrorCode::InvalidInput,
            "component path must be absolute",
        ));
    }
    let parent = path
        .parent()
        .ok_or_else(|| CoreError::new(ErrorCode::InvalidInput, "component parent missing"))?;
    output_dir(parent)?;
    reject_symlink(path)?;
    let manifest = component_manifest(path, state_dir)?;
    private_dir(
        manifest
            .parent()
            .ok_or_else(|| CoreError::new(ErrorCode::InvalidInput, "component store missing"))?,
    )?;
    let lock_path = manifest.with_extension("lock");
    let lock = component_lock(&lock_path)?;
    migrate_component_manifest(path, &manifest)?;
    Ok((manifest, lock))
}
fn component_lock(lock_path: &Path) -> Result<File> {
    reject_symlink(lock_path)?;
    let lock = private_options()
        .read(true)
        .write(true)
        .create(true)
        .open(lock_path)
        .map_err(CoreError::io)?;
    crate::cookie::restrict_private(lock_path, false)?;
    FileExt::try_lock_exclusive(&lock).map_err(|error| {
        if error.raw_os_error() == fs2::lock_contended_error().raw_os_error() {
            CoreError::new(ErrorCode::Busy, "component writer is active")
        } else {
            CoreError::io(error)
        }
    })?;
    Ok(lock)
}

fn migrate_component_manifest(path: &Path, manifest: &Path) -> Result<()> {
    let legacy = legacy_component_manifest(path)?;
    let legacy_lock = legacy.with_extension("lock");
    if !legacy.try_exists().map_err(CoreError::io)?
        && !legacy_lock.try_exists().map_err(CoreError::io)?
    {
        return Ok(());
    }
    let guard = component_lock(&legacy_lock)?;
    if let Some(artifact) = load_component(path, &legacy, None)? {
        if let Some(current) = load_component(path, manifest, None)? {
            if artifact != current {
                return Err(CoreError::new(
                    ErrorCode::Conflict,
                    "component ownership migration differs",
                ));
            }
        } else {
            atomic_json(manifest, &artifact)?;
        }
        fs::remove_file(&legacy).map_err(CoreError::io)?;
    } else if !manifest.try_exists().map_err(CoreError::io)? {
        return Ok(());
    }
    if guard.metadata().map_err(CoreError::io)?.len() != 0 {
        return Err(CoreError::new(
            ErrorCode::Conflict,
            "component legacy lock is not empty",
        ));
    }
    drop(guard);
    fs::remove_file(legacy_lock).map_err(CoreError::io)?;
    sync_directory(
        path.parent()
            .ok_or_else(|| CoreError::new(ErrorCode::InvalidInput, "component parent missing"))?,
    )
}
fn load_component(
    path: &Path,
    manifest: &Path,
    identity: Option<&str>,
) -> Result<Option<ComponentArtifact>> {
    if !manifest.try_exists().map_err(CoreError::io)? {
        return Ok(None);
    }
    let artifact: ComponentArtifact = read_json(manifest)?;
    let valid_stage = artifact
        .staging
        .strip_prefix(".bili-sidecar-")
        .and_then(|name| name.strip_suffix(".partial"))
        .is_some_and(|name| uuid::Uuid::parse_str(name).is_ok());
    if artifact.schema_version != SCHEMA
        || artifact.destination.as_os_str()
            != path.file_name().ok_or_else(|| {
                CoreError::new(ErrorCode::InvalidInput, "component filename missing")
            })?
        || !valid_stage
        || artifact.sha256.len() != 64
        || !artifact.sha256.bytes().all(|byte| byte.is_ascii_hexdigit())
    {
        return Err(CoreError::new(
            ErrorCode::Corruption,
            "component ownership manifest is invalid",
        ));
    }
    if identity.is_some_and(|identity| artifact.identity != identity) {
        return Err(CoreError::new(
            ErrorCode::Conflict,
            "component identity differs",
        ));
    }
    Ok(Some(artifact))
}
fn finish_component(
    path: &Path,
    manifest: &Path,
    artifact: &mut ComponentArtifact,
    cancel: &tokio_util::sync::CancellationToken,
) -> Result<bool> {
    let parent = path
        .parent()
        .ok_or_else(|| CoreError::new(ErrorCode::InvalidInput, "component parent missing"))?;
    let staging = parent.join(&artifact.staging);
    reject_symlink(&staging)?;
    reject_symlink(path)?;
    let output_exists = path.try_exists().map_err(CoreError::io)?;
    if !output_exists && !staging.try_exists().map_err(CoreError::io)? {
        return Ok(false);
    }
    if output_exists
        && !artifact.promoted
        && (!staging.try_exists().map_err(CoreError::io)?
            || !same_file::is_same_file(&staging, path).map_err(CoreError::io)?)
    {
        return Err(CoreError::new(
            ErrorCode::Conflict,
            "component lacks owned promotion proof",
        ));
    }
    let (size, sha256) = file_digest_cancel(if output_exists { path } else { &staging }, cancel)?;
    if size != artifact.size || sha256 != artifact.sha256 {
        return Err(CoreError::new(
            ErrorCode::Corruption,
            "owned component content changed",
        ));
    }
    if !output_exists {
        if cancel.is_cancelled() {
            return Err(CoreError::new(
                ErrorCode::Cancelled,
                "component publication cancelled",
            ));
        }
        promote(&staging, path)?;
    }
    if !artifact.promoted || !output_exists {
        artifact.promoted = true;
        atomic_json(manifest, artifact)?;
    }
    if staging.try_exists().map_err(CoreError::io)? {
        if !same_file::is_same_file(&staging, path).map_err(CoreError::io)? {
            return Err(CoreError::new(
                ErrorCode::Conflict,
                "component staging ownership mismatch",
            ));
        }
        fs::remove_file(staging).map_err(CoreError::io)?;
        sync_directory(parent)?;
    }
    Ok(true)
}

/// Verify/recover a prior successful component without trusting its filename.
pub(crate) fn component_exists(
    path: &Path,
    identity: &str,
    cancel: &tokio_util::sync::CancellationToken,
    state_dir: &Path,
) -> Result<bool> {
    if cancel.is_cancelled() {
        return Err(CoreError::new(
            ErrorCode::Cancelled,
            "component verification cancelled",
        ));
    }
    let (manifest, _guard) = component_guard(path, state_dir)?;
    match load_component(path, &manifest, Some(identity))? {
        Some(mut artifact) => finish_component(path, &manifest, &mut artifact, cancel),
        None if path.try_exists().map_err(CoreError::io)? => Err(CoreError::new(
            ErrorCode::Conflict,
            "unowned component output exists",
        )),
        None => Ok(false),
    }
}

/// Check a path already acknowledged in the durable component result list.
pub(crate) fn verify_component(
    path: &Path,
    cancel: &tokio_util::sync::CancellationToken,
    state_dir: &Path,
) -> Result<bool> {
    if cancel.is_cancelled() {
        return Err(CoreError::new(
            ErrorCode::Cancelled,
            "component verification cancelled",
        ));
    }
    let (manifest, _guard) = component_guard(path, state_dir)?;
    match load_component(path, &manifest, None)? {
        Some(mut artifact) => finish_component(path, &manifest, &mut artifact, cancel),
        None if path.try_exists().map_err(CoreError::io)? => Err(CoreError::new(
            ErrorCode::Conflict,
            "unowned component output exists",
        )),
        None => Ok(false),
    }
}

/// Persist ownership before no-clobber publication; retry reuses verified bytes.
pub(crate) fn write_component(
    path: &Path,
    bytes: &[u8],
    identity: &str,
    cancel: &tokio_util::sync::CancellationToken,
    state_dir: &Path,
) -> Result<()> {
    if cancel.is_cancelled() {
        return Err(CoreError::new(
            ErrorCode::Cancelled,
            "component write cancelled",
        ));
    }
    let (manifest, _guard) = component_guard(path, state_dir)?;
    if let Some(mut artifact) = load_component(path, &manifest, Some(identity))? {
        if finish_component(path, &manifest, &mut artifact, cancel)? {
            return Ok(());
        }
    } else if path.try_exists().map_err(CoreError::io)? {
        return Err(CoreError::new(
            ErrorCode::Conflict,
            "unowned component output exists",
        ));
    }
    let staging_name = format!(".bili-sidecar-{}.partial", uuid::Uuid::new_v4());
    let staging = path
        .parent()
        .ok_or_else(|| CoreError::new(ErrorCode::InvalidInput, "component parent missing"))?
        .join(&staging_name);
    let mut file = private_options()
        .write(true)
        .create_new(true)
        .open(&staging)
        .map_err(CoreError::io)?;
    let prepared = (|| {
        crate::cookie::restrict_private(&staging, false)?;
        let mut hash = Sha256::new();
        for chunk in bytes.chunks(1024 * 1024) {
            if cancel.is_cancelled() {
                return Err(CoreError::new(
                    ErrorCode::Cancelled,
                    "component write cancelled",
                ));
            }
            file.write_all(chunk).map_err(CoreError::io)?;
            hash.update(chunk);
        }
        file.sync_all().map_err(CoreError::io)?;
        drop(file);
        let mut artifact = ComponentArtifact {
            schema_version: SCHEMA,
            destination: PathBuf::from(path.file_name().ok_or_else(|| {
                CoreError::new(ErrorCode::InvalidInput, "component filename missing")
            })?),
            identity: identity.into(),
            size: bytes.len() as u64,
            sha256: format!("{:x}", hash.finalize()),
            staging: staging_name,
            promoted: false,
        };
        atomic_json(&manifest, &artifact)?;
        finish_component(path, &manifest, &mut artifact, cancel).map(|_| ())
    })();
    // A committed manifest owns its stage even if promotion was interrupted.
    if prepared.is_err() {
        let stage_is_owned = match read_json::<ComponentArtifact>(&manifest) {
            Ok(artifact) => staging.file_name() == Some(std::ffi::OsStr::new(&artifact.staging)),
            Err(_) => manifest.try_exists().map_err(CoreError::io)?,
        };
        if !stage_is_owned {
            let _ = fs::remove_file(staging);
        }
    }
    prepared
}

#[cfg(test)]
mod tests {
    use super::*;
    fn local_record(root: &Path) -> JobRecord {
        JobRecord {
            schema_version: 1,
            checkpoint_revision: 0,
            components_pending: false,
            snapshot: JobSnapshot {
                id: JobId::new(),
                revision: 1,
                plan: None,
                phase: JobPhase::Committing,
                downloaded: 0,
                total: None,
                output: None,
                skipped: false,
                error: None,
                components: Vec::new(),
                created_at: None,
            },
            resources: Vec::new(),
            completion: None,
            local: Some(LocalMerge {
                video: root.join("original"),
                audio: None,
                output: root.join("final.mp4"),
            }),
        }
    }
    fn completed_record(root: &Path) -> JobRecord {
        let mut record = local_record(root);
        let output = record.local.as_ref().unwrap().output.clone();
        fs::write(&output, b"completed fixture bytes").unwrap();
        let (size, sha256) =
            file_digest_cancel(&output, &tokio_util::sync::CancellationToken::new()).unwrap();
        record.completion = Some(Completion {
            sha256,
            size,
            fingerprint: format!("manual:{}", record.snapshot.id),
            promoted: true,
        });
        record.snapshot.phase = JobPhase::Completed;
        record.snapshot.output = Some(output);
        record
    }

    #[cfg(any(target_os = "linux", windows))]
    #[test]
    fn legacy_import_preserves_committed_history_resources_and_component_proofs() {
        let root = tempfile::tempdir().unwrap();
        let source = root.path().join("legacy");
        let target = root.path().join("state");
        let journal = Journal::open(&source, StateMode::ReadWrite).unwrap();
        let mut job = completed_record(root.path());
        let output = job.snapshot.output.clone().unwrap();
        job.snapshot.phase = JobPhase::Paused;
        job.resources.push(ResourceRecord {
            name: "resource-0.media".into(),
            identity: "selected-stream".into(),
        });
        let component = root.path().join("final.en.srt");
        let cancel = tokio_util::sync::CancellationToken::new();
        write_component(
            &component,
            b"subtitle",
            "component-identity",
            &cancel,
            &source,
        )
        .unwrap();
        job.snapshot.components.push(ComponentResult {
            name: "Subtitle".into(),
            path: Some(component.clone()),
            error: None,
            omissions: 0,
        });
        let id = job.snapshot.id;
        let resource = journal.owned_file(id, "resource-0.media").unwrap();
        fs::write(&resource, b"partial").unwrap();
        atomic_json(
            &resource.with_file_name("resource-0.media.checkpoint.json"),
            &ResourceCheckpoint {
                durable_bytes: 7,
                expected_total: Some(15),
                strong_etag: Some("\"fixture\"".into()),
                sha256: None,
                complete: false,
            },
        )
        .unwrap();
        journal
            .save(1, std::slice::from_mut(&mut job), None)
            .unwrap();
        let orphan = journal.job_dir(JobId::new()).unwrap();
        atomic_json(&orphan.join("job-1.json"), &job).unwrap();
        atomic_json(&resource.with_file_name("job-2.json"), &job).unwrap();
        fs::write(source.join("unmanaged"), b"do not import").unwrap();
        drop(journal);

        import_legacy_state(&source, &target).unwrap();
        let imported = Journal::open(&target, StateMode::ReadOnly).unwrap();
        let (revision, jobs) = imported.load().unwrap();
        assert_eq!((revision, jobs.len()), (1, 1));
        assert_eq!(jobs[0].snapshot.id, id);
        assert_eq!(jobs[0].snapshot.phase, JobPhase::Paused);
        assert_eq!(jobs[0].snapshot.output.as_deref(), Some(output.as_path()));
        assert_eq!(jobs[0].local.as_ref().unwrap().output, output);
        assert_eq!(
            jobs[0].snapshot.components[0].path.as_deref(),
            Some(component.as_path())
        );
        assert!(verify_component(&component, &cancel, &target).unwrap());
        let copied = imported.owned_file(id, "resource-0.media").unwrap();
        assert_eq!(fs::read(&copied).unwrap(), b"partial");
        assert_eq!(
            crate::download::load_checkpoint(&copied)
                .unwrap()
                .durable_bytes,
            7
        );
        assert!(!target
            .join("jobs")
            .join(orphan.file_name().unwrap())
            .exists());
        assert!(!copied.with_file_name("job-2.json").exists());
        assert!(!target.join("unmanaged").exists());
        assert!(source.join("queue.json").exists());
        assert!(orphan.join("job-1.json").exists());
        assert_eq!(fs::read(resource).unwrap(), b"partial");
    }

    #[test]
    fn legacy_import_does_not_create_source_locks_or_replace_existing_target() {
        let root = tempfile::tempdir().unwrap();
        let source = root.path().join("legacy");
        let target = root.path().join("state");
        let journal = Journal::open(&source, StateMode::ReadWrite).unwrap();
        import_legacy_state(&source, &target).unwrap();
        assert!(!target.exists());
        journal.save(1, &mut [], None).unwrap();
        assert_eq!(
            import_legacy_state(&source, &target).unwrap_err().code,
            ErrorCode::Busy
        );
        assert!(!target.exists());
        drop(journal);
        fs::create_dir(&target).unwrap();
        import_legacy_state(&source, &target).unwrap();
        assert!(target.read_dir().unwrap().next().is_none());
        #[cfg(any(target_os = "linux", windows))]
        {
            let stage = root.path().join("staging");
            fs::create_dir(&stage).unwrap();
            fs::write(stage.join("queue.json"), b"staged index").unwrap();
            assert!(publish_migrated_state(&stage, &target).is_err());
            assert!(target.read_dir().unwrap().next().is_none());
        }
        fs::remove_dir(&target).unwrap();
        let lock = source.join("writer.lock");
        fs::remove_file(&lock).unwrap();
        assert_eq!(
            import_legacy_state(&source, &target).unwrap_err().code,
            ErrorCode::Busy
        );
        assert!(!target.exists());
        assert!(!lock.exists());
    }

    #[cfg(unix)]
    #[test]
    fn legacy_import_rejects_linked_job_directories_without_publishing_state() {
        use std::os::unix::fs::symlink;
        let root = tempfile::tempdir().unwrap();
        let source = root.path().join("legacy");
        let target = root.path().join("state");
        let journal = Journal::open(&source, StateMode::ReadWrite).unwrap();
        let mut job = local_record(root.path());
        let job_dir = journal.job_dir(job.snapshot.id).unwrap();
        journal
            .save(1, std::slice::from_mut(&mut job), None)
            .unwrap();
        drop(journal);
        let moved = root.path().join("linked-job");
        fs::rename(&job_dir, &moved).unwrap();
        symlink(&moved, &job_dir).unwrap();
        assert_eq!(
            import_legacy_state(&source, &target).unwrap_err().code,
            ErrorCode::Conflict
        );
        assert!(!target.exists());
        assert!(moved.join("job-1.json").exists());
    }

    #[test]
    fn completed_file_removal_checks_ownership_and_keeps_unrelated_files() {
        let root = tempfile::tempdir().unwrap();
        let mut record = completed_record(root.path());
        let output = record.snapshot.output.clone().unwrap();
        let subtitle = root.path().join("final.zh.srt");
        write_component(
            &subtitle,
            b"subtitle",
            "fixture/subtitle",
            &tokio_util::sync::CancellationToken::new(),
            &root.path().join("state"),
        )
        .unwrap();
        record.snapshot.components.push(ComponentResult {
            name: "subtitle".into(),
            path: Some(subtitle.clone()),
            error: None,
            omissions: 0,
        });
        let unrelated = root.path().join("notes.txt");
        fs::write(&unrelated, b"keep me").unwrap();
        let recover = root.path().join("recovery");
        fs::create_dir(&recover).unwrap();
        let report = recycle_outputs_with(
            &[record.clone()],
            |paths| {
                assert_eq!(paths, &[output.clone(), subtitle.clone()]);
                for path in paths {
                    fs::rename(path, recover.join(path.file_name().unwrap()))
                        .map_err(CoreError::io)?;
                }
                Ok(())
            },
            &root.path().join("state"),
        )
        .unwrap();
        assert_eq!(report.removed, vec![record.snapshot.id]);
        assert_eq!(report.recycled.len(), 2);
        assert!(report.errors.is_empty());
        assert_eq!(fs::read(&unrelated).unwrap(), b"keep me");
        assert!(recover.join("final.mp4").exists());
        assert!(recover.join("final.zh.srt").exists());
    }
    #[test]
    fn modified_or_unowned_output_is_preserved_and_failed_trash_keeps_record() {
        let root = tempfile::tempdir().unwrap();
        let record = completed_record(root.path());
        let output = record.snapshot.output.as_ref().unwrap();
        fs::write(output, b"replacement bytes").unwrap();
        let report = recycle_outputs_with(
            std::slice::from_ref(&record),
            |_| panic!("must not recycle changed bytes"),
            &root.path().join("state"),
        )
        .unwrap();
        assert!(report.removed.is_empty());
        assert_eq!(report.errors[0].code, ErrorCode::Conflict);
        assert_eq!(fs::read(output).unwrap(), b"replacement bytes");
        let record = completed_record(root.path());
        let report = recycle_outputs_with(
            std::slice::from_ref(&record),
            |_| {
                Err(CoreError::new(
                    ErrorCode::Filesystem,
                    "test trash unavailable",
                ))
            },
            &root.path().join("state"),
        )
        .unwrap();
        assert!(report.removed.is_empty());
        assert!(report.recycled.is_empty());
        assert_eq!(report.errors[0].code, ErrorCode::Filesystem);
        assert!(output.exists());
        let mut unowned = record.clone();
        unowned.completion = None;
        assert_eq!(
            removal_files(&unowned, &root.path().join("state"))
                .unwrap_err()
                .code,
            ErrorCode::Conflict
        );
    }
    #[test]
    fn recycle_inspection_errors_never_claim_missing_files_or_remove_records() {
        let root = tempfile::tempdir().unwrap();
        let record = completed_record(root.path());
        let output = record.snapshot.output.clone().unwrap();
        let report = recycle_outputs_checked(
            &[record],
            |_| Ok(()),
            |_| {
                Err(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    "fixture metadata failure",
                ))
            },
            &root.path().join("state"),
        )
        .unwrap();
        assert!(report.removed.is_empty());
        assert!(report.recycled.is_empty());
        assert_eq!(report.errors[0].code, ErrorCode::Filesystem);
        assert_eq!(fs::read(output).unwrap(), b"completed fixture bytes");
    }
    #[test]
    fn partial_recycle_reports_only_confirmed_moved_files_and_retains_the_record() {
        let root = tempfile::tempdir().unwrap();
        let mut record = completed_record(root.path());
        let output = record.snapshot.output.clone().unwrap();
        let subtitle = root.path().join("final.srt");
        write_component(
            &subtitle,
            b"subtitle",
            "fixture/partial",
            &tokio_util::sync::CancellationToken::new(),
            &root.path().join("state"),
        )
        .unwrap();
        record.snapshot.components.push(ComponentResult {
            name: "subtitle".into(),
            path: Some(subtitle.clone()),
            error: None,
            omissions: 0,
        });
        let recovery = root.path().join("recoverable-output.mp4");
        let report = recycle_outputs_with(
            &[record],
            |paths| {
                assert_eq!(paths, &[output.clone(), subtitle.clone()]);
                fs::rename(&output, &recovery).map_err(CoreError::io)?;
                Err(CoreError::new(
                    ErrorCode::Filesystem,
                    "fixture partial recycle",
                ))
            },
            &root.path().join("state"),
        )
        .unwrap();
        assert!(report.removed.is_empty());
        assert_eq!(report.recycled, vec![output]);
        assert_eq!(report.errors[0].code, ErrorCode::Filesystem);
        assert_eq!(fs::read(&recovery).unwrap(), b"completed fixture bytes");
        assert_eq!(fs::read(&subtitle).unwrap(), b"subtitle");
    }
    #[test]
    fn missing_legacy_admission_time_stays_unknown_after_deserialization() {
        let root = tempfile::tempdir().unwrap();
        let record = local_record(root.path());
        let mut value = serde_json::to_value(&record).unwrap();
        value["snapshot"]
            .as_object_mut()
            .unwrap()
            .remove("created_at");
        let restored: JobRecord = serde_json::from_value(value).unwrap();
        assert_eq!(restored.snapshot.created_at, None);
    }
    #[test]
    fn promotion_recovery_requires_owned_hard_link_not_merely_matching_bytes() {
        let root = tempfile::tempdir().unwrap();
        let mut job = local_record(root.path());
        let cancel = tokio_util::sync::CancellationToken::new();
        let source = prepare_staging(&job).unwrap();
        fs::write(&source, b"verified-media").unwrap();
        let (size, sha256) = file_digest_cancel(&source, &cancel).unwrap();
        job.completion = Some(Completion {
            size,
            sha256,
            fingerprint: format!("manual:{}", job.snapshot.id),
            promoted: false,
        });
        let output = &job.local.as_ref().unwrap().output;
        fs::write(output, b"verified-media").unwrap();
        assert!(!verify_completion_cancel(&job, &cancel).unwrap());
        assert_eq!(
            promote(&source, output).unwrap_err().code,
            ErrorCode::Conflict
        );
        assert_eq!(fs::read(&source).unwrap(), b"verified-media");
        fs::remove_file(output).unwrap();
        promote(&source, output).unwrap();
        assert!(source.exists());
        assert!(verify_completion_cancel(&job, &cancel).unwrap());
        job.completion.as_mut().unwrap().promoted = true;
        clean_staging(&job, false).unwrap();
        assert!(verify_completion_cancel(&job, &cancel).unwrap());
        fs::write(output, b"same-length-BAD").unwrap();
        assert!(!verify_completion_cancel(&job, &cancel).unwrap());
    }
    #[test]
    fn cleanup_is_exact_owned_and_preserves_resumable_and_unmanaged_data() {
        let root = tempfile::tempdir().unwrap();
        let journal = Journal::open(&root.path().join("state"), StateMode::ReadWrite).unwrap();
        let mut job = local_record(root.path());
        job.snapshot.phase = JobPhase::Paused;
        job.resources.push(ResourceRecord {
            name: "resource-0.media".into(),
            identity: "selected-stream".into(),
        });
        let owned = journal
            .owned_file(job.snapshot.id, "resource-0.media")
            .unwrap();
        fs::write(&owned, b"partial").unwrap();
        let unrelated = owned.parent().unwrap().join("user-notes");
        fs::write(&unrelated, b"leave").unwrap();
        let original = &job.local.as_ref().unwrap().video;
        fs::write(original, b"source").unwrap();
        let mut request = CleanupRequest {
            job: Some(job.snapshot.id),
            abandoned: false,
            include_resumable: false,
            dry_run: false,
        };
        assert!(journal.clean(&job, &request).paths.is_empty());
        assert!(owned.exists());
        request.include_resumable = true;
        request.dry_run = true;
        let dry = journal.clean(&job, &request);
        assert!(dry.paths.contains(&owned));
        assert!(owned.exists());
        request.dry_run = false;
        let removed = journal.clean(&job, &request);
        assert!(removed.errors.is_empty());
        assert!(!owned.exists());
        assert_eq!(fs::read(unrelated).unwrap(), b"leave");
        assert_eq!(fs::read(original).unwrap(), b"source");
    }
}

#[cfg(test)]
mod revision_recovery_tests {
    use super::*;
    #[test]
    fn half_written_new_record_cannot_replace_acknowledged_index_capture() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("state");
        let journal = Journal::open(&path, StateMode::ReadWrite).unwrap();
        let id = JobId::new();
        let mut jobs = vec![JobRecord {
            schema_version: 1,
            checkpoint_revision: 0,
            components_pending: false,
            snapshot: JobSnapshot {
                id,
                revision: 1,
                plan: None,
                phase: JobPhase::Paused,
                downloaded: 0,
                total: None,
                output: None,
                skipped: false,
                error: None,
                components: Vec::new(),
                created_at: None,
            },
            resources: Vec::new(),
            completion: None,
            local: Some(LocalMerge {
                video: root.path().join("original"),
                audio: None,
                output: root.path().join("final"),
            }),
        }];
        journal.save(1, &mut jobs, None).unwrap();
        let mut interrupted = jobs[0].clone();
        interrupted.checkpoint_revision = 2;
        interrupted.snapshot.revision = 2;
        interrupted.snapshot.phase = JobPhase::Queued;
        // Exact crash window: new record durable; atomic index replacement has
        // not happened. Old mutable job.json protocol lost its old version here.
        atomic_json(
            &journal.job_dir(id).unwrap().join("job-2.json"),
            &interrupted,
        )
        .unwrap();
        let reader = Journal::open(&path, StateMode::ReadOnly).unwrap();
        let (revision, capture) = reader.load().unwrap();
        assert_eq!(revision, 1);
        assert_eq!(capture[0].snapshot.phase, JobPhase::Paused);
        drop(reader);
        drop(journal);
        let recovered = Journal::open(&path, StateMode::ReadWrite).unwrap();
        let (revision, mut capture) = recovered.load().unwrap();
        assert_eq!(revision, 1);
        assert_eq!(capture[0].snapshot.phase, JobPhase::Paused);
        capture[0].snapshot.revision = 2;
        recovered.save(2, &mut capture, None).unwrap();
        assert_eq!(
            recovered.load().unwrap().1[0].snapshot.phase,
            JobPhase::Paused
        );
    }
}

#[cfg(test)]
mod component_tests {
    use super::*;
    use tokio_util::sync::CancellationToken;
    #[test]
    fn component_writer_contention_is_busy_and_other_file_errors_remain_filesystem() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("en.srt");
        let (manifest, guard) = component_guard(&path, &root.path().join("state")).unwrap();
        assert_eq!(
            component_guard(&path, &root.path().join("state"))
                .unwrap_err()
                .code,
            ErrorCode::Busy
        );
        drop(guard);
        let (_, replacement) = component_guard(&path, &root.path().join("state")).unwrap();
        drop(replacement);
        let lock_path = manifest.with_extension("lock");
        fs::remove_file(&lock_path).unwrap();
        fs::create_dir(&lock_path).unwrap();
        assert_eq!(
            component_guard(&path, &root.path().join("state"))
                .unwrap_err()
                .code,
            ErrorCode::Filesystem
        );
    }
    #[test]
    fn retry_reuses_verified_owned_component_but_not_unrelated_or_modified_files() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("en.srt");
        let cancel = CancellationToken::new();
        write_component(
            &path,
            b"original snapshot",
            "part:1/track:2/srt",
            &cancel,
            &root.path().join("state"),
        )
        .unwrap();
        write_component(
            &path,
            b"new live snapshot",
            "part:1/track:2/srt",
            &cancel,
            &root.path().join("state"),
        )
        .unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"original snapshot");
        assert!(component_exists(
            &path,
            "part:1/track:2/srt",
            &cancel,
            &root.path().join("state")
        )
        .unwrap());
        assert!(verify_component(&path, &cancel, &root.path().join("state")).unwrap());
        assert_eq!(
            write_component(
                &path,
                b"other track",
                "part:1/track:3/srt",
                &cancel,
                &root.path().join("state")
            )
            .unwrap_err()
            .code,
            ErrorCode::Conflict
        );
        fs::write(&path, b"modified output").unwrap();
        assert_eq!(
            component_exists(
                &path,
                "part:1/track:2/srt",
                &cancel,
                &root.path().join("state")
            )
            .unwrap_err()
            .code,
            ErrorCode::Corruption
        );
        assert_eq!(
            verify_component(&path, &cancel, &root.path().join("state"))
                .unwrap_err()
                .code,
            ErrorCode::Corruption
        );
        let unrelated = root.path().join("unrelated.ass");
        fs::write(&unrelated, b"equal bytes").unwrap();
        assert_eq!(
            write_component(
                &unrelated,
                b"equal bytes",
                "part:1/ass",
                &cancel,
                &root.path().join("state")
            )
            .unwrap_err()
            .code,
            ErrorCode::Conflict
        );
        assert_eq!(fs::read(unrelated).unwrap(), b"equal bytes");
    }
    #[test]
    fn interrupted_component_promotion_requires_surviving_owned_hard_link_proof() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("pool.xml");
        let cancel = CancellationToken::new();
        let stage_name = format!(".bili-sidecar-{}.partial", uuid::Uuid::new_v4());
        let stage = root.path().join(&stage_name);
        fs::write(&stage, b"complete pool").unwrap();
        let (size, sha256) = file_digest_cancel(&stage, &cancel).unwrap();
        let manifest = component_manifest(&path, &root.path().join("state")).unwrap();
        private_dir(manifest.parent().unwrap()).unwrap();
        let artifact = ComponentArtifact {
            schema_version: SCHEMA,
            destination: PathBuf::from("pool.xml"),
            identity: "part:1/xml".into(),
            size,
            sha256,
            staging: stage_name,
            promoted: false,
        };
        atomic_json(&manifest, &artifact).unwrap();
        fs::write(&path, b"complete pool").unwrap();
        assert_eq!(
            component_exists(&path, "part:1/xml", &cancel, &root.path().join("state"))
                .unwrap_err()
                .code,
            ErrorCode::Conflict
        );
        fs::remove_file(&path).unwrap();
        fs::hard_link(&stage, &path).unwrap();
        assert!(
            component_exists(&path, "part:1/xml", &cancel, &root.path().join("state")).unwrap()
        );
        assert!(!stage.exists());
        assert!(read_json::<ComponentArtifact>(&manifest).unwrap().promoted);
    }
    #[test]
    fn cancelled_component_never_claims_unrelated_output() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("subtitle.srt");
        let cancel = CancellationToken::new();
        cancel.cancel();
        assert_eq!(
            write_component(
                &path,
                b"content",
                "part:1/srt",
                &cancel,
                &root.path().join("state")
            )
            .unwrap_err()
            .code,
            ErrorCode::Cancelled
        );
        assert!(!path.exists());
        assert!(!component_manifest(&path, &root.path().join("state"))
            .unwrap()
            .exists());
    }

    #[test]
    fn component_metadata_stays_private_and_same_names_in_different_folders_do_not_collide() {
        let root = tempfile::tempdir().unwrap();
        let store = root.path().join("state");
        let cancel = CancellationToken::new();
        for (folder, bytes) in [("one", b"first".as_slice()), ("two", b"second".as_slice())] {
            let output = root.path().join(folder).join("subtitle.srt");
            write_component(&output, bytes, folder, &cancel, &store).unwrap();
            assert!(component_exists(&output, folder, &cancel, &store).unwrap());
            assert_eq!(fs::read(&output).unwrap(), bytes);
            assert_eq!(fs::read_dir(output.parent().unwrap()).unwrap().count(), 1);
        }
        assert_eq!(fs::read_dir(store.join("components")).unwrap().count(), 4);
    }

    #[test]
    fn legacy_component_proof_moves_to_state_without_losing_ownership_or_snapshot_bytes() {
        let root = tempfile::tempdir().unwrap();
        let store = root.path().join("state");
        let output = root.path().join("output").join("subtitle.srt");
        let cancel = CancellationToken::new();
        write_component(&output, b"preserved", "same component", &cancel, &store).unwrap();
        let manifest = component_manifest(&output, &store).unwrap();
        let legacy = legacy_component_manifest(&output).unwrap();
        fs::rename(&manifest, &legacy).unwrap();
        fs::write(legacy.with_extension("lock"), b"").unwrap();
        assert!(component_exists(&output, "same component", &cancel, &store).unwrap());
        assert!(manifest.exists());
        assert!(!legacy.exists());
        assert!(!legacy.with_extension("lock").exists());
        write_component(&output, b"new snapshot", "same component", &cancel, &store).unwrap();
        assert_eq!(fs::read(&output).unwrap(), b"preserved");
        assert_eq!(fs::read_dir(output.parent().unwrap()).unwrap().count(), 1);
    }
}
