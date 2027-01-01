//! Runtime configuration (environment) and persisted user settings (JSON file).

use std::net::{Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::RwLock;

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};

/// Fixed locations inside the container. These are not configurable: change the host side of the
/// volume mounts and the published port in docker-compose.yml instead.
const CONFIG_DIR: &str = "/config";
const DOWNLOAD_DIR: &str = "/downloads";
const PORT: u16 = 9393;
const PLEX_TV_URL: &str = "https://plex.tv";

/// Process-level configuration.
#[derive(Clone)]
pub struct AppConfig {
    pub bind: SocketAddr,
    pub config_dir: PathBuf,
    pub download_dir: PathBuf,
    pub ui_user: Option<String>,
    pub ui_pass: Option<String>,
    pub plex_tv_url: String,
    pub tuning: Tuning,
}

/// Download timing. Fixed in production; the test build can shorten it (see `dev-overrides`).
#[derive(Debug, Clone)]
pub struct Tuning {
    /// How long a transfer may stall (no bytes) before it counts as failed.
    pub stall: std::time::Duration,
    /// Wait before each automatic retry of a failed transfer (one entry per retry).
    pub retry_delays: Vec<std::time::Duration>,
}

impl Default for Tuning {
    fn default() -> Self {
        use std::time::Duration;
        Self {
            stall: Duration::from_secs(60),
            retry_delays: vec![Duration::from_secs(2), Duration::from_secs(5), Duration::from_secs(10)],
        }
    }
}

fn env_nonempty(key: &str) -> Option<String> {
    std::env::var(key).ok().map(|v| v.trim().to_string()).filter(|v| !v.is_empty())
}

fn credential(key: &str) -> Result<Option<String>> {
    let direct = match std::env::var(key) {
        Ok(v) => Some(v).filter(|s| !s.is_empty()),
        Err(std::env::VarError::NotPresent) => None,
        Err(_) => bail!("{key} must contain valid UTF-8"),
    };
    let file_key = format!("{key}_FILE");
    let Some(path) = env_nonempty(&file_key) else { return Ok(direct) };
    if direct.is_some() { bail!("Choose either {key} or {file_key}, not both"); }
    let raw = std::fs::read_to_string(path).with_context(|| format!("Cannot read {file_key}"))?;
    let value = raw.trim_end_matches(['\r', '\n']);
    if value.is_empty() { bail!("{file_key} contains an empty secret"); }
    Ok(Some(value.to_owned()))
}

impl AppConfig {
    /// The only user-facing settings are the optional web UI login (`SAVERR_USER` / `SAVERR_PASSWORD`).
    /// Everything else is fixed for the Docker image.
    pub fn load() -> Result<Self> {
        let ui_user = credential("SAVERR_USER")?.map(|v| v.trim().to_owned());
        let ui_pass = credential("SAVERR_PASSWORD")?;
        if ui_user.as_deref() == Some("") { bail!("SAVERR_USER cannot be blank"); }
        if ui_user.as_ref().is_some_and(|s| s.len() > 128) || ui_pass.as_ref().is_some_and(|s| s.len() > 1024) {
            bail!("Saverr username and password must be at most 128 and 1024 bytes respectively");
        }
        if ui_user.is_some() != ui_pass.is_some() {
            bail!("Set both SAVERR_USER and SAVERR_PASSWORD to enable login, or neither");
        }

        #[allow(unused_mut)]
        let mut cfg = Self {
            bind: SocketAddr::new(Ipv4Addr::UNSPECIFIED.into(), PORT),
            config_dir: PathBuf::from(CONFIG_DIR),
            download_dir: PathBuf::from(DOWNLOAD_DIR),
            ui_user,
            ui_pass,
            plex_tv_url: PLEX_TV_URL.to_string(),
            tuning: Tuning::default(),
        };

        // Test-only hooks, compiled in with `--features dev-overrides`. The released binary and the
        // Docker image are built without this feature and ignore these variables entirely.
        #[cfg(feature = "dev-overrides")]
        {
            let host: std::net::IpAddr = env_nonempty("SAVERR_BIND")
                .unwrap_or_else(|| "0.0.0.0".into())
                .parse()
                .context("SAVERR_BIND must be an IP address")?;
            let port: u16 = env_nonempty("SAVERR_PORT")
                .map(|p| p.parse())
                .transpose()
                .context("SAVERR_PORT must be a port number")?
                .unwrap_or(PORT);
            cfg.bind = SocketAddr::new(host, port);
            if let Some(d) = env_nonempty("SAVERR_CONFIG_DIR") {
                cfg.config_dir = PathBuf::from(d);
            }
            if let Some(d) = env_nonempty("SAVERR_DOWNLOAD_DIR") {
                cfg.download_dir = PathBuf::from(d);
            }
            if let Some(u) = env_nonempty("SAVERR_PLEX_TV_URL") {
                cfg.plex_tv_url = u.trim_end_matches('/').to_string();
            }
            if let Some(v) = env_nonempty("SAVERR_STALL_SECS") {
                cfg.tuning.stall = std::time::Duration::from_secs_f64(v.parse().context("SAVERR_STALL_SECS")?);
            }
            if let Some(v) = env_nonempty("SAVERR_RETRY_MS") {
                cfg.tuning.retry_delays = v
                    .split(',')
                    .filter(|p| !p.trim().is_empty())
                    .map(|p| p.trim().parse().map(std::time::Duration::from_millis))
                    .collect::<Result<_, _>>()
                    .context("SAVERR_RETRY_MS")?;
            }
            eprintln!("WARNING: built with dev-overrides; environment overrides are active (testing only)");
        }

        Ok(cfg)
    }
}

