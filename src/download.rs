//! Download manager: the portable replacement for Windows BITS.
//!
//! One job at a time (as in the original). Files are fetched sequentially into `<name>.part`
//! (with a small `.part.meta` sidecar naming the Plex item and its size) and renamed when complete.
//! Pause drops the connection and keeps the `.part` file; resume continues with an HTTP `Range`
//! request. A failed download keeps its `.part` file and is retried automatically; only Cancel
//! deletes partial files (finished files are always kept).

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Context, Result};
use futures_util::StreamExt;
use reqwest::header::RANGE;
use reqwest::StatusCode;
use serde::Serialize;
use tokio::io::AsyncWriteExt;
use tokio::sync::watch;

use crate::config::{Logger, Tuning};
use crate::recovery::{DownloadRequest, Pending, State as RecoveryState, Store};
use crate::plex::{check_part_key, Plan, PlexServer, Scope};
use crate::storage::{publish, Dir};
use std::collections::HashSet;
use tokio::io::AsyncReadExt;

/// How long to wait for the server to start sending (original: 30 s).
const START_TIMEOUT: Duration = Duration::from_secs(30);
/// Partial files nobody resumed for this long are removed at startup.
pub(crate) const ORPHAN_MAX_AGE: Duration = Duration::from_secs(7 * 24 * 3600);
/// Free space that must remain after the download.
const SPACE_MARGIN: u64 = 64 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Ctl {
    Run,
    Pause,
    Cancel,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum JobState {
    Idle,
    Preparing,
    Transferring,
    Finalizing,
    Paused,
    Completed,
    Failed,
    Cancelled,
}

impl JobState {
    fn is_active(self) -> bool {
        matches!(self, JobState::Preparing | JobState::Transferring | JobState::Finalizing | JobState::Paused)
    }
}

/// What the UI polls.
#[derive(Debug, Clone, Serialize)]
pub struct Snapshot {
    pub active: bool,
    pub state: JobState,
    pub kind: &'static str,
    pub unit: &'static str,
    pub title: String,
    pub message: String,
    pub current_file: String,
    pub files_total: usize,
    pub files_done: usize,
    pub skipped: usize,
    pub bytes_total: u64,
    pub bytes_done: u64,
    pub percent: u32,
    pub speed_bps: u64,
    /// True while a finished file is being moved into its final folder.
    pub moving: bool,
    pub timing: Option<serde_json::Value>,
    pub eta_secs: Option<u64>,
    pub elapsed_secs: u64,
}

struct Inner {
    state: JobState,
    kind: &'static str,
    unit: &'static str,
    title: String,
    message: String,
    current_file: String,
    files_total: usize,
    files_done: usize,
    skipped: usize,
    bytes_total: u64,
    bytes_finished: u64,
    bytes_current: u64,
    started: Instant,
    elapsed_final: Option<Duration>,
    speed: f64,
    moving: bool,
    timing: Option<serde_json::Value>,
    sample: (Instant, u64),
}

impl Inner {
    fn bytes_done(&self) -> u64 {
        self.bytes_finished + self.bytes_current
    }
}

struct Job {
    inner: Mutex<Inner>,
    ctl: watch::Sender<Ctl>,
}

impl Job {
    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn set_state(&self, s: JobState) {
        let mut i = self.lock();
        i.state = s;
        if s == JobState::Paused {
            i.speed = 0.0;
        }
    }

    fn snapshot(&self) -> Snapshot {
        let mut i = self.lock();
        let now = Instant::now();
        let done = i.bytes_done();

        // Smoothed transfer speed, refreshed at most once a second.
        let dt = now.duration_since(i.sample.0).as_secs_f64();
        if dt >= 1.0 {
            let inst = done.saturating_sub(i.sample.1) as f64 / dt;
            i.speed = if i.speed <= 0.0 { inst } else { 0.7 * i.speed + 0.3 * inst };
            i.sample = (now, done);
        }
        if i.state != JobState::Transferring {
            i.speed = 0.0;
        }

        let total = i.bytes_total.max(done);
        let percent = if total > 0 { ((done as f64 / total as f64) * 100.0) as u32 } else { 0 };
        let eta_secs =
            if i.state == JobState::Transferring && i.speed > 1.0 && total > done { Some(((total - done) as f64 / i.speed) as u64) } else { None };
        let elapsed = i.elapsed_final.unwrap_or_else(|| i.started.elapsed());

        Snapshot {
            active: i.state.is_active(),
            state: i.state,
            kind: i.kind,
            unit: i.unit,
            title: i.title.clone(),
            message: i.message.clone(),
            current_file: i.current_file.clone(),
            files_total: i.files_total,
            files_done: i.files_done,
            skipped: i.skipped,
            bytes_total: total,
            bytes_done: done,
            percent: percent.min(100),
            speed_bps: i.speed as u64,
            moving: i.moving,
            timing: i.timing.clone(),
            eta_secs,
            elapsed_secs: elapsed.as_secs(),
        }
    }

    fn finish(&self, state: JobState, message: String) {
        let mut i = self.lock();
        i.state = state;
        i.message = message;
        i.speed = 0.0;
        i.elapsed_final = Some(i.started.elapsed());
    }
}

struct FileTask {
    part_key: String,
    /// Final location (in the completed folder).
    dest: PathBuf,
    /// In-progress file (`<incomplete>/<same relative path>.part`).
    temp: PathBuf,
    size: Option<u64>,
}

enum FileOutcome {
    Done,
    Paused,
    Cancelled,
}

/// Errors that get a specific message in the UI.
#[derive(Debug)]
enum DlError {
    NotFound,
}

/// A failure worth retrying (network trouble, a 5xx from the server, a short transfer).
#[derive(Debug)]
struct Transient(anyhow::Error);

impl std::fmt::Display for Transient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{:#}", self.0)
    }
}

impl std::error::Error for Transient {}

fn transient(e: anyhow::Error) -> anyhow::Error {
    anyhow::Error::new(Transient(e))
}

impl std::fmt::Display for DlError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            DlError::NotFound => write!(f, "File not found. Check server"),
        }
    }
}

impl std::error::Error for DlError {}

pub struct DownloadManager {
    current: Mutex<Option<Arc<Job>>>,
    pub recovery: Store,
    logger: Arc<Logger>,
    tuning: Tuning,
}

impl DownloadManager {
    pub fn new(logger: Arc<Logger>, tuning: Tuning, dir: &Path) -> Self {
        Self { current: Mutex::new(None), recovery: Store::open(dir, &logger), logger, tuning }
    }

    pub fn cancel_pending(&self, pending: &Pending, root: &Path) -> Result<()> {
        // Serialize deletion with job starts, including a resume from another tab.
        let mut cur = self.current.lock().unwrap_or_else(|e| e.into_inner());
        anyhow::ensure!(!cur.as_ref().is_some_and(|j| j.lock().state.is_active()), "A download is active");
        self.check_ticket(&pending.ticket)?;
        crate::config::blocking(|| remove_pending_files(pending, root))?;
        self.recovery.clear()?;
        *cur = None;
        Ok(())
    }

    fn check_ticket(&self, ticket: &str) -> Result<()> {
        anyhow::ensure!(self.recovery.get().is_some_and(|p| p.ticket == ticket),
            "The pending download changed. Refresh the page.");
        Ok(())
    }

