//! One pending Plex request, independent of the byte-level .part.meta checks.
//! Only the original request is replayed. Paths and credentials come from current settings.
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use anyhow::Result;
use serde::{Deserialize, Serialize};

use crate::config::{blocking, private_file, Logger};
use crate::plex::{MediaType, Scope};

#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DownloadRequest {
    pub media_type: MediaType,
    pub scope: Scope,
    pub id: String,
}

#[derive(Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum State { Running, Interrupted, Paused, Failed }

#[derive(Clone, Serialize, Deserialize)]
pub struct Pending {
    pub ticket: String,
    pub request: DownloadRequest,
    pub source: String,
    pub base: PathBuf,
    pub title: String,
    pub file: String,
    // Older recovery records only stored the display name.
    #[serde(default)]
    pub relative_file: Option<PathBuf>,
    #[serde(default)]
    pub part_key: Option<String>,
    pub size: Option<u64>,
    pub state: State,
}

pub struct Store {
    path: PathBuf,
    current: Mutex<Option<Pending>>,
}

impl Store {
    pub fn open(dir: &Path, logger: &Logger) -> Self {
        let path = dir.join("download.json");
        let load = || -> Result<Option<Pending>> {
            if !path.try_exists()? { return Ok(None); }
            let file = private_file(&path, false)?;
            let saved: Pending = serde_json::from_reader(&file)?;
            if saved.state == State::Running {
                logger.error("download failed: Saverr stopped unexpectedly during a download");
            }
            if file.metadata()?.modified()?.elapsed().unwrap_or_default() > crate::download::ORPHAN_MAX_AGE {
                std::fs::remove_file(&path)?;
                return Ok(None);
            }
            Ok(Some(saved))
        };
        let current = load().unwrap_or_else(|e| {
            tracing::warn!("Cannot load download recovery information: {e}");
            None
        });
        let store = Self { path, current: Mutex::new(current) };
        store.transition(State::Running, State::Interrupted);
        store
    }

    pub fn get(&self) -> Option<Pending> {
        self.current.lock().unwrap().clone()
    }

    pub fn clear(&self) -> Result<()> {
        let mut guard = self.current.lock().unwrap();
        blocking(|| self.write(None))?;
        *guard = None;
        Ok(())
    }

    pub fn replace(&self, next: Option<Pending>) {
        let mut guard = self.current.lock().unwrap();
        if let Err(e) = blocking(|| self.write(next.as_ref())) {
            tracing::error!("Cannot save download recovery information: {e}");
        }
        *guard = next;
    }

    pub fn transition(&self, from: State, to: State) -> bool {
        let mut guard = self.current.lock().unwrap();
        let Some(p) = guard.as_mut().filter(|p| p.state == from) else { return false };
        p.state = to;
        if let Err(e) = blocking(|| self.write(Some(p))) {
            tracing::error!("Cannot update download recovery information: {e}");
        }
        true
    }

    // Atomic replacement protects against process termination without forcing a
    // disk sync on the config volume for every file in a multi-file download.
    fn write(&self, pending: Option<&Pending>) -> Result<()> {
        let Some(pending) = pending else {
            match std::fs::remove_file(&self.path) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.into()),
                _ => return Ok(()),
            }
        };
        let temp = self.path.with_extension(format!("{}.tmp", uuid::Uuid::new_v4()));
        let mut file = private_file(&temp, true)?;
        let result = (|| -> Result<()> {
            file.write_all(&serde_json::to_vec(pending)?)?;
            drop(file);
            std::fs::rename(&temp, &self.path)?;
            Ok(())
        })();
        if result.is_err() { let _ = std::fs::remove_file(temp); }
        result
    }
}
