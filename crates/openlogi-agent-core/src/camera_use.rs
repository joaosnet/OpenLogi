//! Which programs used a camera, and when: a short list kept on this computer,
//! with a notice each time a use starts.
//!
//! [`CameraUses`] decides what a report changes and takes the time as an argument.
//! [`CameraUseLog`] adds the settings, the notice and the file.

use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use openlogi_core::config::PrivacySettings;
use openlogi_ipc::{CameraUse, CameraUseEnd, NoticeKind};
use tracing::warn;

use crate::observable::ObservableState;

/// How many uses are kept. The oldest finished ones go first.
const KEPT: usize = 50;

/// A program that stops and starts the same camera again within this many seconds
/// continues one use. Programs do that while they set the camera up, and a new
/// monitor starts with an empty report.
const SAME_USE_SECONDS: u64 = 5;

/// One process using one camera, as the operating system reports it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CameraUser {
    /// The process id, which tells unnamed programs apart.
    pub process_id: u32,
    /// The program's executable, or `None` when it closed before it could be read.
    pub program: Option<PathBuf>,
    /// The camera's stable id.
    pub camera_id: String,
    /// The camera's display name.
    pub camera: String,
}

/// Who a recorded use belongs to. Several processes of one program count as one.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Identity {
    program: Result<String, u32>,
    camera_id: String,
}

impl Identity {
    fn of(user: &CameraUser) -> Self {
        Self {
            program: program_name(user).ok_or(user.process_id),
            camera_id: user.camera_id.clone(),
        }
    }
}

/// The executable's file name without its extension.
fn program_name(user: &CameraUser) -> Option<String> {
    let stem = user.program.as_deref()?.file_stem()?;
    Some(stem.to_string_lossy().into_owned())
}

/// A recorded use. A use loaded from the file has no identity, so it never continues.
#[derive(Debug)]
struct Entry {
    identity: Option<Identity>,
    recorded: CameraUse,
}

impl Entry {
    fn in_use(&self) -> bool {
        self.recorded.ended == CameraUseEnd::InUse
    }

    /// Whether a use by `identity` at `now` is this one going on.
    fn continues(&self, identity: &Identity, now: u64) -> bool {
        self.identity.as_ref() == Some(identity)
            && match self.recorded.ended {
                CameraUseEnd::InUse => true,
                CameraUseEnd::At(ended) => now.saturating_sub(ended) <= SAME_USE_SECONDS,
                CameraUseEnd::Unknown => false,
            }
    }
}

/// The recorded uses, newest first.
#[derive(Debug, Default)]
struct CameraUses {
    entries: Vec<Entry>,
}

impl CameraUses {
    /// The uses of an earlier run. One that was still going on has no known end.
    fn from_earlier_run(recorded: Vec<CameraUse>) -> Self {
        let mut uses = Self {
            entries: recorded
                .into_iter()
                .map(|recorded| Entry {
                    identity: None,
                    recorded,
                })
                .collect(),
        };
        uses.lose_track();
        uses.forget_oldest();
        uses
    }

    /// Brings the list in line with `users`, everyone using a camera at `now` (seconds
    /// since the Unix epoch). Returns the uses that started.
    fn report(&mut self, users: &[CameraUser], now: u64) -> Vec<CameraUse> {
        let current: Vec<Identity> = users.iter().map(Identity::of).collect();
        for entry in &mut self.entries {
            let gone = entry
                .identity
                .as_ref()
                .is_none_or(|identity| !current.contains(identity));
            if entry.in_use() && gone {
                entry.recorded.ended = CameraUseEnd::At(now);
            }
        }
        let mut started = Vec::new();
        for (user, identity) in users.iter().zip(current) {
            if let Some(entry) = self
                .entries
                .iter_mut()
                .find(|entry| entry.continues(&identity, now))
            {
                entry.recorded.ended = CameraUseEnd::InUse;
                continue;
            }
            let recorded = CameraUse {
                program: program_name(user),
                camera: user.camera.clone(),
                started: now,
                ended: CameraUseEnd::InUse,
            };
            started.push(recorded.clone());
            self.entries.insert(
                0,
                Entry {
                    identity: Some(identity),
                    recorded,
                },
            );
        }
        self.forget_oldest();
        started
    }

    /// Nobody watches any more: the end of a use still going on stays unknown.
    fn lose_track(&mut self) {
        for entry in &mut self.entries {
            if entry.in_use() {
                entry.recorded.ended = CameraUseEnd::Unknown;
            }
        }
    }