    /// Called on shutdown: pause the active transfer so its `.part` file is flushed and resumable.
    pub async fn shutdown(&self) {
        let Some(job) = self.current() else { return };
        if !job.lock().state.is_active() {
            return;
        }
        if *job.ctl.borrow() == Ctl::Cancel { return; }
        job.ctl.send_replace(Ctl::Pause);
        for _ in 0..50 {
            if !matches!(job.lock().state, JobState::Transferring | JobState::Finalizing) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        if self.recovery.transition(RecoveryState::Running, RecoveryState::Interrupted)
            || job.lock().state == JobState::Preparing {
            self.logger.error("download failed: Saverr stopped during a download");
        }
    }

    fn current(&self) -> Option<Arc<Job>> {
        self.current.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    pub fn snapshot(&self) -> Snapshot {
        match self.current() {
            Some(j) => j.snapshot(),
            None => Snapshot {
                active: false,
                state: JobState::Idle,
                kind: "one",
                unit: "",
                title: String::new(),
                message: String::new(),
                current_file: String::new(),
                files_total: 0,
                files_done: 0,
                skipped: 0,
                bytes_total: 0,
                bytes_done: 0,
                percent: 0,
                speed_bps: 0,
                moving: false,
                timing: None,
                eta_secs: None,
                elapsed_secs: 0,
            },
        }
    }

    fn send_ctl(&self, wanted: Ctl, allowed: &[JobState]) -> Result<()> {
        // Keep a subsequent job from replacing the recovery record during a control request.
        let current = self.current.lock().unwrap_or_else(|e| e.into_inner());
        let job = current.as_ref().ok_or_else(|| anyhow!("No download in progress"))?;
        let state = job.lock().state;
        if *job.ctl.borrow() == Ctl::Cancel || !allowed.contains(&state) {
            bail!("That action is not available while the download is {:?}", state);
        }
        if wanted == Ctl::Run && state == JobState::Paused {
            job.set_state(JobState::Transferring);
        }
        job.ctl.send_replace(wanted);
        match wanted {
            Ctl::Pause => { self.recovery.transition(RecoveryState::Running, RecoveryState::Paused); }
            Ctl::Run => { self.recovery.transition(RecoveryState::Paused, RecoveryState::Running); }
            Ctl::Cancel => self.recovery.replace(None),
        }
        if wanted != Ctl::Pause {
            let file = job.lock().current_file.clone();
            let action = if wanted == Ctl::Cancel { "Cancel" } else { "Resume" };
            self.logger.download_action(action, if file.is_empty() { "(preparing)" } else { &file });
        }
        Ok(())
    }

    pub fn pause(&self) -> Result<()> {
        self.send_ctl(Ctl::Pause, &[JobState::Transferring])
    }

    pub fn resume(&self) -> Result<()> {
        self.send_ctl(Ctl::Run, &[JobState::Paused])
    }

    pub fn cancel(&self) -> Result<()> {
        self.send_ctl(Ctl::Cancel, &[JobState::Preparing, JobState::Transferring, JobState::Paused])
    }

    /// Start a job. `plan` is resolved in the background so the request returns immediately.
    /// Fails if another job is still active.
    pub fn start<F>(
        self: &Arc<Self>,
        request: DownloadRequest,
        ticket: Option<&str>,
        auto_resume: bool,
        server: PlexServer,
        download_dir: PathBuf,
        incomplete_dir: PathBuf,
        plan: F,
    ) -> Result<()>
    where
        F: std::future::Future<Output = Result<Plan>> + Send + 'static,
    {
        let scope = request.scope;
        let (tx, rx) = watch::channel(Ctl::Run);
        let now = Instant::now();
        let job = Arc::new(Job {
            inner: Mutex::new(Inner {
                state: JobState::Preparing,
                kind: match scope {
                    Scope::Item => "one",
                    Scope::Season => "season",
                    Scope::All => "all",
                },
                unit: "",
                title: String::new(),
                message: match scope {
                    Scope::Item => "Requesting file details from Plex…",
                    Scope::Season => "Getting the list of episodes or tracks from Plex…",
                    Scope::All => "Getting the complete file list from Plex…",
                }.to_owned(),
                current_file: String::new(),
                files_total: 0,
                files_done: 0,
                skipped: 0,
                bytes_total: 0,
                bytes_finished: 0,
                bytes_current: 0,
                started: now,
                elapsed_final: None,
                speed: 0.0,
                moving: false,
                timing: None,
                sample: (now, 0),
            }),
            ctl: tx,
        });

        {
            let mut cur = self.current.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(existing) = cur.as_ref() {
                if existing.lock().state.is_active() {
                    bail!("A download is already in progress");
                }
            }
            if let Some(ticket) = ticket { self.check_ticket(ticket)?; }
            if self.recovery.get().is_some_and(|p| p.request != request || p.source != server.source_id() || p.base != download_dir) {
                self.recovery.replace(None);
            }
            *cur = Some(job.clone());
        }

        let logger = self.logger.clone();
        let manager = self.clone();
        tokio::spawn(async move {
            // Run the job in its own task so a panic marks it failed instead of leaving the UI "busy" forever.
            let worker = tokio::spawn(run_job(job.clone(), request, server, download_dir, incomplete_dir, plan, rx, manager.clone(), auto_resume));
            if let Err(e) = worker.await {
                if e.is_panic() {
                    logger.error("download task panicked");
                    manager.recovery.transition(RecoveryState::Running, RecoveryState::Failed);
                    job.finish(JobState::Failed, "Internal error. See the log for details.".to_string());
                }
            }
        });
        Ok(())
    }
}

async fn run_job<F>(
    job: Arc<Job>,
    request: DownloadRequest,
    server: PlexServer,
    download_dir: PathBuf,
    incomplete_dir: PathBuf,
    plan: F,
    mut rx: watch::Receiver<Ctl>,
    manager: Arc<DownloadManager>,
    auto_resume: bool,
) where
    F: std::future::Future<Output = Result<Plan>>,
{
    let scope = request.scope;
    let logger = &manager.logger;
    let tuning = &manager.tuning;
    let recovery = &manager.recovery;
    // 1. Resolve what to download.
    let Some(result) = until_cancelled(&rx, plan).await else {
        job.finish(JobState::Cancelled, String::new());
        return;
    };
    let plan = match result {
        Ok(p) => p,
        Err(e) => {
            logger.error(&format!("download planning failed: {e:#}"));
            job.finish(JobState::Failed, format!("{e:#}"));
            return;
        }
    };
    if *rx.borrow() == Ctl::Cancel {
        recovery.replace(None);
        job.finish(JobState::Cancelled, String::new());
        return;
    }

    // 2. Build the task list. Multi-file jobs skip files that already exist (as the original did).
    job.lock().message = "Checking the destination for existing files…".into();
    let root_tmp = plan.root.as_ref().map(|r| incomplete_dir.join(r));
    let mut tasks = Vec::new();
    let mut skipped = 0usize;
    let mut reserved = HashSet::new();
    for f in &plan.files {
        if *rx.borrow() == Ctl::Cancel {
            job.finish(JobState::Cancelled, String::new());
            return;
        }
        let size = f.size.filter(|s| *s > 0);
        if incomplete_dir == download_dir.join(crate::config::INCOMPLETE_DIR)
            && f.rel_path.components().next().is_some_and(|p| {
                p.as_os_str().to_string_lossy().eq_ignore_ascii_case(crate::config::INCOMPLETE_DIR)
            })
        {
            job.finish(JobState::Failed, "The incomplete folder is reserved for staging.".into());
            return;
        }
        let mut dest = download_dir.join(&f.rel_path);
        // Reject ambiguous batches before transferring anything, including on reruns.
        if !reserved.insert(dest.clone()) {
            job.finish(JobState::Failed, format!("Duplicate download path: {}. Download these items individually.", dest.display()));
            return;
        }
        let existing = match std::fs::symlink_metadata(&dest) {
            Ok(m) if m.is_file() => Some(m),
            Ok(_) => {
                job.finish(JobState::Failed, format!("Destination is not a regular file: {}", dest.display()));
                return;
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => {
                job.finish(JobState::Failed, format!("Cannot inspect {}: {e}", dest.display()));
                return;
            }
        };
        if let Some(existing) = existing {
            if scope != Scope::Item {
                skipped += 1;
                continue;
            }
            // A single file with a name that is already taken: skip if it is the same file,
            // otherwise keep both ("name (2).ext") instead of overwriting.
            if size == Some(existing.len()) {
                skipped += 1;
                continue;
            }
            dest = match unique_name(&dest) {
                Ok(path) => path,
                Err(e) => {
                    job.finish(JobState::Failed, e.to_string());
                    return;
                }
            };
        }
        let rel = dest.strip_prefix(&download_dir).unwrap_or(&dest).to_path_buf();
        let temp = part_path(&incomplete_dir.join(rel));
        tasks.push(FileTask { part_key: f.part_key.clone(), dest, temp, size });
    }
    {
        let mut i = job.lock();
        i.unit = plan.unit;
        i.title = plan.title.clone();
        i.files_total = tasks.len();
        i.skipped = skipped;
        i.bytes_total = tasks.iter().filter_map(|t| t.size).fold(0u64, u64::saturating_add);
    }
    if tasks.is_empty() {
        recovery.replace(None);
        let msg = if skipped > 0 {
            "Nothing to download: all files already exist.".to_string()
        } else {
            "No downloadable files were found.".to_string()
        };
        job.finish(if skipped > 0 { JobState::Completed } else { JobState::Failed }, msg);
        return;
    }

    // 3. Check there is room, then transfer.
    job.lock().message = "Checking partial downloads and available disk space…".into();
    let source = server.source_id();
    let check = check_free_space(&tasks, &download_dir, &incomplete_dir, &source);
    let Some(result) = until_cancelled(&rx, check).await else {
        job.finish(JobState::Cancelled, String::new());
        return;
    };
    if let Err(e) = result {
        job.finish(JobState::Failed, format!("{e}"));
        return;
    }
    let client = server.streaming_client().clone();
    let mut cancelled = false;
    let mut failure: Option<anyhow::Error> = None;
    let mut current_task: Option<&FileTask> = None;

    'files: for task in &tasks {
        let file = {
            let mut i = job.lock();
            i.current_file = task.dest.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            i.bytes_current = 0;
            i.current_file.clone()
        };
        current_task = Some(task);
        recovery.replace(Some(Pending {
            ticket: uuid::Uuid::new_v4().to_string(),
            request: request.clone(), source: server.source_id(), base: download_dir.clone(),
            title: plan.title.clone(), file, size: task.size,
            relative_file: task.dest.strip_prefix(&download_dir).ok().map(Path::to_owned),
            part_key: Some(task.part_key.clone()),
            state: RecoveryState::Running,
        }));
        let mut extra_resume = auto_resume;
        let mut failures = 0usize;
        loop {
            if wait_while_paused(&job, &mut rx).await == Ctl::Cancel {
                cancelled = true;
                break 'files;
            }
            job.set_state(JobState::Transferring);
            let progress_before = job.lock().bytes_current;
            match download_file(&job, &server, &client, task, &mut rx, tuning.stall).await {
                Ok(FileOutcome::Done) => break,
                Ok(FileOutcome::Paused) => {
                    job.set_state(JobState::Paused);
                    continue;
                }
                Ok(FileOutcome::Cancelled) => {
                    cancelled = true;
                    break 'files;
                }
                Err(e) if e.downcast_ref::<Transient>().is_some() => {
                    job.set_state(JobState::Transferring);
                    // Progress in this attempt means the connection was fine for a while: start counting again.
                    if job.lock().bytes_current > progress_before {
                        failures = 0;
                    }
                    let Some(delay) = tuning.retry_delays.get(failures).copied() else {
                        if extra_resume && job.lock().bytes_current > 0 {
                            extra_resume = false;
                            job.lock().message = "Retries exhausted. Resuming automatically in 30 seconds…".into();
                            tracing::info!("scheduling automatic download resume after transient failure");
                            if sleep_or_cancel(&mut rx, Duration::from_secs(30)).await {
                                cancelled = true;
                                break 'files;
                            }
                            continue;
                        }
                        failure = Some(e);
                        break 'files;
                    };
                    failures += 1;
                    logger.error(&format!("download interrupted (retry {failures} of {}): {e}", tuning.retry_delays.len()));
                    job.lock().message = format!(
                        "Connection problem, retrying in {}s (attempt {} of {})",
                        delay.as_secs().max(1),
                        failures,
                        tuning.retry_delays.len()
                    );
                    if sleep_or_cancel(&mut rx, delay).await {
                        cancelled = true;
                        break 'files;
                    }
                }
                Err(e) => {
                    failure = Some(e);
                    break 'files;
                }
            }
        }
        current_task = None;
    }

    // A cancellation may arrive before any bytes are written. A pre-existing
    // partial at this path can belong to a different server or media item.
    let mut cancel_message = String::new();
    if cancelled {
        if let Some(task) = current_task {
            let cleanup = crate::config::blocking(|| {
                remove_verified_partial(&task.temp, &source, &task.part_key, task.size)
            });
            if let Err(e) = cleanup {
                logger.error(&format!("Cancelled download: partial cleanup skipped or incomplete: {e:#}"));
                cancel_message = "Could not verify or fully remove the partial download. Check the Saverr logs.".into();
            }
        }
    }
    if let Some(root) = root_tmp {
        let _ = tokio::task::spawn_blocking(move || remove_empty_dirs(&root)).await;
    }

    if cancelled {
        recovery.replace(None);
        job.finish(JobState::Cancelled, cancel_message);
    } else if let Some(e) = failure {
        let msg = if e.downcast_ref::<DlError>().is_some() { format!("{e}") } else { format!("{e:#}") };
        logger.error(&format!("download failed: {e:#}"));
        let kept = current_task.is_some_and(|task| task.temp.exists());
        if kept {
            recovery.transition(RecoveryState::Running, RecoveryState::Failed);
        } else {
            recovery.replace(None);
        }
        let msg = if kept { format!("{msg}. The partial file was kept; start the download again to resume.") } else { msg };
        job.finish(JobState::Failed, msg);
    } else {
        let bytes = job.lock().bytes_finished;
        tracing::info!("download completed: {} ({} files, {})", plan.title, tasks.len(), crate::util::byte_size(bytes));
        recovery.replace(None);
        job.finish(JobState::Completed, String::new());
    }
}

// Only wrap work that can be dropped safely. A separate receiver leaves pause
// notifications pending for the transfer loop.
async fn until_cancelled<F: std::future::Future>(rx: &watch::Receiver<Ctl>, work: F) -> Option<F::Output> {
    let mut control = rx.clone();
    tokio::select! {
        biased;
        _ = control.wait_for(|state| *state == Ctl::Cancel) => None,
        result = work => Some(result),
    }
}

/// Sleep, but return true right away if the job is cancelled meanwhile.
async fn sleep_or_cancel(rx: &mut watch::Receiver<Ctl>, d: Duration) -> bool {
    let sleep = tokio::time::sleep(d);
    tokio::pin!(sleep);
    loop {
        tokio::select! {
            _ = &mut sleep => return false,
            changed = rx.changed() => {
                if changed.is_err() { return true; }
                match *rx.borrow_and_update() {
                    Ctl::Cancel => return true,
                    Ctl::Pause => return false,
                    Ctl::Run => {}
                }
            }
        }
    }
}

/// `name.ext` -> `name (2).ext`, `name (3).ext`, ... (first one that does not exist).
fn unique_name(dest: &Path) -> Result<PathBuf> {
    let stem = dest.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    let ext = dest.extension().map(|e| format!(".{}", e.to_string_lossy())).unwrap_or_default();
    for n in 2..1000 {
        let candidate = dest.with_file_name(format!("{stem} ({n}){ext}"));
        if !candidate.try_exists()? {
            return Ok(candidate);
        }
    }
    bail!("No available filename for {}", dest.display())
}

fn meta_path(part: &Path) -> PathBuf {
    let mut s = part.as_os_str().to_owned();
    s.push(".meta");
    PathBuf::from(s)
}

async fn discard_part(part: &Path) {
    let _ = tokio::fs::remove_file(part).await;
    let _ = tokio::fs::remove_file(meta_path(part)).await;
}

fn pin_parent(path: &Path, create: bool) -> Result<(Dir, PathBuf)> {
    let parent = path.parent().context("missing parent")?;
    let dir = crate::config::blocking(|| Dir::open(parent, create))
        .with_context(|| format!("cannot access folder {}", parent.display()))?;
    let pinned = dir.path.join(path.file_name().context("missing filename")?);
    Ok((dir, pinned))
}

fn safe_options() -> tokio::fs::OpenOptions {
    let mut opts = tokio::fs::OpenOptions::new();
    #[cfg(unix)]
    opts.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    opts
}

async fn regular(file: &tokio::fs::File) -> Result<u64> {
    let m = file.metadata().await?;
    anyhow::ensure!(m.is_file(), "Expected a regular staging file");
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        anyhow::ensure!(m.nlink() == 1, "Refusing a hard-linked staging file");
    }
    Ok(m.len())
}

#[derive(serde::Deserialize, Serialize)]
struct ResumeMeta {
    version: u8,
    source: String,
    key: String,
    size: Option<u64>,
    validator: Option<String>,
}

// Never accept a path from the browser or search by basename. Keep the parent
// pinned until both unlinks finish, and retain the recovery ticket on failure.
fn remove_pending_files(p: &Pending, root: &Path) -> Result<()> {
    use std::path::Component;
    let base = p.base.strip_prefix(root).context("Download root has changed")?;
    let rel = p.relative_file.as_deref().context("Missing partial file location")?;
    let key = p.part_key.as_deref().context("Missing partial file identity")?;
    anyhow::ensure!(base.components().chain(rel.components()).all(|c| matches!(c, Component::Normal(_)))
        && rel.file_name() == Some(std::ffi::OsStr::new(&p.file)), "Invalid partial file location");
    let target = root.join(crate::config::INCOMPLETE_DIR).join(base).join(rel);
    remove_verified_partial(&part_path(&target), &p.source, key, p.size)
}

// Both active and recovered cancellations use the same ownership check.
fn remove_verified_partial(path: &Path, source: &str, key: &str, size: Option<u64>) -> Result<()> {
    use std::io::{ErrorKind, Read};
    let dir = match Dir::open(path.parent().context("Missing parent")?, false) {
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(()),
        result => result?,
    };
    let part = dir.path.join(path.file_name().context("Missing partial filename")?);
    let meta = meta_path(&part);
    let exists = |path: &Path| -> Result<bool> {
        let info = match std::fs::symlink_metadata(path) {
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(false),
            result => result?,
        };
        anyhow::ensure!(info.is_file(), "Refusing to remove a non-regular file");
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            anyhow::ensure!(info.nlink() == 1, "Refusing to remove a linked file");
        }
        Ok(true)
    };
    let has_part = exists(&part)?;
    if !exists(&meta)? {
        anyhow::ensure!(!has_part, "Cannot verify this partial file. Its metadata is missing.");
        return Ok(());
    }
    let mut opts = std::fs::OpenOptions::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = opts.read(true).open(&meta)?;
    anyhow::ensure!(file.metadata()?.len() <= 16384, "Invalid partial file metadata");
    let m: ResumeMeta = serde_json::from_reader(file.take(16384)).context("Invalid partial file metadata")?;
    anyhow::ensure!(m.version == 1 && m.source == source && m.key == key && m.size == size,
        "Partial file belongs to a different download. No files removed.");
    if has_part { std::fs::remove_file(part)?; }
    std::fs::remove_file(meta)?;
    Ok(())
}