/// User settings. Replaces the original `saverrSettings.xml` (Clixml).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// Friendly server name.
    pub name: String,
    /// `host:port` of the Plex server (no scheme).
    pub server: String,
    pub machine_id: String,
    /// Account token from plex.tv. Used to list servers.
    pub user_token: String,
    /// Per-server access token. Used for every request to the server.
    pub server_token: String,
    /// Connect to the server over HTTPS.
    pub ssl: bool,
    /// Only an explicit opt-in disables certificate verification.
    pub allow_insecure: Option<bool>,
    /// Append errors to `saverrLog.txt` in the config directory.
    pub logging: bool,
    pub auto_resume: bool,
    /// Stable client identifier sent to plex.tv.
    pub client_id: String,
    /// Final (completed) folder per media type, relative to the download root.
    /// `""` = not customised, use the default (movies / tv-shows / albums).
    /// `"."` = the user explicitly chose the download root itself.
    /// Anything else is a validated subfolder (see `util::normalize_subdir`).
    /// Unfinished files live in `<root>/incomplete`.
    pub movie_path: String,
    pub show_path: String,
    pub artist_path: String,
}

pub const DEFAULT_MOVIE_DIR: &str = "movies";
pub const DEFAULT_SHOW_DIR: &str = "tv-shows";
pub const DEFAULT_ARTIST_DIR: &str = "albums";
/// Reserved subfolder of the download root for in-progress downloads.
pub const INCOMPLETE_DIR: &str = "incomplete";

impl Settings {
    pub fn is_configured(&self) -> bool {
        !self.server.is_empty() && !self.server_token.is_empty()
    }

    /// Whether certificate errors are ignored. Only meaningful over HTTPS.
    pub fn accept_invalid_certs(&self) -> bool {
        self.ssl && self.allow_insecure == Some(true)
    }

    pub fn base_url(&self) -> String {
        format!("{}://{}", if self.ssl { "https" } else { "http" }, self.server)
    }
}

/// The uid/gid this process runs as (Linux), for error messages.
fn current_ids() -> Option<(String, String)> {
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    let field = |name: &str| {
        status
            .lines()
            .find(|l| l.starts_with(name))
            .and_then(|l| l.split_whitespace().nth(1))
            .map(str::to_string)
    };
    Some((field("Uid:")?, field("Gid:")?))
}

/// "uid:gid" of this process, if it can be determined.
pub fn run_as() -> Option<String> {
    current_ids().map(|(u, g)| format!("{u}:{g}"))
}

