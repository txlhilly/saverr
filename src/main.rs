//! Saverr: browse a Plex server and save media to disk through a web interface.

mod api;
mod auth;
mod config;
mod download;
mod plex;
mod storage;
mod util;

use std::io::{IsTerminal, Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpStream};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result};
use tracing_subscriber::EnvFilter;

use crate::api::AppState;
use crate::config::{AppConfig, Logger, SettingsStore};
use crate::download::DownloadManager;
use crate::plex::PlexTv;

/// `saverr --healthcheck`: used by the Docker HEALTHCHECK so the image needs no curl.
fn healthcheck(cfg: &AppConfig) -> i32 {
    let addr = SocketAddr::new(Ipv4Addr::LOCALHOST.into(), cfg.bind.port());
    let result = (|| -> std::io::Result<bool> {
        let mut s = TcpStream::connect_timeout(&addr, Duration::from_secs(3))?;
        s.set_read_timeout(Some(Duration::from_secs(3)))?;
        s.write_all(b"GET /healthz HTTP/1.0\r\nHost: localhost\r\n\r\n")?;
        let mut buf = String::new();
        s.read_to_string(&mut buf)?;
        Ok(buf.starts_with("HTTP/1.0 200") || buf.starts_with("HTTP/1.1 200"))
    })();
    if matches!(result, Ok(true)) {
        0
    } else {
        1
    }
}

#[tokio::main(worker_threads = 2)]
async fn main() -> Result<()> {
    let mut cfg = AppConfig::load()?;

    if std::env::args().any(|a| a == "--check-storage") {
        let user = config::run_as().unwrap_or_else(|| "configured UID:GID".into());
        for path in [&cfg.config_dir, &cfg.download_dir] {
            storage::check_mount(path).with_context(|| format!(
                "Saverr user {user} needs write access to {}. Check the host directory owner and PUID/PGID in .env.",
                path.display()
            ))?;
        }
        println!("Saverr storage is writable by {user}.");
        return Ok(());
    }

    if std::env::args().any(|a| a == "--healthcheck") {
        std::process::exit(healthcheck(&cfg));
    }
    if std::env::args().any(|a| a == "--version") {
        println!("saverr {}", plex::VERSION);
        return Ok(());
    }

    tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")))
        .with_ansi(std::io::stdout().is_terminal())
        .init();

    let settings = Arc::new(SettingsStore::load(&cfg.config_dir)?);
    let auth = Arc::new(auth::Auth::load(&mut cfg)?);
    let mode = auth.mode();
    let logger = Arc::new(Logger::new(cfg.config_dir.clone(), settings.clone()));
    let state = AppState {
        auth,
        pending_pin: Default::default(),
        tv: Arc::new(PlexTv::new(&cfg.plex_tv_url)),
        downloads: Arc::new(DownloadManager::new(logger.clone(), cfg.tuning.clone())),
        logger,
        settings: settings.clone(),
        cfg: Arc::new(cfg.clone()),
    };

    // Create the download folders up front (as this non-root user) so other apps can see them.
    if let Err(e) = api::ensure_download_dirs(&cfg.download_dir, &settings.get()).await {
        tracing::warn!("{e}");
    }

    // Abandoned partial files (older than a week) are cleaned up; recent ones stay resumable.
    {
        let dir = cfg.download_dir.join("incomplete");
        if let Ok(n) = tokio::task::spawn_blocking(move || download::cleanup_incomplete(&dir)).await {
            if n > 0 {
                tracing::info!("removed {n} abandoned partial file(s) from the incomplete folder");
            }
        }
    }

    let downloads = state.downloads.clone();
    let app = api::router(state);
    let listener = tokio::net::TcpListener::bind(cfg.bind)
        .await
        .with_context(|| format!("cannot listen on {}", cfg.bind))?;
    tracing::info!(
        "Saverr {} listening on http://{} (config: {}, downloads: {}, login: {})",
        plex::VERSION,
        cfg.bind,
        cfg.config_dir.display(),
        cfg.download_dir.display(),
        mode
    );

    axum::serve(listener, app.into_make_service_with_connect_info::<SocketAddr>())
        .with_graceful_shutdown(async move {
            shutdown_signal().await;
            downloads.shutdown().await;
        })
        .await?;
    Ok(())
}

async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let term = async {
        if let Ok(mut s) = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            s.recv().await;
        }
    };
    #[cfg(not(unix))]
    let term = std::future::pending::<()>();
    tokio::select! { _ = ctrl_c => {}, _ = term => {} }
    tracing::info!("shutting down (partial downloads are kept and will resume next time)");
}