async fn resume_meta(part: &Path, source: &str, key: &str, size: Option<u64>) -> Option<ResumeMeta> {
    let file = safe_options().read(true).open(meta_path(part)).await.ok()?;
    regular(&file).await.ok()?;
    let mut raw = Vec::new();
    file.take(16384).read_to_end(&mut raw).await.ok()?;
    let m: ResumeMeta = serde_json::from_slice(raw.as_slice()).ok()?;
    (m.version == 1 && m.source == source && m.key == key && m.size == size && size.is_some()).then_some(m)
}

async fn write_meta(part: &Path, meta: &ResumeMeta) -> Result<()> {
    let mut file = safe_options().write(true).create_new(true).open(meta_path(part)).await?;
    file.write_all(&serde_json::to_vec(meta)?).await?;
    file.flush().await?;
    Ok(())
}

fn validator(resp: &reqwest::Response) -> Option<String> {
    use reqwest::header::{ETAG, LAST_MODIFIED};
    let h = resp.headers();
    h.get(ETAG).and_then(|v| v.to_str().ok()).filter(|s| s.starts_with('"') && s.ends_with('"'))
        .or_else(|| h.get(LAST_MODIFIED)?.to_str().ok()).map(str::to_owned)
}

// A request for START- must yield the entire remaining suffix.
fn parse_content_range(v: &str) -> Option<(u64, u64)> {
    let (range, total) = v.trim().strip_prefix("bytes ")?.split_once('/')?;
    let (start, end) = range.split_once('-')?;
    let (start, end, total) = (start.parse::<u64>().ok()?, end.parse::<u64>().ok()?, total.parse::<u64>().ok()?);
    (start <= end && end.checked_add(1)? == total).then_some((start, total))
}

