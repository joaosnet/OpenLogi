//! What OpenLogi remembers about the devices it switched off, across agent
//! restarts: the endpoint ids of the microphones and cameras it muted or turned
//! off, so a later start can put back only those.
//!
//! Shared by [`crate::microphones`] and [`crate::cameras`].

use std::collections::BTreeSet;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

use tracing::warn;

/// Remembers which device ids OpenLogi itself switched, across agent restarts.
pub trait RememberedIds: Send + Sync {
    /// The remembered endpoint ids. Empty when nothing is remembered.
    fn load(&self) -> BTreeSet<String>;
    /// Replace the remembered endpoint ids.
    fn save(&self, ids: &BTreeSet<String>);
}

/// Remembers in memory only: lost when the agent exits.
#[derive(Debug, Default)]
pub struct NoRememberedIds {
    ids: Mutex<BTreeSet<String>>,
}

impl RememberedIds for NoRememberedIds {
    fn load(&self) -> BTreeSet<String> {
        self.ids
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    fn save(&self, ids: &BTreeSet<String>) {
        self.ids
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone_from(ids);
    }
}

/// Remembers in a plain UTF-8 file, one endpoint id per line.
#[derive(Debug)]
pub struct FileRememberedIds {
    path: PathBuf,
}

impl FileRememberedIds {
    /// A memory kept in the file at `path`.
    #[must_use]
    pub fn new(path: PathBuf) -> Self {
        Self { path }
    }
}

impl RememberedIds for FileRememberedIds {
    /// A missing or unreadable file is an empty memory.
    fn load(&self) -> BTreeSet<String> {
        match std::fs::read_to_string(&self.path) {
            Ok(text) => text
                .lines()
                .map(str::trim)
                .filter(|line| !line.is_empty())
                .map(str::to_owned)
                .collect(),
            Err(error) => {
                if error.kind() != ErrorKind::NotFound {
                    warn!(path = %self.path.display(), %error, "could not read the remembered devices");
                }
                BTreeSet::new()
            }
        }
    }

    fn save(&self, ids: &BTreeSet<String>) {
        if let Err(error) = write_atomically(&self.path, ids) {
            warn!(path = %self.path.display(), %error, "could not save the remembered devices");
        }
    }
}

/// Writes the ids to a temporary file beside `path`, then renames it over `path`,
/// so a crash never leaves a half-written memory.
fn write_atomically(path: &Path, ids: &BTreeSet<String>) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut text = String::new();
    for id in ids {
        text.push_str(id);
        text.push('\n');
    }
    let temporary = path.with_extension("tmp");
    std::fs::write(&temporary, text)?;
    std::fs::rename(&temporary, path)
}

#[cfg(test)]
mod tests;