fn permission_hint(dir: &Path) -> String {
    match current_ids() {
        Some((uid, gid)) => format!(
            "Saverr is running as user {uid}:{gid}, which must be allowed to write to {d}. \
             Fix the folder you mounted there on the host (for example `sudo chown {uid}:{gid} ./config`), \
             or set PUID and PGID in .env to the owner of that folder.",
            d = dir.display()
        ),
        None => format!("Check that {} is writable by the user Saverr runs as.", dir.display()),
    }
}

/// Run small synchronous file I/O without stalling the async workers (matters on slow NAS storage).
pub fn blocking<T>(f: impl FnOnce() -> T) -> T {
    match tokio::runtime::Handle::try_current() {
        Ok(h) if h.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread => tokio::task::block_in_place(f),
        _ => f(),
    }
}

/// Thread-safe settings file with atomic writes.
pub struct SettingsStore {
    path: PathBuf,
    inner: RwLock<Settings>,
}

pub(crate) fn private_file(path: &Path, create: bool) -> Result<std::fs::File> {
    let mut opts = std::fs::OpenOptions::new();
    opts.read(true).write(create).create_new(create);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600).custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = opts.open(path)?;
    if !file.metadata()?.is_file() {
        bail!("Expected a regular settings file at {}", path.display());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        if file.metadata()?.nlink() != 1 {
            bail!("Refusing hard-linked settings file {}", path.display());
        }
        if file.metadata()?.mode() & 0o777 != 0o600 {
            file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
            if file.metadata()?.mode() & 0o777 != 0o600 {
                bail!("Cannot enforce owner-only access for {}", path.display());
            }
        }
    }
    Ok(file)
}

impl SettingsStore {
    pub fn load(dir: &Path) -> Result<Self> {
        std::fs::create_dir_all(dir).map_err(|e| anyhow::anyhow!("cannot create {}: {e}. {}", dir.display(), permission_hint(dir)))?;
        // Fail early, with advice, if we cannot write here (the usual cause of a restart loop).
        let probe = dir.join(format!(".write-test-{}", uuid::Uuid::new_v4()));
        private_file(&probe, true)
            .map_err(|e| anyhow::anyhow!("cannot write to {}: {e}. {}", dir.display(), permission_hint(dir)))?;
        let _ = std::fs::remove_file(&probe);

        let path = dir.join("settings.json");
        for name in ["settings.json.bak", "settings.json.tmp"] {
            let previous = dir.join(name);
            if previous.try_exists()? {
                private_file(&previous, false)?;
            }
        }
        let mut settings: Settings = if path.try_exists()? {
            use std::io::Read;
            let mut raw = Vec::new();
            private_file(&path, false)?.read_to_end(&mut raw)
                .with_context(|| format!("cannot read {}", path.display()))?;
            match serde_json::from_slice(raw.as_slice()) {
                Ok(s) => s,
                Err(e) => {
                    // Do not refuse to start (and crash-loop) because of a damaged file: keep it for
                    // inspection and start with empty settings.
                    let bak = dir.join("settings.json.bak");
                    std::fs::rename(&path, &bak).context("cannot back up invalid settings")?;
                    tracing::warn!(
                        "{} could not be read ({e}). It was moved to {} and Saverr started with empty settings; \
                         set up Plex again in Settings.",
                        path.display(),
                        bak.display()
                    );
                    Settings::default()
                }
            }
        } else {
            Settings::default()
        };
        for folder in [&settings.movie_path, &settings.show_path, &settings.artist_path] {
            if Path::new(folder).is_absolute() {
                bail!("Saved media folders must be relative to the downloads directory");
            }
            crate::util::normalize_subdir(Path::new(DOWNLOAD_DIR), folder)
                .map_err(|e| anyhow::anyhow!("Invalid saved media folder: {e}"))?;
        }
        let needs_save = settings.client_id.is_empty();
        if needs_save {
            settings.client_id = uuid::Uuid::new_v4().to_string();
        }
        let store = Self { path, inner: RwLock::new(settings) };
        if needs_save {
            let snapshot = store.get();
            store.save(&snapshot)?;
        }
        Ok(store)
    }