/// Free bytes on the filesystem holding `path` (None where it cannot be determined).
#[cfg(unix)]
fn free_space(path: &Path) -> Option<u64> {
    use std::os::unix::ffi::OsStrExt;
    let c = std::ffi::CString::new(path.as_os_str().as_bytes()).ok()?;
    let mut st: libc::statvfs = unsafe { std::mem::zeroed() };
    // SAFETY: `c` is a valid NUL-terminated path and `st` is a properly sized, writable statvfs.
    let rc = unsafe { libc::statvfs(c.as_ptr(), &mut st) };
    if rc != 0 {
        return None;
    }
    Some((st.f_bavail as u64).saturating_mul(st.f_frsize as u64))
}

#[cfg(not(unix))]
fn free_space(_path: &Path) -> Option<u64> {
    None
}

#[cfg(unix)]
fn same_device(a: &Path, b: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    match (std::fs::metadata(a), std::fs::metadata(b)) {
        (Ok(x), Ok(y)) => x.dev() == y.dev(),
        _ => true,
    }
}

#[cfg(not(unix))]
fn same_device(_a: &Path, _b: &Path) -> bool {
    true
}

#[derive(Default)]
struct SpaceBudget {
    remaining: u64,
    peak: u64,
    finished: u64,
}

impl SpaceBudget {
    fn add(&mut self, size: u64, have: u64) {
        let missing = size.saturating_sub(have);
        self.remaining = self.remaining.saturating_add(missing);
        self.peak = self.peak.max(missing);
        self.finished = self.finished.saturating_add(size);
    }
}

fn require_space(path: &Path, need: u64, label: &str) -> Result<()> {
    space_headroom(path, need, label).map(|_| ())
}

fn space_headroom(path: &Path, need: u64, label: &str) -> Result<u64> {
    let available = crate::config::blocking(|| free_space(path));
    #[cfg(unix)]
    anyhow::ensure!(available.is_some(), "Cannot check free space on the {label} disk");
    if let Some(free) = available {
        let required = need.saturating_add(SPACE_MARGIN);
        if free < required {
            bail!("Not enough free space on the {label} disk: {} needed including reserve, {} free",
                  crate::util::byte_size(required), crate::util::byte_size(free));
        }
        return Ok(free - required);
    }
    Ok(0)
}

const MIB: u64 = 1024 * 1024;

fn check_interval(headroom: u64) -> u64 {
    (headroom / 8).clamp(8 * MIB, 256 * MIB)
}

// Check the full remaining size for known-length transfers. For unknown
// lengths, authorize only a bounded window that fits above the reserve.
#[derive(Default)]
struct SpaceChecks {
    remaining: u64,
    count: u64,
    elapsed: Duration,
}

