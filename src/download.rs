//! Download manager: the portable replacement for Windows BITS.
//!
//! One job at a time (as in the original). Files are fetched sequentially into `<name>.part`
//! and renamed when complete. Pause drops the connection and keeps the `.part` file; resume
//! continues with an HTTP `Range` request. Cancel deletes partial files but keeps finished ones,
//! matching the original's "all non-completed files will be deleted" behaviour.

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

use crate::config::Logger;
use crate::plex::{check_part_key, Plan, PlexServer, Scope};

/// How long to wait for the server to start sending (original: 30 s).
const START_TIMEOUT: Duration = Duration::from_secs(30);
/// How long a transfer may stall before it is declared failed.
const STALL_TIMEOUT: Duration = Duration::from_secs(60);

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
    Paused,
    Completed,
    Failed,
    Cancelled,
}

impl JobState {
    fn is_active(self) -> bool {
        matches!(self, JobState::Preparing | JobState::Transferring | JobState::Paused)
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
    logger: Arc<Logger>,
}

impl DownloadManager {
    pub fn new(logger: Arc<Logger>) -> Self {
        Self { current: Mutex::new(None), logger }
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
                eta_secs: None,
                elapsed_secs: 0,
            },
        }
    }

    fn send_ctl(&self, wanted: Ctl, allowed: &[JobState]) -> Result<()> {
        let job = self.current().ok_or_else(|| anyhow!("No download in progress"))?;
        let state = job.lock().state;
        if !allowed.contains(&state) {
            bail!("That action is not available while the download is {:?}", state);
        }
        job.ctl.send_replace(wanted);
        if wanted == Ctl::Run && state == JobState::Paused {
            // Reflect the resume immediately; the runner confirms on its next step.
            job.set_state(JobState::Transferring);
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
        scope: Scope,
        server: PlexServer,
        download_dir: PathBuf,
        incomplete_dir: PathBuf,
        plan: F,
    ) -> Result<()>
    where
        F: std::future::Future<Output = Result<Plan>> + Send + 'static,
    {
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
                message: String::new(),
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
            *cur = Some(job.clone());
        }

        let logger = self.logger.clone();
        tokio::spawn(async move {
            run_job(job, scope, server, download_dir, incomplete_dir, plan, rx, logger).await;
        });
        Ok(())
    }
}