    pub fn get(&self) -> Settings {
        self.inner.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// Apply a change and persist it. Returns the new settings.
    pub fn update<F: FnOnce(&mut Settings)>(&self, f: F) -> Result<Settings> {
        self.try_update(|s| { f(s); Ok(()) })
    }

    pub fn try_update<F: FnOnce(&mut Settings) -> Result<()>>(&self, f: F) -> Result<Settings> {
        let mut guard = self.inner.write().unwrap_or_else(|e| e.into_inner());
        let mut next = guard.clone();
        f(&mut next)?;
        self.save(&next)?;
        *guard = next.clone();
        Ok(next)
    }

    fn save(&self, s: &Settings) -> Result<()> {
        blocking(|| self.save_now(s))
    }

    fn save_now(&self, s: &Settings) -> Result<()> {
        use std::io::Write;
        let tmp = self.path.with_extension(format!("json.{}.tmp", uuid::Uuid::new_v4()));
        let mut file = private_file(&tmp, true).context("cannot create private settings file")?;
        let result = (|| -> Result<()> {
            file.write_all(&serde_json::to_vec_pretty(s)?)?;
            file.sync_all()?;
            drop(file);
            std::fs::rename(&tmp, &self.path).context("cannot replace settings")?;
            Ok(())
        })();
        if result.is_err() {
            let _ = std::fs::remove_file(tmp);
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fresh_and_legacy_https_verify_by_default() {
        let mut s = Settings { ssl: true, ..Default::default() };
        assert!(!s.accept_invalid_certs());
        s.allow_insecure = Some(true);
        assert!(s.accept_invalid_certs());
        let old: Settings = serde_json::from_str(r#"{"ssl":true}"#).unwrap();
        assert!(!old.accept_invalid_certs());
    }

    #[test]
    fn rejected_update_changes_neither_memory_nor_disk() {
        let dir = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        let store = SettingsStore::load(&dir).unwrap();
        store.update(|s| {
            s.server = "first".into();
            s.server_token = "first-token".into();
        }).unwrap();
        let result = store.try_update(|s| {
            s.server = "second".into();
            bail!("missing replacement token")
        });
        assert!(result.is_err());
        for s in [store.get(), SettingsStore::load(&dir).unwrap().get()] {
            assert_eq!(s.server, "first");
            assert_eq!(s.server_token, "first-token");
        }
        std::fs::remove_dir_all(dir).unwrap();
    }
}

/// Error logger. Always goes to the process log (visible via `docker logs`);
/// also appended to `saverrLog.txt` when "Log errors to a file" is enabled.
pub struct Logger {
    dir: PathBuf,
    settings: std::sync::Arc<SettingsStore>,
}

/// The log file is rotated to `saverrLog.txt.1` once it passes this size, so it cannot grow forever.
const MAX_LOG_BYTES: u64 = 1024 * 1024;

impl Logger {
    pub fn new(dir: PathBuf, settings: std::sync::Arc<SettingsStore>) -> Self {
        Self { dir, settings }
    }

    pub fn error(&self, msg: &str) {
        tracing::error!("{msg}");
        self.log_to_file(msg);
    }

    pub fn download_action(&self, action: &str, file: &str) {
        let msg = format!("User selected {action} for download {file:?}");
        tracing::info!("{msg}");
        self.log_to_file(&msg);
    }

    fn log_to_file(&self, msg: &str) {
        if self.settings.get().logging {
            let line = format!("{}: {}\n", chrono::Local::now().format("%Y-%m-%d %H:%M:%S"), msg);
            blocking(|| self.append(&line));
        }
    }

    fn append(&self, line: &str) {
        use std::io::Write;
        let path = self.dir.join("saverrLog.txt");
        if std::fs::metadata(&path).map(|m| m.len() > MAX_LOG_BYTES).unwrap_or(false) {
            let _ = std::fs::rename(&path, self.dir.join("saverrLog.txt.1"));
        }
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&path) {
            let _ = f.write_all(line.as_bytes());
        }
    }
}