impl SpaceChecks {
    fn before_write(&mut self, path: &Path, left: Option<u64>, chunk: u64, label: &str) -> Result<()> {
        if self.remaining < chunk {
            let start = Instant::now();
            let need = left.unwrap_or(chunk.max(8 * MIB));
            let extra = space_headroom(path, need, label)?;
            self.elapsed += start.elapsed();
            self.count += 1;
            self.remaining = check_interval(extra).max(chunk).min(need.saturating_add(extra));
        }
        self.remaining -= chunk;
        Ok(())
    }
}

async fn check_free_space(tasks: &[FileTask], download_dir: &Path, incomplete_dir: &Path, source: &str) -> Result<()> {
    let mut budget = SpaceBudget::default();
    for task in tasks {
        if let Some(size) = task.size {
            let mut have = 0;
            if let Ok((_dir, part)) = pin_parent(&task.temp, false) {
                if let Ok(m) = tokio::fs::symlink_metadata(&part).await {
                    if m.is_file() && m.len() < size && resume_meta(&part, source, &task.part_key, task.size).await.is_some() {
                        have = m.len();
                    }
                }
            }
            budget.add(size, have);
        }
    }
    if same_device(incomplete_dir, download_dir) {
        require_space(incomplete_dir, budget.remaining, "download")
    } else {
        require_space(incomplete_dir, budget.peak, "download")?;
        require_space(download_dir, budget.finished, "destination")
    }
}

/// Remove abandoned partial files (older than a week) from the incomplete folder. Called at startup.
pub fn cleanup_incomplete(dir: &Path) -> usize {
    cleanup_incomplete_older_than(dir, ORPHAN_MAX_AGE)
}

fn cleanup_incomplete_older_than(dir: &Path, max_age: Duration) -> usize {
    fn expired(file: &std::fs::Metadata, max_age: Duration) -> bool {
        file.is_file() && file.modified().ok().and_then(|t| t.elapsed().ok())
            .is_some_and(|age| age >= max_age)
    }

    fn walk(dir: &Dir, max_age: Duration, removed: &mut usize) {
        let Ok(rd) = std::fs::read_dir(&dir.path) else { return };
        for entry in rd.flatten() {
            let p = entry.path();
            let Ok(ft) = entry.file_type() else { continue };
            if ft.is_dir() {
                if let Ok(child) = dir.child(&entry.file_name(), false) {
                    walk(&child, max_age, removed);
                    let _ = std::fs::remove_dir(&p);
                }
                continue;
            }
            let Some(name) = p.file_name().and_then(|n| n.to_str()) else { continue };
            let partner = if name.ends_with(".part") {
                meta_path(&p)
            } else if name.ends_with(".part.meta") {
                p.with_extension("")
            } else {
                continue;
            };
            if !entry.metadata().is_ok_and(|m| expired(&m, max_age)) {
                continue;
            }
            // Keep both files if either is recent. Only a confirmed missing
            // partner counts as an orphan. Never follow a link or parse its contents.
            match std::fs::symlink_metadata(partner) {
                Ok(m) if expired(&m, max_age) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                _ => continue,
            }
            if std::fs::remove_file(&p).is_ok() {
                *removed += 1;
            }
        }
    }
    let mut removed = 0;
    if let Ok(root) = Dir::open(dir, false) {
        walk(&root, max_age, &mut removed);
    }
    removed
}

async fn wait_while_paused(job: &Arc<Job>, rx: &mut watch::Receiver<Ctl>) -> Ctl {
    loop {
        let c = *rx.borrow();
        match c {
            Ctl::Run | Ctl::Cancel => return c,
            Ctl::Pause => {
                job.set_state(JobState::Paused);
                if rx.changed().await.is_err() {
                    return Ctl::Cancel;
                }
            }
        }
    }
}

fn part_path(dest: &Path) -> PathBuf {
    let mut s = dest.as_os_str().to_owned();
    s.push(".part");
    PathBuf::from(s)
}

// Linux writeback is a scheduling hint only. Never wait for the disk here
// or replace the checked sync_all before publication. Limit the blocking
// pool to one outstanding hint for this transfer.
#[cfg(all(target_os = "linux", any(target_arch = "x86_64", target_arch = "aarch64")))]
#[derive(Default)]
struct Writeback {
    handle: Option<Arc<(tokio::fs::File, std::sync::atomic::AtomicBool)>>,
    offset: u64,
    requests: u64,
}

#[cfg(all(target_os = "linux", any(target_arch = "x86_64", target_arch = "aarch64")))]
impl Writeback {
    const WINDOW: u64 = 128 * MIB;

    async fn new(file: &tokio::fs::File, offset: u64, limit: Option<u64>) -> Self {
        let mut state = Self { offset, ..Default::default() };
        if limit.is_none_or(|end| end.saturating_sub(offset) >= Self::WINDOW) {
            match file.try_clone().await {
                Ok(f) => state.handle = Some(Arc::new((f, std::sync::atomic::AtomicBool::new(true)))),
                Err(e) => tracing::warn!("Background writeback unavailable: {e}"),
            }
        }
        state
    }

    fn schedule(&mut self, written: u64) {
        use std::os::fd::AsRawFd;
        use std::sync::atomic::Ordering;
        let Some(handle) = &self.handle else { return };
        if written.saturating_sub(self.offset) < Self::WINDOW
            || !handle.1.swap(false, Ordering::Relaxed)
        {
            return;
        }
        let handle = Arc::clone(handle);
        let start = self.offset;
        self.offset = written;
        self.requests += 1;
        tokio::task::spawn_blocking(move || {
            // SAFETY: the Arc owns a live descriptor through the syscall.
            // These two 64-bit Linux targets use (fd, offset, length, flags).
            let rc = unsafe {
                libc::syscall(libc::SYS_sync_file_range, handle.0.as_raw_fd(),
                              start as i64, (written - start) as i64, 2u32 /* SYNC_FILE_RANGE_WRITE */)
            };
            if rc == 0 {
                handle.1.store(true, Ordering::Relaxed);
            } else {
                tracing::warn!("Background writeback disabled for this transfer: {}", std::io::Error::last_os_error());
            }
        });
    }
}