async fn run_job<F>(
    job: Arc<Job>,
    scope: Scope,
    server: PlexServer,
    download_dir: PathBuf,
    incomplete_dir: PathBuf,
    plan: F,
    mut rx: watch::Receiver<Ctl>,
    logger: Arc<Logger>,
) where
    F: std::future::Future<Output = Result<Plan>>,
{
    // 1. Resolve what to download.
    let plan = match plan.await {
        Ok(p) => p,
        Err(e) => {
            logger.error(&format!("download planning failed: {e:#}"));
            job.finish(JobState::Failed, format!("{e:#}"));
            return;
        }
    };
    if *rx.borrow() == Ctl::Cancel {
        job.finish(JobState::Cancelled, String::new());
        return;
    }

    // 2. Build the task list. Multi-file jobs skip files that already exist (as the original did).
    let root_abs = plan.root.as_ref().map(|r| download_dir.join(r));
    let root_tmp = plan.root.as_ref().map(|r| incomplete_dir.join(r));
    let mut tasks = Vec::new();
    let mut skipped = 0usize;
    for f in &plan.files {
        let dest = download_dir.join(&f.rel_path);
        if scope != Scope::Item && dest.exists() {
            skipped += 1;
            continue;
        }
        let temp = part_path(&incomplete_dir.join(&f.rel_path));
        tasks.push(FileTask { part_key: f.part_key.clone(), dest, temp, size: f.size });
    }
    {
        let mut i = job.lock();
        i.unit = plan.unit;
        i.title = plan.title.clone();
        i.files_total = tasks.len();
        i.skipped = skipped;
        i.bytes_total = tasks.iter().filter_map(|t| t.size).sum();
    }
    if tasks.is_empty() {
        let msg = if skipped > 0 {
            "Nothing to download: all files already exist.".to_string()
        } else {
            "No downloadable files were found.".to_string()
        };
        job.finish(if skipped > 0 { JobState::Completed } else { JobState::Failed }, msg);
        return;
    }

    // 3. Transfer.
    job.set_state(JobState::Transferring);
    let client = server.streaming_client().clone();
    let mut cancelled = false;
    let mut failure: Option<anyhow::Error> = None;
    let mut current_part: Option<PathBuf> = None;

    'files: for task in &tasks {
        {
            let mut i = job.lock();
            i.current_file = task.dest.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            i.bytes_current = 0;
        }
        current_part = Some(task.temp.clone());
        loop {
            if wait_while_paused(&job, &mut rx).await == Ctl::Cancel {
                cancelled = true;
                break 'files;
            }
            job.set_state(JobState::Transferring);
            match download_file(&job, &server, &client, task, &mut rx).await {
                Ok(FileOutcome::Done) => break,
                Ok(FileOutcome::Paused) => {
                    job.set_state(JobState::Paused);
                    continue;
                }
                Ok(FileOutcome::Cancelled) => {
                    cancelled = true;
                    break 'files;
                }
                Err(e) => {
                    failure = Some(e);
                    break 'files;
                }
            }
        }
        current_part = None;
    }

    // 4. Wrap up.
    if cancelled || failure.is_some() {
        if let Some(p) = &current_part {
            let _ = tokio::fs::remove_file(p).await;
        }
    }
    for root in [&root_abs, &root_tmp].into_iter().flatten() {
        remove_empty_dirs(root);
    }

    if cancelled {
        job.finish(JobState::Cancelled, String::new());
    } else if let Some(e) = failure {
        let msg = if e.downcast_ref::<DlError>().is_some() { format!("{e}") } else { format!("{e:#}") };
        logger.error(&format!("download failed: {e:#}"));
        job.finish(JobState::Failed, msg);
    } else {
        let bytes = job.lock().bytes_finished;
        tracing::info!("download completed: {} ({} files, {})", plan.title, tasks.len(), crate::util::byte_size(bytes));
        job.finish(JobState::Completed, String::new());
    }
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

