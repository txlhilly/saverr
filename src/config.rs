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
#[derive(Debug, Clone)]
pub struct AppConfig {
    pub bind: SocketAddr,
    pub config_dir: PathBuf,
    pub download_dir: PathBuf,
    pub ui_user: Option<String>,
    pub ui_pass: Option<String>,
    pub plex_tv_url: String,
}

fn env_nonempty(key: &str) -> Option<String> {
    std::env::var(key).ok().map(|v| v.trim().to_string()).filter(|v| !v.is_empty())
}

impl AppConfig {
    /// The only user-facing settings are the optional web UI login (`SAVERR_USER` / `SAVERR_PASSWORD`).
    /// Everything else is fixed for the Docker image.
    pub fn load() -> Result<Self> {
        let ui_user = env_nonempty("SAVERR_USER");
        let ui_pass = std::env::var("SAVERR_PASSWORD").ok().filter(|v| !v.is_empty());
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
    /// Account token from plex.tv. Used to list servers.
    pub user_token: String,
    /// Per-server access token. Used for every request to the server.
    pub server_token: String,
    /// Use HTTPS to the server and accept its (usually self-signed / IP-mismatched) certificate.
    pub ssl: bool,
    /// Append errors to `saverrLog.txt` in the config directory.
    pub logging: bool,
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

    pub fn base_url(&self) -> String {
        format!("{}://{}", if self.ssl { "https" } else { "http" }, self.server)
    }
}

/// Thread-safe settings file with atomic writes.
pub struct SettingsStore {
    path: PathBuf,
    inner: RwLock<Settings>,
}

impl SettingsStore {
    pub fn load(dir: &Path) -> Result<Self> {
        std::fs::create_dir_all(dir).with_context(|| format!("cannot create config dir {}", dir.display()))?;
        let path = dir.join("settings.json");
        let mut settings: Settings = if path.exists() {
            let raw = std::fs::read(&path).with_context(|| format!("cannot read {}", path.display()))?;
            serde_json::from_slice(&raw).with_context(|| format!("{} is not valid JSON", path.display()))?
        } else {
            Settings::default()
        };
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
        let mut guard = self.inner.write().unwrap_or_else(|e| e.into_inner());
        let mut next = guard.clone();
        f(&mut next);
        self.save(&next)?;
        *guard = next.clone();
        Ok(next)
    }

    fn save(&self, s: &Settings) -> Result<()> {
        let tmp = self.path.with_extension("json.tmp");
        std::fs::write(&tmp, serde_json::to_vec_pretty(s)?)
            .with_context(|| format!("cannot write {}", tmp.display()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            // Contains Plex tokens: owner only.
            let _ = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600));
        }
        std::fs::rename(&tmp, &self.path).with_context(|| format!("cannot replace {}", self.path.display()))?;
        Ok(())
    }
}

/// Error logger. Always goes to the process log (visible via `docker logs`);
/// also appended to `saverrLog.txt` when "Debug logging" is enabled, like the original.
pub struct Logger {
    dir: PathBuf,
    settings: std::sync::Arc<SettingsStore>,
}

impl Logger {
    pub fn new(dir: PathBuf, settings: std::sync::Arc<SettingsStore>) -> Self {
        Self { dir, settings }
    }

    pub fn error(&self, msg: &str) {
        tracing::error!("{msg}");
        if self.settings.get().logging {
            use std::io::Write;
            let line = format!("{}: {}\n", chrono::Local::now().format("%Y-%m-%d %H:%M:%S"), msg);
            if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(self.dir.join("saverrLog.txt")) {
                let _ = f.write_all(line.as_bytes());
            }
        }
    }
}