async fn download_file(
    job: &Arc<Job>,
    server: &PlexServer,
    client: &reqwest::Client,
    task: &FileTask,
    rx: &mut watch::Receiver<Ctl>,
    stall: Duration,
) -> Result<FileOutcome> {
    check_part_key(&task.part_key)?;
    job.lock().message = "Preparing the incomplete folder…".into();
    let (staging, part) = pin_parent(&task.temp, true)?;
    let url = format!("{}?download=1", server.url(&task.part_key));
    let source = server.source_id();
    job.lock().message = "Checking for a resumable file…".into();
    let meta = resume_meta(&part, &source, &task.part_key, task.size).await;
    let mut resume_from = match tokio::fs::symlink_metadata(&part).await {
        Ok(m) if m.is_file() && meta.is_some() && task.size.is_some_and(|n| m.len() < n) => m.len(),
        Ok(m) if !m.is_file() => bail!("Refusing non-regular staging file"),
        Ok(_) => 0,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => 0,
        Err(e) => return Err(e.into()),
    };
    let previous = meta.as_ref().and_then(|m| m.validator.as_deref());

    // Request (with Range when resuming). A partial file the server cannot continue is discarded.
    let resp = loop {
        job.lock().message = if resume_from > 0 {
            "Asking Plex to resume the file…".into()
        } else {
            "Waiting for Plex to start the transfer…".into()
        };
        let mut req = client.get(&url).header("X-Plex-Token", server.token());
        if resume_from > 0 {
            req = req.header(RANGE, format!("bytes={resume_from}-"));
            if let Some(value) = previous {
                req = req.header(reqwest::header::IF_RANGE, value);
            }
        }
        let request = tokio::time::timeout(START_TIMEOUT, req.send());
        let Some(response) = until_cancelled(rx, request).await else {
            return Ok(FileOutcome::Cancelled);
        };
        let r = match response {
            Err(_) => {
                return Err(transient(anyhow!(
                    "Timed out: the server did not start the download within {} seconds",
                    START_TIMEOUT.as_secs()
                )))
            }
            Ok(r) => r.context("could not connect to the Plex server").map_err(transient)?,
        };
        if r.status() == StatusCode::PARTIAL_CONTENT {
            anyhow::ensure!(resume_from > 0, "Unexpected partial response to a full download");
            let range = r.headers().get(reqwest::header::CONTENT_RANGE)
                .and_then(|v| v.to_str().ok()).and_then(parse_content_range);
            if range == task.size.map(|total| (resume_from, total))
                && previous.is_none_or(|v| validator(&r).as_deref() == Some(v))
                && r.content_length().is_none_or(|n| n.checked_add(resume_from) == task.size)
            {
                break r;
            }
        } else if r.status() != StatusCode::RANGE_NOT_SATISFIABLE || resume_from == 0 {
            break r;
        }
        // A bad range or changed representation must never be appended.
        resume_from = 0;
    };

    let status = resp.status();
    if status == StatusCode::NOT_FOUND {
        discard_part(&part).await;
        return Err(DlError::NotFound.into());
    }
    if !status.is_success() {
        let e = anyhow!("Plex server returned {status}");
        return Err(if status.is_server_error() || status == StatusCode::TOO_MANY_REQUESTS || status == StatusCode::REQUEST_TIMEOUT {
            transient(e)
        } else {
            e
        });
    }

    // 206 = server honoured the Range. 200 = it sent the whole file, so start over.
    anyhow::ensure!(matches!(status, StatusCode::OK | StatusCode::PARTIAL_CONTENT), "Unexpected download status {status}");
    let append = status == StatusCode::PARTIAL_CONTENT;
    let start_offset = if append { resume_from } else { 0 };
    let file_total = resp.content_length().map(|n| n.checked_add(start_offset).context("Invalid file length")).transpose()?;
    if let (Some(expected), Some(actual)) = (task.size, file_total) {
        anyhow::ensure!(expected == actual, "Response size ({actual}) does not match expected size ({expected})");
    }
    let limit = task.size.or(file_total);
    if task.size.is_none() {
        if let Some(t) = file_total {
            let mut i = job.lock();
            i.bytes_total = i.bytes_finished.saturating_add(t).max(i.bytes_total);
        }
    }
    job.lock().message = "Opening the partial file for writing…".into();
    let mut file = if append {
        let f = safe_options().append(true).open(&part).await?;
        anyhow::ensure!(regular(&f).await? == start_offset, "Partial file changed during resume");
        f
    } else {
        discard_part(&part).await;
        let f = safe_options().write(true).create_new(true).open(&part).await?;
        write_meta(&part, &ResumeMeta {
            version: 1, source, key: task.part_key.clone(), size: task.size, validator: validator(&resp),
        }).await?;
        f
    };
    let mut written = start_offset;
    let mut checks = SpaceChecks::default();
    #[cfg(all(target_os = "linux", any(target_arch = "x86_64", target_arch = "aarch64")))]
    let mut writeback = Writeback::new(&file, start_offset, limit).await;
    let transfer_start = Instant::now();
    let mut last_write = transfer_start;
    {
        let mut i = job.lock();
        i.bytes_current = written;
        i.message = "Waiting for the first data from Plex…".into();
    }
    let mut stream = resp.bytes_stream();

    loop {
        tokio::select! {
            biased;
            changed = rx.changed() => {
                let c = if changed.is_err() { Ctl::Cancel } else { *rx.borrow_and_update() };
                match c {
                    Ctl::Run => {}
                    Ctl::Pause => {
                        file.flush().await?;
                        file.sync_all().await.ok();
                        return Ok(FileOutcome::Paused);
                    }
                    Ctl::Cancel => return Ok(FileOutcome::Cancelled),
                }
            }
            chunk = tokio::time::timeout(stall, stream.next()) => {
                match chunk {
                    Err(_) => {
                        file.flush().await.ok();
                        return Err(transient(anyhow!("Timed out: no data received for {} seconds", stall.as_secs())));
                    }
                    Ok(None) => break,
                    Ok(Some(Err(e))) => {
                        file.flush().await.ok();
                        return Err(transient(anyhow!(e).context("connection lost during download")));
                    }
                    Ok(Some(Ok(bytes))) => {
                        let next = checked_length(written, bytes.len() as u64, limit)?;
                        checks.before_write(&staging.path, limit.map(|n| n - written), bytes.len() as u64, "download")?;
                        file.write_all(&bytes).await.with_context(|| format!("cannot write {}", task.temp.display()))?;
                        written = next;
                        last_write = Instant::now();
                        #[cfg(all(target_os = "linux", any(target_arch = "x86_64", target_arch = "aarch64")))]
                        writeback.schedule(written);
                        let mut progress = job.lock();
                        progress.message.clear();
                        progress.bytes_current = written;
                    }
                }
            }
        }
    }

    job.set_state(JobState::Finalizing);
    #[cfg(all(target_os = "linux", any(target_arch = "x86_64", target_arch = "aarch64")))]
    let hints = writeback.requests;
    #[cfg(not(all(target_os = "linux", any(target_arch = "x86_64", target_arch = "aarch64"))))]
    let hints = 0u64;
    let finalize_start = Instant::now();
    let eof_wait = finalize_start.duration_since(last_write);
    file.flush().await?;
    let sync_start = Instant::now();
    file.sync_all().await.with_context(|| format!("cannot write {}", part.display()))?;
    let sync_end = Instant::now();
    drop(file);
    // Verify before the file gets its real name.
    if let Some(t) = file_total {
        if written != t {
            return Err(transient(anyhow!("Download ended early ({written} of {t} bytes)")));
        }
    }
    if let Some(expected) = task.size {
        if written != expected {
            if written > expected || file_total == Some(written) {
                // Too big, or the server says this is the whole file: resuming cannot fix it.
                discard_part(&part).await;
            }
            return Err(transient(anyhow!("Downloaded size ({written} bytes) does not match the expected size ({expected} bytes)")));
        }
    }
    let placement_start = Instant::now();
    let result = relocate(job, &part, &task.dest).await;
    job.lock().moving = false;
    let placement_end = Instant::now();
    let copied = result.with_context(|| format!("cannot save {}", task.dest.display()))?;
    let _ = tokio::fs::remove_file(meta_path(&part)).await;
    let timing = serde_json::json!({
        "bytes": written, "resumed_at": start_offset,
        "transfer_ms": last_write.duration_since(transfer_start).as_millis() as u64,
        "space_checks": checks.count, "space_check_ms": checks.elapsed.as_millis() as u64,
        "writeback_hints": hints, "eof_wait_ms": eof_wait.as_millis() as u64,
        "flush_ms": sync_start.duration_since(finalize_start).as_millis() as u64,
        "sync_ms": sync_end.duration_since(sync_start).as_millis() as u64,
        "verify_ms": placement_start.duration_since(sync_end).as_millis() as u64,
        "copied": copied, "placement_ms": placement_end.duration_since(placement_start).as_millis() as u64,
        "cleanup_ms": placement_end.elapsed().as_millis() as u64,
        "finalize_ms": finalize_start.elapsed().as_millis() as u64,
    });
    tracing::info!("download timing {timing}");
    job.lock().timing = Some(timing);
    finish_file(job, written);
    Ok(FileOutcome::Done)
}

fn checked_length(written: u64, chunk: u64, limit: Option<u64>) -> Result<u64> {
    let next = written.checked_add(chunk).context("Downloaded size overflow")?;
    anyhow::ensure!(limit.is_none_or(|n| next <= n), "Download exceeds expected size");
    Ok(next)
}