async fn download_file(
    job: &Arc<Job>,
    server: &PlexServer,
    client: &reqwest::Client,
    task: &FileTask,
    rx: &mut watch::Receiver<Ctl>,
) -> Result<FileOutcome> {
    check_part_key(&task.part_key)?;
    if let Some(parent) = task.temp.parent() {
        tokio::fs::create_dir_all(parent)
            .await
            .with_context(|| format!("cannot create folder {}", parent.display()))?;
    }
    let part = task.temp.clone();
    let url = format!("{}?download=1", server.url(&task.part_key));

    let mut resume_from = tokio::fs::metadata(&part).await.map(|m| m.len()).unwrap_or(0);

    // Request (with Range when resuming). 416 means our partial file does not fit the server's copy.
    let resp = loop {
        let mut req = client.get(&url).header("X-Plex-Token", server.token());
        if resume_from > 0 {
            req = req.header(RANGE, format!("bytes={resume_from}-"));
        }
        let r = match tokio::time::timeout(START_TIMEOUT, req.send()).await {
            Err(_) => bail!("Timed out: the server did not start the download within {} seconds", START_TIMEOUT.as_secs()),
            Ok(r) => r.context("could not connect to the Plex server")?,
        };
        if r.status() == StatusCode::RANGE_NOT_SATISFIABLE && resume_from > 0 {
            if task.size == Some(resume_from) {
                // The partial file is already the whole file.
                move_into_place(job, &part, &task.dest).await?;
                finish_file(job, resume_from);
                return Ok(FileOutcome::Done);
            }
            let _ = tokio::fs::remove_file(&part).await;
            resume_from = 0;
            continue;
        }
        break r;
    };

    let status = resp.status();
    if status == StatusCode::NOT_FOUND {
        return Err(DlError::NotFound.into());
    }
    if !status.is_success() {
        bail!("Plex server returned {status}");
    }

    // 206 = server honoured the Range. 200 = it sent the whole file, so start over.
    let append = status == StatusCode::PARTIAL_CONTENT && resume_from > 0;
    let start_offset = if append { resume_from } else { 0 };
    let file_total = resp.content_length().map(|l| l + start_offset);
    if task.size.is_none() {
        if let Some(t) = file_total {
            job.lock().bytes_total += t;
        }
    }

    let mut opts = tokio::fs::OpenOptions::new();
    opts.create(true).write(true);
    if append {
        opts.append(true);
    } else {
        opts.truncate(true);
    }
    let mut file = opts.open(&part).await.with_context(|| format!("cannot write {}", part.display()))?;

    let mut written = start_offset;
    job.lock().bytes_current = written;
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
                        return Ok(FileOutcome::Paused);
                    }
                    Ctl::Cancel => {
                        drop(file);
                        let _ = tokio::fs::remove_file(&part).await;
                        return Ok(FileOutcome::Cancelled);
                    }
                }
            }
            chunk = tokio::time::timeout(STALL_TIMEOUT, stream.next()) => {
                match chunk {
                    Err(_) => bail!("Timed out: no data received for {} seconds", STALL_TIMEOUT.as_secs()),
                    Ok(None) => break,
                    Ok(Some(Err(e))) => return Err(anyhow!(e).context("connection lost during download")),
                    Ok(Some(Ok(bytes))) => {
                        file.write_all(&bytes).await.with_context(|| format!("cannot write {}", part.display()))?;
                        written += bytes.len() as u64;
                        job.lock().bytes_current = written;
                    }
                }
            }
        }
    }

    file.flush().await?;
    drop(file);
    if let Some(t) = file_total {
        if written != t {
            bail!("Download ended early ({written} of {t} bytes)");
        }
    }
    move_into_place(job, &part, &task.dest).await?;
    finish_file(job, written);
    Ok(FileOutcome::Done)
}

/// Move a finished file from the incomplete folder to its final location.
async fn move_into_place(job: &Arc<Job>, from: &Path, to: &Path) -> Result<()> {
    let result = relocate(job, from, to).await;
    job.lock().moving = false;
    result.map(|_| ()).with_context(|| format!("cannot save {}", to.display()))
}

/// Same filesystem: an atomic rename. Different filesystems (for example when the movie folder is its
/// own Docker volume): copy under a temporary name, then rename, so other apps never see a
/// half-written file under the final name. Returns true if a copy was needed.
async fn relocate(job: &Arc<Job>, from: &Path, to: &Path) -> Result<bool> {
    if let Some(parent) = to.parent() {
        tokio::fs::create_dir_all(parent)
            .await
            .with_context(|| format!("cannot create folder {} (check its permissions)", parent.display()))?;
    }
    if tokio::fs::rename(from, to).await.is_ok() {
        return Ok(false);
    }
    job.lock().moving = true;
    let tmp = part_path(to);
    let result = async {
        tokio::fs::copy(from, &tmp).await.context("copy to the final folder failed")?;
        tokio::fs::rename(&tmp, to).await.context("cannot move finished file into place")?;
        let _ = tokio::fs::remove_file(from).await;
        Ok::<(), anyhow::Error>(())
    }
    .await;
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
    fn walk(dir: &Path) -> bool {
        let Ok(rd) = std::fs::read_dir(dir) else { return false };
        let mut empty = true;
        for entry in rd.flatten() {
            let p = entry.path();
            let is_real_dir = entry.file_type().map(|t| t.is_dir()).unwrap_or(false);
            if is_real_dir && walk(&p) {
                continue;
            }
            empty = false;
        }
        empty && std::fs::remove_dir(dir).is_ok()
    }
    walk(root);
}

#[cfg(test)]
mod tests {
    use super::*;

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
                sample: (now, 0),
            }),
            ctl: tx,
        })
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