    /// Forgets every use that ended.
    fn clear(&mut self) {
        self.entries.retain(Entry::in_use);
    }

    /// Drops the oldest finished uses above [`KEPT`].
    fn forget_oldest(&mut self) {
        while self.entries.len() > KEPT {
            let Some(oldest) = self.entries.iter().rposition(|entry| !entry.in_use()) else {
                return;
            };
            self.entries.remove(oldest);
        }
    }

    fn recorded(&self) -> Vec<CameraUse> {
        self.entries
            .iter()
            .map(|entry| entry.recorded.clone())
            .collect()
    }
}

/// Everything behind the log's lock.
struct State {
    settings: PrivacySettings,
    language: Option<String>,
    uses: CameraUses,
}

/// Records camera use while the setting is on, and tells the user when one starts.
pub struct CameraUseLog {
    state: Mutex<State>,
    /// Where the list is kept between runs. `None` keeps it for this run only.
    file: Option<PathBuf>,
    observable: Arc<ObservableState>,
}

impl CameraUseLog {
    /// A log that continues the list in `file`. It records nothing until
    /// [`Self::configure`] turns it on.
    #[must_use]
    pub fn new(file: Option<PathBuf>, observable: Arc<ObservableState>) -> Self {
        let earlier = file.as_deref().map(load).unwrap_or_default();
        Self {
            state: Mutex::new(State {
                settings: PrivacySettings::default(),
                language: None,
                uses: CameraUses::from_earlier_run(earlier),
            }),
            file,
            observable,
        }
    }

    /// Takes the current privacy settings and the language for notices.
    pub fn configure(&self, settings: PrivacySettings, language: Option<String>) {
        let mut state = self.state();
        let turned_off = state.settings.camera_use && !settings.camera_use;
        state.settings = settings;
        state.language = language;
        if turned_off {
            state.uses.lose_track();
            self.save(&state.uses);
        }
    }

    /// Whether camera use should be watched.
    #[must_use]
    pub fn enabled(&self) -> bool {
        self.state().settings.camera_use
    }

    /// Records a report: `users` is everyone using a camera at `now`, in seconds since
    /// the Unix epoch. Ignored while the setting is off.
    pub fn report(&self, users: &[CameraUser], now: u64) {
        let mut state = self.state();
        if !state.settings.camera_use {
            return;
        }
        let before = state.uses.recorded();
        let started = state.uses.report(users, now);
        if state.uses.recorded() != before {
            self.save(&state.uses);
        }
        if !state.settings.notices {
            return;
        }
        for CameraUse {
            program, camera, ..
        } in started
        {
            self.observable.notices().post(
                NoticeKind::CameraInUse { program, camera },
                state.language.clone(),
            );
        }
    }

    /// The recorded uses, newest first.
    #[must_use]
    pub fn uses(&self) -> Vec<CameraUse> {
        self.state().uses.recorded()
    }

    /// Forgets every use that ended and returns the ones still going on.
    pub fn clear(&self) -> Vec<CameraUse> {
        let mut state = self.state();
        state.uses.clear();
        self.save(&state.uses);
        state.uses.recorded()
    }

    fn save(&self, uses: &CameraUses) {
        let Some(path) = &self.file else { return };
        if let Err(error) = write_atomically(path, &uses.recorded()) {
            warn!(path = %path.display(), %error, "could not save the camera uses");
        }
    }

    fn state(&self) -> MutexGuard<'_, State> {
        // A panic mid-update leaves at worst a use without its end.
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// The uses in the file at `path`. A missing or unreadable file is an empty list.
fn load(path: &Path) -> Vec<CameraUse> {
    let read = std::fs::read(path)
        .and_then(|bytes| serde_json::from_slice(&bytes).map_err(std::io::Error::from));
    match read {
        Ok(uses) => uses,
        Err(error) => {
            if error.kind() != ErrorKind::NotFound {
                warn!(path = %path.display(), %error, "could not read the camera uses");
            }
            Vec::new()
        }
    }
}

/// Writes the uses to a temporary file beside `path`, then renames it over `path`, so a
/// crash never leaves a half-written list.
fn write_atomically(path: &Path, uses: &[CameraUse]) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let temporary = path.with_extension("tmp");
    std::fs::write(&temporary, serde_json::to_vec(uses)?)?;
    std::fs::rename(&temporary, path)
}

#[cfg(test)]
mod tests;