/// Same filesystem: an atomic rename. Different filesystems (for example when the movie folder is its
/// own Docker volume): copy under a temporary name, then rename, so other apps never see a
/// half-written file under the final name. Returns true if a copy was needed.
async fn relocate(job: &Arc<Job>, from: &Path, to: &Path) -> Result<bool> {
    let (dest_dir, target) = pin_parent(to, true)?;
    match crate::config::blocking(|| publish(from, &target)) {
        Ok(()) => return Ok(false),
        Err(e) if e.kind() == std::io::ErrorKind::CrossesDevices => {}
        Err(e) => return Err(e.into()),
    }
    job.lock().moving = true;
    let mut input = safe_options().read(true).open(from).await?;
    let expected = regular(&input).await?;
    let mut checks = SpaceChecks::default();
    let tmp = dest_dir.path.join(format!(".saverr-{}.part", uuid::Uuid::new_v4()));
    let mut output = safe_options().write(true).create_new(true).open(&tmp).await?;
    let result = async {
        let mut buf = vec![0u8; 256 * 1024];
        let mut copied = 0u64;
        loop {
            let n = input.read(&mut buf).await?;
            if n == 0 { break; }
            let next = checked_length(copied, n as u64, Some(expected))?;
            checks.before_write(&dest_dir.path, Some(expected - copied), n as u64, "destination")?;
            output.write_all(&buf[..n]).await?;
            copied = next;
        }
        anyhow::ensure!(expected == copied, "copy to the final folder was incomplete");
        output.flush().await?;
        output.sync_all().await?;
        drop(output);
        crate::config::blocking(|| publish(&tmp, &target))?;
        let _ = tokio::fs::remove_file(from).await;
        Ok::<(), anyhow::Error>(())
    }.await;
    if result.is_err() {
        let _ = tokio::fs::remove_file(&tmp).await;
    }
    result.map(|_| true)
}

fn finish_file(job: &Arc<Job>, bytes: u64) {
    let mut i = job.lock();
    i.bytes_finished += bytes;
    i.bytes_current = 0;
    i.files_done += 1;
}

/// Delete empty directories below `root`, then `root` itself if it ended up empty.
/// Never touches anything outside `root`.
fn remove_empty_dirs(root: &Path) {
    fn walk(dir: &Dir) {
        let Ok(rd) = std::fs::read_dir(&dir.path) else { return };
        for entry in rd.flatten() {
            if entry.file_type().is_ok_and(|ty| ty.is_dir()) {
                if let Ok(child) = dir.child(&entry.file_name(), false) {
                    walk(&child);
                    let _ = std::fs::remove_dir(entry.path());
                }
            }
        }
    }
    if let Ok((parent, pinned)) = pin_parent(root, false) {
        if let Ok(dir) = parent.child(root.file_name().unwrap(), false) {
            walk(&dir);
            let _ = std::fs::remove_dir(pinned);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn cancellation_interrupts_pending_work_and_preserves_pause() {
        let (tx, mut rx) = watch::channel(Ctl::Run);
        tx.send_replace(Ctl::Pause);
        assert_eq!(until_cancelled(&rx, async { 42 }).await, Some(42));
        assert!(rx.has_changed().unwrap());
        rx.borrow_and_update();
        let pending = until_cancelled(&rx, std::future::pending::<()>());
        let cancel = async {
            tokio::task::yield_now().await;
            tx.send_replace(Ctl::Cancel);
        };
        let (result, _) = tokio::time::timeout(Duration::from_secs(2), async {
            tokio::join!(pending, cancel)
        }).await.unwrap();
        assert!(result.is_none());
        assert!(until_cancelled(&rx, async { 42 }).await.is_none());
    }

    fn test_job() -> Arc<Job> {
        let now = Instant::now();
        let (tx, _rx) = watch::channel(Ctl::Run);
        Arc::new(Job {
            inner: Mutex::new(Inner {
                state: JobState::Transferring,
                kind: "one",
                unit: "",
                title: String::new(),
                message: String::new(),
                current_file: String::new(),
                files_total: 1,
                files_done: 0,
                skipped: 0,
                bytes_total: 0,
                bytes_finished: 0,
                bytes_current: 0,
                started: now,
                elapsed_final: None,
                speed: 0.0,
                moving: false,
                timing: None,
                sample: (now, 0),
            }),
            ctl: tx,
        })
    }

    #[test]
    fn finalizing_is_active_without_transfer_metrics() {
        let job = test_job();
        job.lock().speed = 2000.0;
        job.set_state(JobState::Finalizing);
        let s = job.snapshot();
        assert!(s.active);
        assert_eq!(s.speed_bps, 0);
        assert_eq!(s.eta_secs, None);
        assert_eq!(serde_json::to_value(s).unwrap()["state"], "finalizing");
    }

    #[test]
    fn check_frequency_tracks_spare_capacity() {
        assert_eq!(check_interval(0), 8 * MIB);
        assert_eq!(check_interval(512 * MIB), 64 * MIB);
        assert_eq!(check_interval(u64::MAX), 256 * MIB);
    }

    #[cfg(all(target_os = "linux", any(target_arch = "x86_64", target_arch = "aarch64")))]
    #[tokio::test]
    async fn writeback_counts_only_new_bytes_after_resume() {
        let path = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        let file = safe_options().write(true).create_new(true).open(&path).await.unwrap();
        let offset = Writeback::WINDOW;
        file.set_len(offset * 2).await.unwrap();
        let mut w = Writeback::new(&file, offset, Some(offset * 2)).await;
        w.schedule(offset * 2 - 1);
        assert_eq!(w.requests, 0);
        w.schedule(offset * 2);
        assert_eq!(w.requests, 1);
        file.sync_all().await.unwrap();
        std::fs::remove_file(path).unwrap();
    }

    #[tokio::test]
    async fn relocate_same_filesystem_renames() {
        let base = std::env::temp_dir().join(format!("saverr-mv-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(base.join("incomplete")).unwrap();
        let from = base.join("incomplete/a.mkv.part");
        std::fs::write(&from, b"data").unwrap();
        let to = base.join("movies/sub/a.mkv"); // parent folders do not exist yet
        let copied = relocate(&test_job(), &from, &to).await.unwrap();
        assert!(!copied);
        assert_eq!(std::fs::read(&to).unwrap(), b"data");
        assert!(!from.exists());
        let _ = std::fs::remove_dir_all(&base);
    }

    /// When the two folders are separate volumes a rename fails and we must copy instead.
    /// Uses /dev/shm (a different filesystem from the temp dir on most Linux hosts); skipped otherwise.
    #[cfg(unix)]
    #[tokio::test]
    async fn relocate_across_filesystems_copies() {
        use std::os::unix::fs::MetadataExt;
        let shm = Path::new("/dev/shm");
        let tmp = std::env::temp_dir();
        if !shm.is_dir() || std::fs::metadata(shm).unwrap().dev() == std::fs::metadata(&tmp).unwrap().dev() {
            eprintln!("skipped: no second filesystem available");
            return;
        }
        let id = uuid::Uuid::new_v4();
        let from_dir = shm.join(format!("saverr-from-{id}"));
        let to_dir = tmp.join(format!("saverr-to-{id}"));
        std::fs::create_dir_all(&from_dir).unwrap();
        let from = from_dir.join("b.mkv.part");
        std::fs::write(&from, vec![7u8; 100_000]).unwrap();
        let to = to_dir.join("b.mkv");
        let copied = relocate(&test_job(), &from, &to).await.unwrap();
        assert!(copied, "expected the copy fallback");
        assert_eq!(std::fs::read(&to).unwrap().len(), 100_000);
        assert!(!from.exists(), "source removed after copy");
        assert!(!part_path(&to).exists(), "no temp file left behind");
        let _ = std::fs::remove_dir_all(&from_dir);
        let _ = std::fs::remove_dir_all(&to_dir);
    }

    #[test]
    fn content_range_parsing() {
        assert_eq!(parse_content_range("bytes 100-999/1000"), Some((100, 1000)));
        for bad in ["bytes 0-0/*", "bytes 100-998/1000", "bytes 10-9/10", "bytes 5-6/no"] {
            assert_eq!(parse_content_range(bad), None);
        }
        assert_eq!(parse_content_range("bytes */1000"), None);
        assert_eq!(parse_content_range("items 1-2/3"), None);
        assert_eq!(parse_content_range(""), None);
    }

    #[test]
    fn unique_names_do_not_overwrite() {
        let base = std::env::temp_dir().join(format!("saverr-uq-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&base).unwrap();
        let a = base.join("Show - S01E01.mkv");
        std::fs::write(&a, b"x").unwrap();
        let b = unique_name(&a).unwrap();
        assert_eq!(b.file_name().unwrap(), "Show - S01E01 (2).mkv");
        std::fs::write(&b, b"x").unwrap();
        assert_eq!(unique_name(&a).unwrap().file_name().unwrap(), "Show - S01E01 (3).mkv");
        let _ = std::fs::remove_dir_all(&base);
    }

    #[tokio::test]
    async fn partial_files_only_resume_for_the_same_item() {
        let base = std::env::temp_dir().join(format!("saverr-meta-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&base).unwrap();
        let part = base.join("a.mkv.part");
        std::fs::write(&part, b"abc").unwrap();
        let key = "/library/parts/1/1/a.mkv";
        assert!(resume_meta(&part, "a", key, Some(10)).await.is_none());
        write_meta(&part, &ResumeMeta {
            version: 1, source: "a".into(), key: key.into(), size: Some(10), validator: None
        }).await.unwrap();
        assert!(resume_meta(&part, "a", key, Some(10)).await.is_some());
        assert!(resume_meta(&part, "b", key, Some(10)).await.is_none());
        assert!(resume_meta(&part, "a", "other", Some(10)).await.is_none());
        assert!(resume_meta(&part, "a", key, Some(11)).await.is_none());
        discard_part(&part).await;
        assert!(!part.exists() && !meta_path(&part).exists());
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn cancel_requires_matching_partial_metadata() {
        let base = std::env::temp_dir().join(format!("saverr-cancel-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&base).unwrap();
        let part = base.join("shared.mkv.part");
        let meta = meta_path(&part);
        let key = "/library/parts/1/1/shared.mkv";
        let cancel = || remove_verified_partial(&part, "server", key, Some(10));
        assert!(cancel().is_ok());
        std::fs::write(&part, b"abc").unwrap();
        assert!(cancel().is_err());
        std::fs::write(&meta, b"invalid").unwrap();
        assert!(cancel().is_err());
        let saved = serde_json::to_vec(&ResumeMeta {
            version: 1, source: "server".into(), key: key.into(), size: Some(10), validator: None,
        }).unwrap();
        std::fs::write(&meta, &saved).unwrap();
        assert!(remove_verified_partial(&part, "other", key, Some(10)).is_err());
        assert!(remove_verified_partial(&part, "server", "other", Some(10)).is_err());
        assert!(remove_verified_partial(&part, "server", key, Some(11)).is_err());
        assert_eq!(std::fs::read(&part).unwrap(), b"abc");
        assert_eq!(std::fs::read(&meta).unwrap(), saved);
        cancel().unwrap();
        assert!(!part.exists() && !meta.exists());
        std::fs::remove_dir(base).unwrap();
    }

    #[test]
    fn split_disk_budget_and_stream_bounds() {
        let mut b = SpaceBudget::default();
        b.add(50, 30);
        b.add(40, 0);
        assert_eq!((b.peak, b.finished, b.remaining), (40, 90, 60));
        assert_eq!(checked_length(7, 3, Some(10)).unwrap(), 10);
        assert!(checked_length(7, 4, Some(10)).is_err());
        assert!(checked_length(u64::MAX, 1, None).is_err());
    }

    #[tokio::test]
    async fn late_destination_is_preserved() {
        let root = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        std::fs::create_dir(&root).unwrap();
        let from = root.join("new.part");
        let to = root.join("existing");
        std::fs::write(&from, b"new").unwrap();
        std::fs::write(&to, b"old").unwrap();
        assert!(relocate(&test_job(), &from, &to).await.is_err());
        assert_eq!(std::fs::read(&to).unwrap(), b"old");
        assert!(from.exists());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn orphan_cleanup_only_touches_old_part_files() {
        let base = std::env::temp_dir().join(format!("saverr-orph-{}", uuid::Uuid::new_v4()));
        let sub = base.join("tv-shows/Show");
        std::fs::create_dir_all(&sub).unwrap();
        std::fs::write(sub.join("e1.mkv.part"), b"x").unwrap();
        std::fs::write(sub.join("e1.mkv.part.meta"), b"{}").unwrap();
        std::fs::write(sub.join("notes.txt"), b"keep me").unwrap();
        // Nothing is old enough yet.
        assert_eq!(cleanup_incomplete_older_than(&base, Duration::from_secs(3600)), 0);
        assert!(sub.join("e1.mkv.part").exists());
        // With a zero age limit the Saverr files go; other files stay.
        assert_eq!(cleanup_incomplete_older_than(&base, Duration::ZERO), 2);
        assert!(!sub.join("e1.mkv.part").exists());
        assert!(sub.join("notes.txt").exists());
        assert!(base.exists(), "the incomplete folder itself is kept");
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn cleanup_keeps_mixed_age_pairs_and_expires_lone_files() {
        let base = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        std::fs::create_dir(&base).unwrap();
        let old = std::time::SystemTime::now() - ORPHAN_MAX_AGE - Duration::from_secs(60);
        for name in ["a.part.meta", "b.part", "c.part", "d.part.meta", "notes.txt"] {
            std::fs::File::create(base.join(name)).unwrap().set_modified(old).unwrap();
        }
        std::fs::write(base.join("a.part"), b"recent").unwrap();
        std::fs::write(base.join("b.part.meta"), b"invalid JSON").unwrap();
        assert_eq!(cleanup_incomplete(&base), 2);
        for name in ["a.part", "a.part.meta", "b.part", "b.part.meta", "notes.txt"] {
            assert!(base.join(name).is_file(), "unexpected removal of {name}");
        }
        assert!(!base.join("c.part").exists());
        assert!(!base.join("d.part.meta").exists());
        std::fs::remove_dir_all(base).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn cleanup_leaves_symlink_partners_alone() {
        let base = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        std::fs::create_dir(&base).unwrap();
        let part = base.join("movie.part");
        let meta = meta_path(&part);
        std::fs::write(&part, b"keep").unwrap();
        std::os::unix::fs::symlink("missing", &meta).unwrap();
        assert_eq!(cleanup_incomplete_older_than(&base, Duration::ZERO), 0);
        assert!(part.is_file() && meta.is_symlink());
        std::fs::remove_dir_all(base).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn free_space_reports_something() {
        assert!(free_space(&std::env::temp_dir()).is_some_and(|n| n > 0));
        assert!(free_space(Path::new("/definitely/not/here")).is_none());
    }

    #[test]
    fn part_path_appends_suffix() {
        assert_eq!(part_path(Path::new("/d/a b.mkv")), PathBuf::from("/d/a b.mkv.part"));
    }

    #[test]
    fn empty_dir_cleanup_keeps_files() {
        let base = std::env::temp_dir().join(format!("saverr-test-{}", uuid::Uuid::new_v4()));
        let keep = base.join("Show/Season 1");
        let empty = base.join("Show/Season 2/nested");
        std::fs::create_dir_all(&keep).unwrap();
        std::fs::create_dir_all(&empty).unwrap();
        std::fs::write(keep.join("e1.mkv"), b"x").unwrap();
        remove_empty_dirs(&base.join("Show"));
        assert!(keep.join("e1.mkv").exists());
        assert!(!base.join("Show/Season 2").exists());

        // A tree with no files disappears entirely.
        let only_empty = base.join("Other/S1");
        std::fs::create_dir_all(&only_empty).unwrap();
        remove_empty_dirs(&base.join("Other"));
        assert!(!base.join("Other").exists());
        let _ = std::fs::remove_dir_all(&base);
    }
}
